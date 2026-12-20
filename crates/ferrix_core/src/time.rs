//! Fixed simulation timing independent of rendering cadence.
use std::time::Duration;

#[derive(Debug, Clone, Copy)]
pub struct FrameTime {
    /// Unmodified wall time supplied by the caller.
    pub elapsed: Duration,
    /// Number of simulation updates to execute this frame.
    pub steps: u16,
    /// Simulation seconds per update.
    pub step_seconds: f32,
    /// Fraction of the next tick accumulated, in [0, 1).
    pub alpha: f64,
    /// Whole ticks discarded to bound catch-up after a stall.
    pub dropped_steps: u128,
}

#[derive(Debug, Clone)]
pub struct FixedClock {
    hz: u16,
    max_steps: u16,
    phase: u32,
}

impl Default for FixedClock {
    fn default() -> Self {
        Self::new(60, 8)
    }
}

impl FixedClock {
    /// # Panics
    /// Panics if the update rate or per-frame step limit is zero.
    #[must_use]
    pub fn new(hz: u16, max_steps: u16) -> Self {
        assert!(
            hz > 0 && max_steps > 0,
            "rate and step limit must be positive"
        );
        Self {
            hz,
            max_steps,
            phase: 0,
        }
    }

    /// Feed a measured frame delta or a reproducible test interval.
    #[must_use]
    pub fn advance(&mut self, elapsed: Duration) -> FrameTime {
        // Count billionths of a tick so rates like 60 Hz never round a tick to ns.
        const UNIT: u128 = 1_000_000_000;
        let total = elapsed.as_nanos() * u128::from(self.hz) + u128::from(self.phase);
        let due = total / UNIT;
        self.phase = u32::try_from(total % UNIT).unwrap_or_default();
        let steps = u16::try_from(due).unwrap_or(u16::MAX).min(self.max_steps);
        FrameTime {
            elapsed,
            steps,
            step_seconds: 1.0 / f32::from(self.hz),
            alpha: f64::from(self.phase) / 1_000_000_000.0,
            dropped_steps: due - u128::from(steps),
        }
    }
}
