//! Per-provider request pacing (§2.5 "a governor limit per provider").
//!
//! * Optional steady rate (`network.rate_limit_rpm`, Advanced): requests are spaced
//!   `60 s / rpm` apart (no burst beyond one).
//! * **Cool-down:** a `429` with `Retry-After` pauses *every* call to that provider until the time
//!   has passed, not just the call that hit it, so parallel embed batches don't hammer a limited
//!   account.
//! * Waiting is cancellable.
//!
//! A small hand-rolled limiter replaces the planned `governor` dependency (same behaviour for one
//! key; fewer dependencies).

use std::time::Duration;

use sr_common::Result;
use sr_common::error::{Error, ErrorCode};
use tokio::sync::Mutex;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

#[derive(Debug)]
struct State {
    next_free: Instant,
    cool_until: Option<Instant>,
}

/// The longest pause somebody who is waiting for an answer sits out without being told.
pub const SOMEBODY_WAITS: Duration = Duration::from_secs(20);
/// Indexing in the background waits as long as the provider asks for.
pub const BACKGROUND: Duration = Duration::MAX;

#[derive(Debug)]
pub struct Limiter {
    interval: Option<Duration>,
    state: Mutex<State>,
}

impl Limiter {
    /// `rpm = None` → no steady limit (cool-downs still apply).
    pub fn new(rpm: Option<u32>) -> Self {
        Self {
            interval: rpm
                .filter(|r| *r > 0)
                .map(|r| Duration::from_secs_f64(60.0 / f64::from(r))),
            state: Mutex::new(State {
                next_free: Instant::now(),
                cool_until: None,
            }),
        }
    }

    /// Waits for this call's slot. `Cancelled` if `cancel` fires while waiting. A cool-down longer
    /// than `patience` is `RateLimited` at once, with the time left: nobody should look at a
    /// spinner for minutes when the answer is "your limit is used up until then".
    pub async fn acquire(&self, patience: Duration, cancel: &CancellationToken) -> Result<()> {
        let wait_until = {
            let mut s = self.state.lock().await;
            let now = Instant::now();
            let mut at = now;
            if let Some(c) = s.cool_until {
                if c > now {
                    let left = c - now;
                    if left > patience {
                        let secs = u32::try_from(left.as_secs()).unwrap_or(u32::MAX);
                        return Err(Error::new(ErrorCode::RateLimited).with_retry_after(secs));
                    }
                    at = c;
                } else {
                    s.cool_until = None;
                }
            }
            if let Some(iv) = self.interval {
                at = at.max(s.next_free);
                s.next_free = at + iv;
            }
            at
        };
        if wait_until <= Instant::now() {
            return Ok(());
        }
        tokio::select! {
            () = cancel.cancelled() => Err(Error::new(ErrorCode::Cancelled)),
            () = tokio::time::sleep_until(wait_until) => Ok(()),
        }
    }

    /// Pause every caller for `d` (a provider's `Retry-After`).
    pub async fn cool_down(&self, d: Duration) {
        let mut s = self.state.lock().await;
        let until = Instant::now() + d;
        s.cool_until = Some(s.cool_until.map_or(until, |c| c.max(until)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn spacing_and_cool_down() {
        let l = Limiter::new(Some(60)); // one per second
        let c = CancellationToken::new();
        let t0 = Instant::now();
        assert!(l.acquire(SOMEBODY_WAITS, &c).await.is_ok());
        assert!(l.acquire(SOMEBODY_WAITS, &c).await.is_ok());
        assert!(Instant::now() - t0 >= Duration::from_secs(1));

        let free = Limiter::new(None);
        free.cool_down(Duration::from_secs(5)).await;
        let t1 = Instant::now();
        assert!(free.acquire(SOMEBODY_WAITS, &c).await.is_ok());
        assert!(Instant::now() - t1 >= Duration::from_secs(5));
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_is_cancellable() {
        let l = Limiter::new(None);
        l.cool_down(Duration::from_secs(10)).await;
        let c = CancellationToken::new();
        c.cancel();
        let e = l.acquire(SOMEBODY_WAITS, &c).await.err().map(|e| e.code);
        assert_eq!(e, Some(ErrorCode::Cancelled));
    }

    /// A used-up plan is said at once, with the time left; it isn't waited out in silence.
    #[tokio::test(start_paused = true)]
    async fn a_long_cool_down_is_reported_not_waited_out() {
        let l = Limiter::new(None);
        l.cool_down(Duration::from_secs(600)).await;
        let c = CancellationToken::new();
        let t0 = Instant::now();
        let e = l.acquire(SOMEBODY_WAITS, &c).await.err();
        assert_eq!(Instant::now(), t0);
        let e = e.map(|e| (e.code, e.retry_after));
        assert_eq!(
            e,
            Some((ErrorCode::RateLimited, Some(Duration::from_secs(600))))
        );
        tokio::time::sleep(Duration::from_secs(590)).await;
        let last = l.acquire(SOMEBODY_WAITS, &c).await;
        assert!(last.is_ok(), "the last seconds are waited");
        assert!(Instant::now() - t0 >= Duration::from_secs(600));
    }

    /// A big folder at a provider with an hourly limit: refusing each file would use up its tries.
    #[tokio::test(start_paused = true)]
    async fn indexing_waits_as_long_as_it_takes() {
        let l = Limiter::new(None);
        l.cool_down(Duration::from_secs(3600)).await;
        let t0 = Instant::now();
        let r = l.acquire(BACKGROUND, &CancellationToken::new()).await;
        assert!(r.is_ok() && Instant::now() - t0 >= Duration::from_secs(3600));
    }
}
