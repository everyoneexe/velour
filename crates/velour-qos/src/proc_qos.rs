use velour_common::QosConfig;
use rustix::process::{getpriority_process, setpriority_process, Pid};
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use tracing::{debug, warn};

#[derive(Debug, Clone)]
pub struct BoostedThread {
    pub tid: u32,
    pub original_nice: i32,
}

#[derive(Debug, Default)]
pub struct QosController {
    active_pid: Option<u32>,
    active_app_id: Option<String>,
    boosted_threads: Vec<BoostedThread>,
}

impl QosController {
    pub fn new() -> Self {
        Self::default()
    }

    /// Restores any currently boosted threads to their original nice values.
    pub fn restore_current(&mut self) {
        if self.boosted_threads.is_empty() {
            self.active_pid = None;
            self.active_app_id = None;
            return;
        }

        let mut restored = 0usize;
        for entry in self.boosted_threads.drain(..) {
            if let Some(pid) = Pid::from_raw(entry.tid as i32) {
                if setpriority_process(Some(pid), entry.original_nice).is_ok() {
                    restored += 1;
                }
            }
        }
        debug!(
            pid = ?self.active_pid,
            app_id = ?self.active_app_id,
            restored,
            "restored previous window thread priorities"
        );
        self.active_pid = None;
        self.active_app_id = None;
    }

    /// Boosts UI/render threads for `pid` (and direct child processes' UI threads) if not bypassed.
    pub fn focus_process(&mut self, pid: u32, app_id: &str, cfg: &QosConfig) -> usize {
        if self.active_pid == Some(pid) {
            return self.boosted_threads.len();
        }

        self.restore_current();
        if !cfg.enabled {
            return 0;
        }

        let target_tids = collect_target_tids(pid, &cfg.ui_thread_patterns);
        let mut boosted = Vec::new();
        let mut already_prioritized = 0usize;

        for tid in target_tids {
            let Some(rtid) = Pid::from_raw(tid as i32) else {
                continue;
            };
            let Ok(orig_nice) = getpriority_process(Some(rtid)) else {
                continue;
            };

            // Only boost if the thread isn't already running at a higher priority.
            if orig_nice > cfg.focused_nice {
                match setpriority_process(Some(rtid), cfg.focused_nice) {
                    Ok(()) => boosted.push(BoostedThread {
                        tid,
                        original_nice: orig_nice,
                    }),
                    Err(err) => {
                        debug!(tid, %err, "failed to set thread nice");
                    }
                }
            } else {
                already_prioritized += 1;
            }
        }

        let count = boosted.len();
        self.active_pid = Some(pid);
        self.active_app_id = Some(app_id.to_string());
        self.boosted_threads = boosted;

        if count == 0 && already_prioritized == 0 {
            warn!(pid, app_id, "no eligible threads boosted (permission denied or no threads)");
        } else {
            debug!(
                pid,
                app_id,
                count,
                already_prioritized,
                target_nice = cfg.focused_nice,
                "focused UI/render threads processed"
            );
        }

        count
    }
}

/// Collects matching thread IDs for `pid` and its bounded descendants (depth <= 3, max 64 PIDs),
/// covering multi-process Chromium/Electron zygote -> GPU/renderer processes.
pub fn collect_target_tids(pid: u32, patterns: &[String]) -> Vec<u32> {
    let mut visited = HashSet::new();
    let mut queue = std::collections::VecDeque::new();
    visited.insert(pid);
    queue.push_back((pid, 0u8));

    while let Some((cur_pid, depth)) = queue.pop_front() {
        if depth >= 3 || visited.len() >= 64 {
            continue;
        }
        let task_dir = format!("/proc/{cur_pid}/task");
        if let Ok(entries) = fs::read_dir(&task_dir) {
            for entry in entries.flatten() {
                let children_path = entry.path().join("children");
                if let Ok(contents) = fs::read_to_string(children_path) {
                    for tok in contents.split_whitespace() {
                        if visited.len() >= 64 {
                            break;
                        }
                        if let Ok(child_pid) = tok.parse::<u32>()
                            && visited.insert(child_pid)
                        {
                            queue.push_back((child_pid, depth + 1));
                        }
                    }
                }
            }
        }
    }

    let mut tids = Vec::new();
    for p in visited {
        collect_matching_tids_for_pid(Path::new("/proc"), p, p == pid, patterns, &mut tids);
    }
    tids.sort_unstable();
    tids.dedup();
    tids
}

fn collect_matching_tids_for_pid(
    proc_root: &Path,
    pid: u32,
    include_main_thread: bool,
    patterns: &[String],
    out: &mut Vec<u32>,
) {
    let task_dir = proc_root.join(pid.to_string()).join("task");
    let Ok(entries) = fs::read_dir(task_dir) else {
        return;
    };

    for entry in entries.flatten() {
        let Some(tid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };

        // Always include the root process's main thread (tid == pid), not random child shells/jobs.
        if include_main_thread && tid == pid {
            out.push(tid);
            continue;
        }

        let comm_path = entry.path().join("comm");
        if let Ok(comm) = fs::read_to_string(comm_path)
            && matches_ui_pattern(comm.trim(), patterns)
        {
            out.push(tid);
        }
    }
}

pub fn matches_ui_pattern(comm: &str, patterns: &[String]) -> bool {
    let lower = comm.to_ascii_lowercase();
    patterns.iter().any(|pat| {
        let p = pat.to_ascii_lowercase();
        if p.len() <= 2 {
            // Avoid matching short tokens like "ui" inside unrelated words such as "build", "quic", or "gui".
            lower == p
                || lower.starts_with(&format!("{p}_"))
                || lower.starts_with(&format!("{p}-"))
                || lower.starts_with(&format!("{p}thread"))
                || lower.ends_with(&format!("_{p}"))
                || lower.ends_with(&format!("-{p}"))
                || lower.contains(&format!("_{p}_"))
                || lower.contains(&format!("-{p}-"))
        } else {
            lower.contains(&p)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_expected_ui_thread_names() {
        let cfg = QosConfig::default();
        assert!(matches_ui_pattern("VizCompositorTh", &cfg.ui_thread_patterns));
        assert!(matches_ui_pattern("RenderThread", &cfg.ui_thread_patterns));
        assert!(matches_ui_pattern("WaylandEvent", &cfg.ui_thread_patterns));
        assert!(matches_ui_pattern("QSGRenderThread", &cfg.ui_thread_patterns));
        assert!(matches_ui_pattern("ui_thread", &cfg.ui_thread_patterns));
        assert!(matches_ui_pattern("gtk_ui", &cfg.ui_thread_patterns));
        assert!(!matches_ui_pattern("AudioOutput", &cfg.ui_thread_patterns));
        assert!(!matches_ui_pattern("ThreadPoolWork", &cfg.ui_thread_patterns));
        assert!(!matches_ui_pattern("build_worker", &cfg.ui_thread_patterns));
        assert!(!matches_ui_pattern("quic_recv", &cfg.ui_thread_patterns));
        assert!(!matches_ui_pattern("gui_helper", &cfg.ui_thread_patterns));
    }

    #[test]
    fn collects_current_process_main_thread() {
        let cfg = QosConfig::default();
        let pid = std::process::id();
        let tids = collect_target_tids(pid, &cfg.ui_thread_patterns);
        assert!(tids.contains(&pid));
    }
}
