//! Host events and the long-poll that delivers them.
//!
//! Home Assistant keeps one `GET /v1/events` open per host. When something
//! happens (the agent starts or stops, the machine is about to sleep or has
//! just woken) the event is appended here and every waiting request is
//! answered at once. Nothing is pushed out of the host: the agent needs no
//! HTTP client, no idea of HA's address and no second secret.
//!
//! Events carry a sequence number. A client passes the last one it saw, plus
//! the `instance` it came from, and gets everything newer. A different or
//! missing instance means the agent restarted since: the reply is then
//! marked `reset` and carries what the ring still holds.

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::util::{boottime, hex, round, wall};

/// Events kept for a client that reconnects after missing some.
const RING: usize = 64;
/// A client that hasn't polled for this long is not waiting for anything,
/// so a suspend doesn't wait to deliver to it.
const SUBSCRIBER_FRESH: f64 = 120.0;
/// A suspend announced this long ago with no wake-up since didn't happen
/// (the sampler would have noticed a sleep), so stop reporting it.
const SUSPEND_PENDING_MAX: f64 = 600.0;

#[derive(Clone, Debug, Serialize)]
pub struct Event {
    pub seq: u64,
    /// Unix time.
    pub time: f64,
    /// `started`, `stopping`, `suspend`, `resume`, `hung_task`, `ups` or
    /// `packages`.
    pub event: &'static str,
    /// `stopping`: `reboot`, `shutdown` or `service`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// `resume`: seconds asleep, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slept: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct Batch {
    pub instance: String,
    /// The newest sequence number, whether or not it is in `events`.
    pub seq: u64,
    /// The client's instance didn't match: `events` is the whole ring.
    pub reset: bool,
    /// A suspend has been announced and the machine hasn't slept yet (other
    /// sleep hooks may take a while). Keep treating it as asleep.
    pub suspending: bool,
    pub events: Vec<Event>,
}

#[derive(Default)]
struct Inner {
    seq: u64,
    ring: VecDeque<Event>,
    /// Highest seq written to a client.
    delivered: u64,
    /// CLOCK_BOOTTIME of the last poll, so time asleep counts.
    last_poll: Option<f64>,
    /// CLOCK_BOOTTIME of the last suspend and resume, to merge the hook's
    /// resume with the sampler's detection of the same wake-up.
    last_suspend: Option<f64>,
    last_resume: Option<f64>,
}

pub struct Events {
    pub instance: String,
    /// Unix time the agent started.
    pub started: f64,
    inner: Mutex<Inner>,
    cv: Condvar,
}

fn suspending(inner: &Inner) -> bool {
    inner.last_suspend.is_some_and(|s| inner.last_resume.is_none_or(|r| r < s) && boottime() - s < SUSPEND_PENDING_MAX)
}

fn lock(m: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Default for Events {
    fn default() -> Self {
        Self::new()
    }
}

impl Events {
    pub fn new() -> Self {
        let mut b = [0u8; 8];
        if aws_lc_rs::rand::fill(&mut b).is_err() {
            // Uniqueness across restarts is all that matters here.
            b = (wall().to_bits() ^ u64::from(std::process::id())).to_le_bytes();
        }
        Events { instance: hex(&b), started: round(wall(), 3), inner: Mutex::default(), cv: Condvar::new() }
    }

    fn push_locked(&self, inner: &mut Inner, event: &'static str, reason: Option<String>, slept: Option<f64>) -> u64 {
        inner.seq += 1;
        let e = Event { seq: inner.seq, time: round(wall(), 3), event, reason, slept };
        inner.ring.push_back(e);
        while inner.ring.len() > RING {
            inner.ring.pop_front();
        }
        self.cv.notify_all();
        inner.seq
    }

    pub fn push(&self, event: &'static str, reason: Option<String>) -> u64 {
        let mut inner = lock(&self.inner);
        if event == "suspend" {
            inner.last_suspend = Some(boottime());
        }
        self.push_locked(&mut inner, event, reason, None)
    }

    /// Record a wake-up. The sleep hook and the sampler both notice the same
    /// one, seconds apart; whichever comes second is folded into the first.
    /// Returns the event's seq, or None if it was a duplicate.
    pub fn resumed(&self, slept: Option<f64>) -> Option<u64> {
        let mut inner = lock(&self.inner);
        let now = boottime();
        if let Some(t) = inner.last_resume {
            let since_suspend_ok = inner.last_suspend.is_none_or(|s| s < t);
            if now - t < 60.0 && since_suspend_ok {
                // Same wake-up. Fill in the duration if the first report
                // didn't know it.
                if let (Some(s), Some(e)) = (slept, inner.ring.iter_mut().rev().find(|e| e.event == "resume")) {
                    e.slept.get_or_insert(round(s, 0));
                }
                return None;
            }
        }
        let slept = slept.or_else(|| inner.last_suspend.map(|s| now - s)).map(|s| round(s, 0));
        inner.last_resume = Some(now);
        Some(self.push_locked(&mut inner, "resume", None, slept))
    }

    pub fn suspending(&self) -> bool {
        suspending(&lock(&self.inner))
    }

    /// Wait up to `timeout` for events newer than `since`.
    pub fn wait(&self, instance: Option<&str>, since: u64, timeout: Duration) -> Batch {
        let deadline = Instant::now() + timeout;
        let mut inner = lock(&self.inner);
        inner.last_poll = Some(boottime());
        if instance != Some(self.instance.as_str()) || since > inner.seq {
            return Batch {
                instance: self.instance.clone(),
                seq: inner.seq,
                reset: true,
                suspending: suspending(&inner),
                events: inner.ring.iter().cloned().collect(),
            };
        }
        loop {
            if inner.seq > since {
                let events: Vec<Event> = inner.ring.iter().filter(|e| e.seq > since).cloned().collect();
                return Batch {
                    instance: self.instance.clone(),
                    seq: inner.seq,
                    reset: false,
                    suspending: suspending(&inner),
                    events,
                };
            }
            let now = Instant::now();
            if now >= deadline {
                return Batch {
                    instance: self.instance.clone(),
                    seq: inner.seq,
                    reset: false,
                    suspending: suspending(&inner),
                    events: Vec::new(),
                };
            }
            inner = self.cv.wait_timeout(inner, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Called once a batch has been written to a client.
    pub fn delivered(&self, seq: u64) {
        let mut inner = lock(&self.inner);
        if seq > inner.delivered {
            inner.delivered = seq;
            self.cv.notify_all();
        }
    }

    /// Block until `seq` has reached a client, for at most `timeout`. Returns
    /// at once if nobody has polled recently: there is no one to tell.
    pub fn wait_delivered(&self, seq: u64, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut inner = lock(&self.inner);
        if inner.last_poll.is_none_or(|t| boottime() - t > SUBSCRIBER_FRESH) {
            return false;
        }
        loop {
            if inner.delivered >= seq {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            inner = self.cv.wait_timeout(inner, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn reset_then_incremental() {
        let ev = Events::new();
        ev.push("started", None);
        let b = ev.wait(None, 0, Duration::ZERO);
        assert!(b.reset);
        assert_eq!(b.events.len(), 1);
        let b = ev.wait(Some(&ev.instance), b.seq, Duration::from_millis(10));
        assert!(!b.reset && b.events.is_empty());
        ev.push("suspend", None);
        let b = ev.wait(Some(&ev.instance), 1, Duration::ZERO);
        assert_eq!(b.events.iter().map(|e| e.event).collect::<Vec<_>>(), ["suspend"]);
        // A seq from the future (a restarted agent that kept its instance
        // id would be a bug, but be safe) is a reset too.
        assert!(ev.wait(Some(&ev.instance), 99, Duration::ZERO).reset);
    }

    #[test]
    fn long_poll_wakes_on_push() {
        let ev = Arc::new(Events::new());
        let (e2, inst) = (ev.clone(), ev.instance.clone());
        let t = std::thread::spawn(move || e2.wait(Some(&inst), 0, Duration::from_secs(10)));
        std::thread::sleep(Duration::from_millis(50));
        let t0 = Instant::now();
        ev.push("stopping", Some("reboot".into()));
        let b = t.join().unwrap();
        assert!(t0.elapsed() < Duration::from_secs(2));
        assert_eq!(b.events[0].reason.as_deref(), Some("reboot"));
    }

    #[test]
    fn duplicate_resume_is_merged() {
        let ev = Events::new();
        ev.push("suspend", None);
        assert!(ev.suspending());
        assert!(ev.resumed(None).is_some());
        assert!(!ev.suspending());
        // The sampler notices the same wake-up a few seconds later.
        assert!(ev.resumed(Some(3600.0)).is_none());
        let b = ev.wait(None, 0, Duration::ZERO);
        let r = b.events.iter().find(|e| e.event == "resume").unwrap();
        assert!(r.slept.is_some());
        // A later sleep is a new resume.
        ev.push("suspend", None);
        assert!(ev.resumed(None).is_some());
    }

    #[test]
    fn delivery_wait() {
        let ev = Arc::new(Events::new());
        // Nobody polling: don't wait.
        let s = ev.push("suspend", None);
        let t0 = Instant::now();
        assert!(!ev.wait_delivered(s, Duration::from_secs(5)));
        assert!(t0.elapsed() < Duration::from_secs(1));
        // A subscriber exists and takes it.
        ev.wait(Some(&ev.instance), s, Duration::ZERO);
        let s = ev.push("suspend", None);
        let e2 = ev.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            e2.delivered(s);
        });
        assert!(ev.wait_delivered(s, Duration::from_secs(5)));
    }
}
