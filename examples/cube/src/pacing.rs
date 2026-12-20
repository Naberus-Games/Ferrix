//! Return predictable drawable waits to the event loop so it can service
//! input before acquisition. `VSync` mode phase-locks to the monitor refresh
//! period and wakes ahead of the hardware release edge; uncapped mode tracks
//! backpressure and gives up delay whenever drawables arrive immediately.
use std::time::{Duration, Instant};

/// Wake ahead of the next `VSync` edge so event-loop timer jitter is absorbed
/// before acquisition and hardware `VSync` stabilizes the release edge.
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
                // Anchor to the observed hardware release edge so drift or
                // dynamic refresh changes never accumulate backlog or grow
                // sleep past one refresh period.
                self.anchored = true;
                Some(acquired + period.saturating_sub(lead))
            } else if self.anchored {
                // A drawable was already free (extra pool slot or late timer
                // wakeup): gently walk back toward the hardware VSync edge
                // without collapsing delay into back-to-back submissions.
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
        // Uncapped: keep headroom for timer jitter. Grow slowly on isolated
        // long waits, but give up the delay quickly when drawables are free.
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

#[test]
fn follows_backpressure_and_recovers() {
    let now = Instant::now();
    let mut p = Pacer::default();
    for _ in 0..40 {
        let wait = Duration::from_millis(8).saturating_sub(p.delay);
        p.presented(now, now, wait);
    }
    assert!((Duration::from_millis(6)..Duration::from_millis(7)).contains(&p.delay));
    for _ in 0..8 {
        p.presented(now, now, Duration::ZERO);
    }
    assert_eq!(p.deadline, None);
    p.presented(now, now, Duration::from_secs(1));
    assert_eq!(p.delay, Duration::from_millis(1));
}

#[test]
fn vsync_anchors_holds_phase_and_handles_overrun() {
    let period = Duration::from_nanos(8_333_333);
    let lead = VSYNC_LEAD;
    let t0 = Instant::now();
    let mut p = Pacer::new(Some(period));

    // Before first blocking acquire, do not sleep so initial queue anchors.
    p.presented(
        t0,
        t0 + Duration::from_micros(300),
        Duration::from_micros(30),
    );
    assert_eq!(p.deadline, None);

    // Blocking acquire anchors to the release edge minus lead.
    let v0 = t0 + Duration::from_millis(4);
    p.presented(
        v0,
        v0 + Duration::from_micros(400),
        Duration::from_millis(1),
    );
    let d1 = v0 + period.saturating_sub(lead);
    assert_eq!(p.deadline, Some(d1));

    // Free drawable after anchoring gently nudges back toward the VSync edge
    // instead of collapsing delay into a burst.
    let free = d1 + Duration::from_micros(600);
    p.presented(
        free,
        free + Duration::from_micros(400),
        Duration::from_micros(40),
    );
    assert_eq!(
        p.deadline,
        Some(d1 + period.saturating_sub(VSYNC_RELOCK_NUDGE))
    );

    // A missed VSync re-anchors cleanly without pushing delay past one period.
    let missed = d1 + period + Duration::from_millis(10);
    p.presented(
        missed,
        missed + Duration::from_micros(400),
        Duration::from_millis(10),
    );
    assert_eq!(p.deadline, Some(missed + period.saturating_sub(lead)));

    // If encode/present overran past the next deadline, redraw immediately.
    p.presented(missed, missed + period, Duration::from_millis(1));
    assert_eq!(p.deadline, None);
}

#[test]
fn vsync_clamps_lead_for_high_refresh_rates() {
    let period = Duration::from_micros(4_000);
    let t0 = Instant::now();
    let mut p = Pacer::new(Some(period));
    p.presented(
        t0,
        t0 + Duration::from_micros(200),
        Duration::from_millis(1),
    );
    assert_eq!(p.deadline, Some(t0 + Duration::from_micros(3_000)));
}
