//! When to try again after a connection fails or drops.

use std::time::Duration;

/// Exponential backoff with jitter. The client that owns the protocol drives
/// it, because reconnecting means redoing protocol state (hello, subscribe,
/// sizes) that the byte stream knows nothing about:
///
/// ```text
/// loop {
///     match transports.connect(&target) {
///         Err(e) if e.is_permanent() => break report(e),   // fix config / install
///         Err(_) => sleep(backoff.next(None)),
///         Ok(conn) => { run(conn); let closed = handle.closed().await;
///                       if closed.by_us || closed.is_permanent() { break }
///                       sleep(backoff.next(Some(closed.lasted))) }
///     }
/// }
/// ```
#[derive(Clone, Debug)]
pub struct Backoff {
    /// The first wait.
    pub first: Duration,
    /// The longest wait.
    pub max: Duration,
    /// A connection that stayed up this long was healthy: start over.
    pub healthy: Duration,
    failures: u32,
}

impl Default for Backoff {
    fn default() -> Self {
        Backoff { first: Duration::from_millis(250), max: Duration::from_secs(30), healthy: Duration::from_secs(20), failures: 0 }
    }
}

impl Backoff {
    pub fn new() -> Self {
        Self::default()
    }

    /// How long to wait before the next attempt. `lasted`: how long the
    /// connection that just ended was up, `None` when the attempt failed.
    pub fn next(&mut self, lasted: Option<Duration>) -> Duration {
        if lasted.is_some_and(|d| d >= self.healthy) {
            self.failures = 0;
        }
        let base = self.first.saturating_mul(1u32 << self.failures.min(16)).min(self.max);
        self.failures = self.failures.saturating_add(1);
        jitter(base)
    }

    /// Forget past failures (the user asked to reconnect, the config changed).
    pub fn reset(&mut self) {
        self.failures = 0;
    }
}

/// ±20%, so a machine's clients don't all retry in step after it comes back.
fn jitter(d: Duration) -> Duration {
    d.mul_f64(0.8 + 0.4 * fastrand::f64())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubles_up_to_the_max_and_resets_after_a_healthy_connection() {
        let mut b = Backoff::new();
        let near = |d: Duration, ms: u64| {
            let ms = ms as f64;
            let got = d.as_secs_f64() * 1000.0;
            assert!(got >= ms * 0.8 - 0.001 && got <= ms * 1.2 + 0.001, "{got} vs {ms}");
        };
        near(b.next(None), 250);
        near(b.next(None), 500);
        near(b.next(Some(Duration::from_secs(1))), 1000);
        for _ in 0..10 {
            b.next(None);
        }
        near(b.next(None), 30_000);
        near(b.next(Some(Duration::from_secs(60))), 250);
        b.next(None);
        b.reset();
        near(b.next(None), 250);
    }

    /// Real spread, not a clock's low digits (zero on macOS, which counts
    /// microseconds).
    #[test]
    fn jitter_spreads_the_waits() {
        let base = Duration::from_secs(1);
        let waits: Vec<Duration> = (0..200).map(|_| jitter(base)).collect();
        assert!(waits.iter().all(|w| *w >= base.mul_f64(0.8) && *w <= base.mul_f64(1.2)));
        let mut ms: Vec<u128> = waits.iter().map(|w| w.as_millis()).collect();
        ms.sort();
        ms.dedup();
        assert!(ms.len() > 50, "only {} distinct waits", ms.len());
        let (lo, hi) = (waits.iter().min().unwrap(), waits.iter().max().unwrap());
        assert!(*lo < base.mul_f64(0.9) && *hi > base.mul_f64(1.1), "{lo:?}..{hi:?}");
    }
}
