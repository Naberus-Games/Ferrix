//! Return predictable drawable waits to the event loop so it can service
//! input before acquisition. `VSync` mode phase-locks to the monitor refresh
//! period and wakes ahead of the hardware release edge; uncapped mode tracks
//! backpressure and gives up delay whenever drawables arrive immediately.
use std::time::{Duration, Instant};

const VSYNC_LEAD: Duration = Duration::from_micros(2000);
const VSYNC_SNAP_THRESHOLD: Duration = Duration::from_micros(250);
const VSYNC_RELOCK_NUDGE: Duration = Duration::from_micros(250);
const UNCAPPED_MARGIN: Duration = Duration::from_micros(1500);

#[derive(Default)]
pub struct Pacer {
    vsync_period: Option<Duration>,
    anchored: bool,
    delay: Duration,
    pub deadline: Option<Instant>,
}

impl Pacer {
    #[must_use]
    pub fn new(vsync_period: Option<Duration>) -> Self {
        Self {
            vsync_period,
            anchored: false,
            delay: Duration::ZERO,
            deadline: None,
        }
    }

    pub fn reset(&mut self, vsync_period: Option<Duration>) {
        self.vsync_period = vsync_period;
        self.anchored = false;
        self.delay = Duration::ZERO;
        self.deadline = None;
    }

    pub fn presented(&mut self, acquired: Instant, now: Instant, acquire: Duration) {
        if let Some(period) = self.vsync_period {
            let lead = VSYNC_LEAD.min(period / 4);
            let nudge = VSYNC_RELOCK_NUDGE.min(lead / 2);
            let next = if acquire > VSYNC_SNAP_THRESHOLD {
                self.anchored = true;
                Some(acquired + period.saturating_sub(lead))
            } else if self.anchored {
                Some(
                    self.deadline
                        .map_or(acquired + period.saturating_sub(lead), |d| {
                            d + period.saturating_sub(nudge)
                        }),
                )
            } else {
                None
            };
            self.deadline = next.filter(|&d| d > now);
            return;
        }
        self.delay = if acquire < Duration::from_micros(250) {
            self.delay / 2
        } else if acquire > UNCAPPED_MARGIN {
            (self.delay
                + acquire
                    .saturating_sub(UNCAPPED_MARGIN)
                    .min(Duration::from_millis(4))
                    / 4)
            .min(Duration::from_millis(12))
        } else {
            self.delay
                .saturating_sub(UNCAPPED_MARGIN.saturating_sub(acquire) / 2)
        };
        if self.delay < Duration::from_micros(200) {
            self.delay = Duration::ZERO;
        }
        self.deadline = (!self.delay.is_zero()).then(|| now + self.delay);
    }
}
