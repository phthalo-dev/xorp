//! When each of a server's polls is due: the intervals, the failure backoff
//! and the one-in-flight rule. Pure; the clock is passed in.

use std::time::{Duration, Instant};

/// A request a server's poller repeats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PollKind {
    /// `/cluster/resources`.
    Resources,
    /// `/cluster/status`.
    Status,
    /// `/cluster/tasks`.
    Tasks,
}

impl PollKind {
    pub const ALL: [PollKind; 3] = [PollKind::Resources, PollKind::Status, PollKind::Tasks];

    /// The wait after a success.
    pub fn interval(self) -> Duration {
        match self {
            PollKind::Resources | PollKind::Tasks => Duration::from_secs(5),
            PollKind::Status => Duration::from_secs(60),
        }
    }

    fn index(self) -> usize {
        match self {
            PollKind::Resources => 0,
            PollKind::Status => 1,
            PollKind::Tasks => 2,
        }
    }
}

/// The first wait after a failure; it doubles per consecutive failure.
const BACKOFF_FIRST: Duration = Duration::from_secs(5);
/// The longest wait after a failure.
const BACKOFF_CAP: Duration = Duration::from_secs(30);

/// The wait after the `failures`-th consecutive failure (1-based):
/// 5, 10, 20, 30, 30… seconds.
pub fn backoff(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(16);
    (BACKOFF_FIRST * 2u32.pow(doublings)).min(BACKOFF_CAP)
}

#[derive(Debug, Clone, Copy)]
struct KindClock {
    next: Instant,
    in_flight: bool,
    failures: u32,
}

/// One server's poll schedule. Every kind is due at creation (so
/// `/cluster/status` runs on connect); a kind is never due while it is in
/// flight.
///
/// A clock made with [`before_probe`](Self::before_probe) is shut: only
/// `Status` (whose job starts with the trust probe) is due until
/// [`opened`](Self::opened).
#[derive(Debug, Clone)]
pub struct PollClock {
    kinds: [KindClock; 3],
    open: bool,
}

impl PollClock {
    /// Every kind due now.
    pub fn new(now: Instant) -> PollClock {
        let kind = KindClock {
            next: now,
            in_flight: false,
            failures: 0,
        };
        PollClock {
            kinds: [kind; 3],
            open: true,
        }
    }

    /// Only `Status` due now; the others wait for [`opened`](Self::opened).
    pub fn before_probe(now: Instant) -> PollClock {
        PollClock {
            open: false,
            ..PollClock::new(now)
        }
    }

    /// The probe succeeded: the other kinds may run (at once, if their
    /// wait is over).
    pub fn opened(&mut self) {
        self.open = true;
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    fn kind(&self, kind: PollKind) -> &KindClock {
        &self.kinds[kind.index()]
    }

    fn kind_mut(&mut self, kind: PollKind) -> &mut KindClock {
        &mut self.kinds[kind.index()]
    }

    /// Whether `kind` should start now: not in flight, its wait is over,
    /// and (unless it is `Status`) the clock is open.
    pub fn due(&self, kind: PollKind, now: Instant) -> bool {
        let k = self.kind(kind);
        (self.open || kind == PollKind::Status) && !k.in_flight && now >= k.next
    }

    /// `kind`'s request has been sent; it is not due again until
    /// [`finished`](Self::finished). `now` is ignored (the schedule runs
    /// from when a request finishes); it is taken for symmetry.
    pub fn started(&mut self, kind: PollKind, now: Instant) {
        let _ = now;
        self.kind_mut(kind).in_flight = true;
    }

    /// `kind`'s request ended. A success schedules the next one after the
    /// kind's interval and resets the backoff; a failure waits
    /// [`backoff`]`(consecutive failures)`.
    pub fn finished(&mut self, kind: PollKind, ok: bool, now: Instant) {
        let k = self.kind_mut(kind);
        k.in_flight = false;
        if ok {
            k.failures = 0;
            k.next = now + kind.interval();
        } else {
            k.failures = k.failures.saturating_add(1);
            k.next = now + backoff(k.failures);
        }
    }

    /// Makes `kind` due at once, unless it is in flight (its result is on
    /// the way). The backoff count is kept.
    pub fn poll_now(&mut self, kind: PollKind, now: Instant) {
        let k = self.kind_mut(kind);
        if !k.in_flight {
            k.next = k.next.min(now);
        }
    }

    pub fn in_flight(&self, kind: PollKind) -> bool {
        self.kind(kind).in_flight
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    /// The first instant at or after `from` (stepping 1 s, as the poll loop
    /// ticks) at which `kind` is due, as seconds after `t0`.
    fn next_due(clock: &PollClock, kind: PollKind, t0: Instant, from: u64) -> u64 {
        (from..from + 600)
            .find(|&s| clock.due(kind, t0 + secs(s)))
            .expect("due within 10 minutes")
    }

    #[test]
    fn poll_never_overlaps_and_backs_off() {
        let t0 = Instant::now();
        let mut c = PollClock::new(t0);
        let r = PollKind::Resources;
        assert!(c.due(r, t0), "due on start");

        c.started(r, t0);
        assert!(c.in_flight(r));
        for s in 0..120 {
            assert!(!c.due(r, t0 + secs(s)), "never due while in flight ({s} s)");
        }

        // Fails at t=100: then 5, 10, 20, 30, 30 seconds later.
        let mut t = 100;
        for wait in [5, 10, 20, 30, 30, 30] {
            c.finished(r, false, t0 + secs(t));
            assert!(!c.in_flight(r));
            assert!(!c.due(r, t0 + secs(t + wait - 1)));
            assert_eq!(next_due(&c, r, t0, t), t + wait);
            t += wait;
            c.started(r, t0 + secs(t));
            assert!(!c.due(r, t0 + secs(t + 100)));
        }

        // A success resets the backoff: 5 s, and the next failure is 5 s too.
        c.finished(r, true, t0 + secs(t));
        assert_eq!(next_due(&c, r, t0, t), t + 5);
        t += 5;
        c.started(r, t0 + secs(t));
        c.finished(r, false, t0 + secs(t));
        assert_eq!(next_due(&c, r, t0, t), t + 5);
    }

    #[test]
    fn backoff_curve() {
        let waits: Vec<u64> = (1..=7).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(waits, vec![5, 10, 20, 30, 30, 30, 30]);
        assert_eq!(backoff(u32::MAX), secs(30));
    }

    #[test]
    fn status_polls_every_minute_and_on_start() {
        let t0 = Instant::now();
        let mut c = PollClock::new(t0);
        let s = PollKind::Status;
        assert!(c.due(s, t0), "on connect");
        c.started(s, t0);
        c.finished(s, true, t0 + secs(1));
        assert!(!c.due(s, t0 + secs(60)));
        assert_eq!(next_due(&c, s, t0, 1), 61);

        c.started(s, t0 + secs(61));
        c.finished(s, true, t0 + secs(62));
        assert_eq!(next_due(&c, s, t0, 62), 122);

        // A failed status poll backs off like the others, then returns to
        // once a minute.
        c.started(s, t0 + secs(122));
        c.finished(s, false, t0 + secs(122));
        assert_eq!(next_due(&c, s, t0, 122), 127);
        c.started(s, t0 + secs(127));
        c.finished(s, true, t0 + secs(127));
        assert_eq!(next_due(&c, s, t0, 127), 187);

        // A new clock (a reconnect) polls status at once.
        let c = PollClock::new(t0 + secs(200));
        assert!(c.due(s, t0 + secs(200)));
    }

    #[test]
    fn tasks_and_resources_independent() {
        let t0 = Instant::now();
        let mut c = PollClock::new(t0);
        let (r, k) = (PollKind::Resources, PollKind::Tasks);
        assert!(c.due(r, t0) && c.due(k, t0));

        c.started(r, t0);
        assert!(c.due(k, t0), "resources in flight doesn't hold tasks back");
        c.started(k, t0);
        c.finished(k, true, t0 + secs(1));
        assert_eq!(next_due(&c, k, t0, 1), 6);
        assert!(!c.due(r, t0 + secs(6)), "resources still in flight");

        // Resources failing backs off resources only.
        c.finished(r, false, t0 + secs(2));
        c.started(r, t0 + secs(7));
        c.finished(r, false, t0 + secs(7));
        assert_eq!(next_due(&c, r, t0, 7), 17);
        c.started(k, t0 + secs(6));
        c.finished(k, true, t0 + secs(6));
        assert_eq!(next_due(&c, k, t0, 6), 11);

        // Status is untouched by either.
        assert!(c.due(PollKind::Status, t0 + secs(7)));
    }

    #[test]
    fn before_probe_only_status_is_due() {
        let t0 = Instant::now();
        let mut c = PollClock::before_probe(t0);
        let (s, r, k) = (PollKind::Status, PollKind::Resources, PollKind::Tasks);
        assert!(c.due(s, t0));
        assert!(!c.due(r, t0 + secs(100)) && !c.due(k, t0 + secs(100)));

        // A failed probe backs off; the others stay shut.
        c.started(s, t0);
        c.finished(s, false, t0);
        assert_eq!(next_due(&c, s, t0, 0), 5);
        assert!(!c.due(r, t0 + secs(100)));
        c.poll_now(r, t0 + secs(1));
        assert!(!c.due(r, t0 + secs(1)), "poll_now doesn't open the gate");

        // The probe succeeds: resources and tasks are due at once.
        c.started(s, t0 + secs(5));
        c.opened();
        assert!(c.due(r, t0 + secs(5)) && c.due(k, t0 + secs(5)));
        assert!(!c.due(s, t0 + secs(5)), "status still in flight");
        assert!(c.is_open());
        assert!(PollClock::new(t0).is_open());
    }

    #[test]
    fn poll_now_makes_due_unless_in_flight() {
        let t0 = Instant::now();
        let mut c = PollClock::new(t0);
        let (s, r) = (PollKind::Status, PollKind::Resources);
        c.started(s, t0);
        c.finished(s, true, t0);
        assert!(!c.due(s, t0 + secs(10)));
        c.poll_now(s, t0 + secs(10));
        assert!(c.due(s, t0 + secs(10)), "due at once");
        c.started(s, t0 + secs(10));
        c.finished(s, true, t0 + secs(11));
        assert_eq!(next_due(&c, s, t0, 11), 71, "back to the normal interval");

        // In flight: poll_now changes nothing, and finishing schedules as
        // usual.
        c.started(r, t0);
        c.poll_now(r, t0 + secs(1));
        assert!(!c.due(r, t0 + secs(1)));
        assert!(c.in_flight(r));
        c.finished(r, true, t0 + secs(2));
        assert_eq!(next_due(&c, r, t0, 2), 7);

        // During a backoff wait it cuts the wait short.
        c.started(r, t0 + secs(7));
        c.finished(r, false, t0 + secs(7));
        c.started(r, t0 + secs(12));
        c.finished(r, false, t0 + secs(12));
        assert!(!c.due(r, t0 + secs(13)));
        c.poll_now(r, t0 + secs(13));
        assert!(c.due(r, t0 + secs(13)));
    }
}
