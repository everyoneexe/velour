use std::time::Instant;
use velour_common::{ScrollCurve, ScrollPhysics, TouchpadConfig};

#[derive(Debug, Default, Clone, Copy)]
struct AxisState {
    velocity: f64,
    remaining: f64,
    combo: f64,
    last_impulse_at: Option<Instant>,
    finger_vel: f64,
    last_finger_at: Option<Instant>,
    coasting_touchpad: bool,
}

impl AxisState {
    fn add_wheel_impulse(&mut self, delta: f64, physics: &ScrollPhysics, now: Instant) {
        if delta == 0.0 {
            return;
        }
        self.coasting_touchpad = false;
        self.finger_vel = 0.0;
        self.last_finger_at = None;

        // Reverse direction immediately cancels remaining momentum and acceleration combo.
        if (self.velocity != 0.0 && (self.velocity * delta) < 0.0)
            || (self.remaining != 0.0 && (self.remaining * delta) < 0.0)
        {
            self.velocity = 0.0;
            self.remaining = 0.0;
            self.combo = 0.0;
            self.last_impulse_at = None;
        }

        let decay_s = (physics.accel_decay_ms / 1000.0).max(0.02);
        let dt_impulse = self
            .last_impulse_at
            .map(|prev| now.duration_since(prev).as_secs_f64())
            .unwrap_or(10.0);
        self.last_impulse_at = Some(now);
        self.combo = (self.combo * (-dt_impulse / decay_s).exp() + 1.0).min(4.0);

        let dyn_accel = if physics.acceleration > 1.0 {
            (1.0 + (physics.acceleration - 1.0) * (self.combo - 1.0).max(0.0) * physics.accel_gain)
                .min(physics.accel_max)
        } else {
            physics.acceleration
        };

        let dist = delta * physics.step_size * dyn_accel;
        let k = physics.friction.max(0.1);

        match physics.curve {
            ScrollCurve::Exponential => {
                self.velocity += dist * k;
                self.remaining = 0.0;
            }
            ScrollCurve::Spring => {
                self.remaining += dist;
            }
            ScrollCurve::Linear => {
                let decel = k * 25.0;
                let total_dist = (self.velocity * self.velocity) / (2.0 * decel) + dist.abs();
                let sign = if dist >= 0.0 { 1.0 } else { -1.0 };
                self.velocity = sign * (2.0 * decel * total_dist).sqrt();
                self.remaining = 0.0;
            }
        }
    }

    fn push_touchpad_sample(&mut self, scaled_delta: f64, now: Instant) {
        // Touching down cancels any prior coasting inertia immediately.
        self.velocity = 0.0;
        self.remaining = 0.0;
        self.coasting_touchpad = false;

        if scaled_delta == 0.0 {
            return;
        }
        if let Some(prev) = self.last_finger_at {
            let dt = now.duration_since(prev).as_secs_f64();
            if dt > 0.0005 && dt < 0.12 {
                let inst_vel = (scaled_delta / dt).clamp(-4000.0, 4000.0);
                // Smooth instantaneous velocity estimate to suppress single-frame jitter.
                self.finger_vel = if self.finger_vel == 0.0 || (self.finger_vel * inst_vel) < 0.0 {
                    inst_vel
                } else {
                    self.finger_vel * 0.55 + inst_vel * 0.45
                };
            } else if dt >= 0.12 {
                self.finger_vel = 0.0;
            }
        }
        self.last_finger_at = Some(now);
    }

    fn release_touchpad(&mut self, tp: &TouchpadConfig, now: Instant) {
        let fresh = self
            .last_finger_at
            .is_some_and(|prev| now.duration_since(prev).as_secs_f64() < 0.08);
        if tp.enabled && tp.momentum && fresh && self.finger_vel.abs() > tp.stop_threshold * 4.0 {
            self.velocity = self.finger_vel;
            self.remaining = 0.0;
            self.coasting_touchpad = true;
        }
        self.finger_vel = 0.0;
        self.last_finger_at = None;
    }

    fn tick(&mut self, dt_secs: f64, physics: &ScrollPhysics, tp: &TouchpadConfig) -> f64 {
        if self.coasting_touchpad {
            if self.velocity.abs() < tp.stop_threshold {
                self.velocity = 0.0;
                self.coasting_touchpad = false;
                return 0.0;
            }
            let k = tp.friction.max(0.1);
            let decay = (-k * dt_secs).exp();
            let next_vel = self.velocity * decay;
            let step = (self.velocity - next_vel) / k;
            if next_vel.abs() < tp.stop_threshold {
                self.velocity = 0.0;
                self.coasting_touchpad = false;
            } else {
                self.velocity = next_vel;
            }
            return step;
        }

        let k = physics.friction.max(0.1);

        match physics.curve {
            ScrollCurve::Exponential => {
                if self.velocity.abs() < physics.stop_threshold {
                    self.velocity = 0.0;
                    return 0.0;
                }
                let decay = (-k * dt_secs).exp();
                let next_vel = self.velocity * decay;
                let step = (self.velocity - next_vel) / k;
                self.velocity = if next_vel.abs() < physics.stop_threshold {
                    0.0
                } else {
                    next_vel
                };
                step
            }
            ScrollCurve::Spring => {
                if self.remaining.abs() < 0.01 && self.velocity.abs() < physics.stop_threshold {
                    let tail = self.remaining;
                    self.remaining = 0.0;
                    self.velocity = 0.0;
                    return tail;
                }
                // Closed-form critically-damped spring: unconditionally stable for any `dt_secs`.
                let omega = k;
                let decay = (-omega * dt_secs).exp();
                let c = self.velocity - omega * self.remaining;
                let next_rem = (self.remaining - c * dt_secs) * decay;
                let next_vel = (self.velocity - omega * c * dt_secs) * decay;
                let step = self.remaining - next_rem;
                self.remaining = next_rem;
                self.velocity = next_vel;
                if self.remaining.abs() < 0.01 && self.velocity.abs() < physics.stop_threshold {
                    let tail = self.remaining;
                    self.remaining = 0.0;
                    self.velocity = 0.0;
                    return step + tail;
                }
                step
            }
            ScrollCurve::Linear => {
                if self.velocity.abs() < physics.stop_threshold {
                    self.velocity = 0.0;
                    return 0.0;
                }
                let decel = k * 25.0;
                let sign = self.velocity.signum();
                let next_mag = (self.velocity.abs() - decel * dt_secs).max(0.0);
                let next_vel = sign * next_mag;
                let step = 0.5 * (self.velocity + next_vel) * dt_secs;
                self.velocity = if next_vel.abs() < physics.stop_threshold {
                    0.0
                } else {
                    next_vel
                };
                step
            }
        }
    }

    fn is_active(&self) -> bool {
        self.velocity != 0.0 || self.remaining != 0.0
    }

    fn cancel(&mut self) {
        self.velocity = 0.0;
        self.remaining = 0.0;
        self.combo = 0.0;
        self.last_impulse_at = None;
        self.finger_vel = 0.0;
        self.last_finger_at = None;
        self.coasting_touchpad = false;
    }
}

#[derive(Debug, Default)]
pub struct ScrollEngine {
    axes: [AxisState; 2],
}

impl ScrollEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_wheel(&mut self, axis: u32, delta: f64, physics: &ScrollPhysics) {
        self.push_wheel_at(axis, delta, physics, Instant::now());
    }

    pub fn push_wheel_at(&mut self, axis: u32, delta: f64, physics: &ScrollPhysics, now: Instant) {
        if let Some(state) = self.axes.get_mut(axis as usize) {
            state.add_wheel_impulse(delta, physics, now);
        }
    }

    pub fn push_touchpad(&mut self, axis: u32, scaled_delta: f64, now: Instant) {
        if let Some(state) = self.axes.get_mut(axis as usize) {
            state.push_touchpad_sample(scaled_delta, now);
        }
    }

    pub fn release_touchpad(&mut self, axis: u32, tp: &TouchpadConfig, now: Instant) {
        if let Some(state) = self.axes.get_mut(axis as usize) {
            state.release_touchpad(tp, now);
        }
    }

    pub fn is_axis_active(&self, axis: usize) -> bool {
        self.axes.get(axis).is_some_and(|a| a.is_active())
    }

    pub fn is_active(&self) -> bool {
        self.axes[0].is_active() || self.axes[1].is_active()
    }

    pub fn max_velocity(&self) -> f64 {
        self.axes[0].velocity.abs().max(self.axes[1].velocity.abs())
    }

    pub fn tick(&mut self, dt_secs: f64, physics: &ScrollPhysics, tp: &TouchpadConfig) -> [f64; 2] {
        [
            self.axes[0].tick(dt_secs, physics, tp),
            self.axes[1].tick(dt_secs, physics, tp),
        ]
    }

    pub fn cancel(&mut self) {
        self.axes[0].cancel();
        self.axes[1].cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn wheel_impulse_conserves_distance_across_all_curves() {
        let tp = TouchpadConfig::default();
        for curve in [
            ScrollCurve::Exponential,
            ScrollCurve::Spring,
            ScrollCurve::Linear,
        ] {
            let mut engine = ScrollEngine::new();
            let physics = ScrollPhysics {
                curve,
                target_hz: None,
                step_size: 1.0,
                friction: 10.0,
                acceleration: 1.0,
                stop_threshold: 0.01,
                ..Default::default()
            };
            engine.push_wheel(0, 15.0, &physics);
            assert!(engine.is_active());

            let dt = 1.0 / 144.0;
            let mut total = 0.0;
            for _ in 0..400 {
                total += engine.tick(dt, &physics, &tp)[0];
            }
            assert!(!engine.is_active(), "curve {curve} still active");
            assert!(
                (total - 15.0).abs() < 0.25,
                "curve {curve}: expected ~15.0, got {total}"
            );
        }
    }

    #[test]
    fn reverse_scroll_and_cancel_zero_velocity() {
        let mut engine = ScrollEngine::new();
        let physics = ScrollPhysics::default();
        let tp = TouchpadConfig::default();

        engine.push_wheel(0, 15.0, &physics);
        assert!(engine.is_active());

        engine.push_wheel(0, -15.0, &physics);
        let step = engine.tick(1.0 / 144.0, &physics, &tp)[0];
        assert!(step < 0.0);

        engine.cancel();
        assert!(!engine.is_active());
    }

    #[test]
    fn spring_never_reverses_under_20hz_stall() {
        let mut engine = ScrollEngine::new();
        let physics = ScrollPhysics::for_preset(velour_common::ProfilePreset::Snappy);
        let tp = TouchpadConfig::default();
        engine.push_wheel(0, 15.0, &physics);

        let dt = 0.05;
        let mut total = 0.0;
        for _ in 0..40 {
            let step = engine.tick(dt, &physics, &tp)[0];
            assert!(step >= 0.0, "spring reversed under stall: {step}");
            total += step;
        }
        let expected = 15.0 * physics.step_size;
        assert!((total - expected).abs() < 0.1, "expected ~{expected}, got {total}");
    }

    #[test]
    fn dynamic_acceleration_scales_only_on_rapid_ticks() {
        let physics = ScrollPhysics::for_preset(velour_common::ProfilePreset::Smooth);
        let tp = TouchpadConfig::default();
        let t0 = Instant::now();

        let mut slow = ScrollEngine::new();
        slow.push_wheel_at(0, 15.0, &physics, t0);
        slow.push_wheel_at(0, 15.0, &physics, t0 + Duration::from_millis(600));
        let mut slow_total = 0.0;
        for _ in 0..400 {
            slow_total += slow.tick(1.0 / 144.0, &physics, &tp)[0];
        }

        let mut fast = ScrollEngine::new();
        fast.push_wheel_at(0, 15.0, &physics, t0);
        fast.push_wheel_at(0, 15.0, &physics, t0 + Duration::from_millis(25));
        fast.push_wheel_at(0, 15.0, &physics, t0 + Duration::from_millis(50));
        let mut fast_total = 0.0;
        for _ in 0..400 {
            fast_total += fast.tick(1.0 / 144.0, &physics, &tp)[0];
        }

        let base_two_ticks = 2.0 * 15.0 * physics.step_size;
        assert!(
            (slow_total - base_two_ticks).abs() < 1.5,
            "slow ticks should stay near base {base_two_ticks}, got {slow_total}"
        );
        let base_three_ticks = 3.0 * 15.0 * physics.step_size;
        assert!(
            fast_total > base_three_ticks * 1.08,
            "rapid ticks should accelerate beyond {base_three_ticks}, got {fast_total}"
        );
    }

    #[test]
    fn touchpad_momentum_coasts_on_release() {
        let mut engine = ScrollEngine::new();
        let physics = ScrollPhysics::default();
        let tp = TouchpadConfig {
            enabled: true,
            sensitivity: 1.0,
            momentum: true,
            friction: 10.0,
            stop_threshold: 0.5,
        };
        let t0 = Instant::now();
        engine.push_touchpad(0, 8.0, t0);
        engine.push_touchpad(0, 8.0, t0 + Duration::from_millis(10));
        engine.release_touchpad(0, &tp, t0 + Duration::from_millis(15));
        assert!(engine.is_active());

        let mut coasted = 0.0;
        for _ in 0..200 {
            coasted += engine.tick(1.0 / 144.0, &physics, &tp)[0];
        }
        assert!(!engine.is_active());
        assert!(coasted > 10.0, "expected touchpad momentum coast > 10, got {coasted}");
    }
}
