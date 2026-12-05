use rustix::fd::OwnedFd;
use rustix::io::read;
use rustix::time::{
    timerfd_create, timerfd_settime, Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags,
    Timespec,
};
use std::io;
use tokio::io::unix::AsyncFd;

/// Sub-millisecond kernel `timerfd` pacing source synchronized to display refresh rate
/// and phase-locked to `wl_callback.done` when available.
pub struct FrameTimer {
    fd: AsyncFd<OwnedFd>,
    interval_ns: u64,
    armed: bool,
}

impl FrameTimer {
    pub fn new(hz: f64) -> io::Result<Self> {
        let raw = timerfd_create(
            TimerfdClockId::Monotonic,
            TimerfdFlags::CLOEXEC | TimerfdFlags::NONBLOCK,
        )
        .map_err(io::Error::from)?;
        // SAFETY: `AsyncFd` takes exclusive ownership of the valid non-blocking `OwnedFd`.
        let fd = unsafe { AsyncFd::register(raw) }?;
        let interval_ns = hz_to_ns(hz);
        Ok(Self {
            fd,
            interval_ns,
            armed: false,
        })
    }

    pub fn set_hz(&mut self, hz: f64) {
        let next_ns = hz_to_ns(hz);
        if next_ns != self.interval_ns {
            self.interval_ns = next_ns;
            if self.armed {
                let _ = self.rearm();
            }
        }
    }

    /// Arms (or re-arms to reset phase) the periodic `timerfd` at `interval_ns`.
    pub fn rearm(&mut self) -> io::Result<()> {
        let sec = (self.interval_ns / 1_000_000_000) as i64;
        let nsec = (self.interval_ns % 1_000_000_000) as i64;
        let ts = Timespec {
            tv_sec: sec,
            tv_nsec: nsec,
        };
        let spec = Itimerspec {
            it_interval: ts,
            it_value: ts,
        };
        timerfd_settime(self.fd.get_ref(), TimerfdTimerFlags::empty(), &spec)
            .map_err(io::Error::from)?;
        self.armed = true;
        Ok(())
    }

    /// Ensures the timer is armed (no-op if already armed).
    pub fn ensure_armed(&mut self) {
        if !self.armed {
            let _ = self.rearm();
        }
    }

    /// Disarms the `timerfd` completely so idle sessions generate zero kernel wakeups.
    pub fn disarm(&mut self) {
        if !self.armed {
            return;
        }
        let zero = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let spec = Itimerspec {
            it_interval: zero,
            it_value: zero,
        };
        let _ = timerfd_settime(self.fd.get_ref(), TimerfdTimerFlags::empty(), &spec);
        self.armed = false;
    }

    /// Cancel-safe wait for the next `timerfd` expiration.
    pub async fn wait_tick(&self) -> io::Result<()> {
        let mut buf = [0u8; 8];
        loop {
            let mut guard = self.fd.readable().await?;
            match guard.try_io(|inner| read(inner.get_ref(), &mut buf).map_err(io::Error::from)) {
                Ok(Ok(_)) => return Ok(()),
                Ok(Err(e)) => return Err(e),
                Err(_would_block) => continue,
            }
        }
    }
}

#[inline]
fn hz_to_ns(hz: f64) -> u64 {
    (1_000_000_000.0 / hz.clamp(10.0, 1000.0)).round() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn timerfd_arms_ticks_and_disarms() {
        let mut timer = FrameTimer::new(144.420).unwrap();
        assert!(!timer.armed);
        timer.ensure_armed();
        assert!(timer.armed);
        timer.wait_tick().await.unwrap();
        timer.disarm();
        assert!(!timer.armed);
    }
}
