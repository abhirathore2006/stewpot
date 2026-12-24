//! Token-bucket rate limiting per client (CSEC-10).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A single token bucket: holds up to `capacity` tokens, refilled continuously at
/// `refill_per_sec`. Each request takes one token.
#[derive(Clone, Debug)]
pub struct TokenBucket {
    capacity: f64,
    refill_per_sec: f64,
    tokens: f64,
    last: Instant,
}

impl TokenBucket {
    /// A full bucket. A zero capacity is treated as 1; a non-positive refill rate
    /// means the bucket never refills.
    pub fn new(capacity: u32, refill_per_sec: f64) -> Self {
        let capacity = f64::from(capacity.max(1));
        let refill_per_sec = if refill_per_sec.is_finite() && refill_per_sec > 0.0 {
            refill_per_sec
        } else {
            0.0
        };
        TokenBucket {
            capacity,
            refill_per_sec,
            tokens: capacity,
            last: Instant::now(),
        }
    }

    /// Take a token now. On refusal returns how long until one is available.
    pub fn try_take(&mut self) -> Result<(), Duration> {
        self.try_take_at(Instant::now())
    }

    /// Take a token at `now`. On refusal returns how long until one is available.
    pub fn try_take_at(&mut self, now: Instant) -> Result<(), Duration> {
        self.refill(now);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            return Ok(());
        }
        if self.refill_per_sec == 0.0 {
            return Err(Duration::MAX);
        }
        Err(Duration::from_secs_f64(
            (1.0 - self.tokens) / self.refill_per_sec,
        ))
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.capacity);
        self.last = now;
    }

    fn is_full_at(&mut self, now: Instant) -> bool {
        self.refill(now);
        self.tokens >= self.capacity
    }
}

/// Token buckets keyed by client (connection ID, token ID or peer address).
#[derive(Debug)]
pub struct RateLimiter {
    capacity: u32,
    refill_per_sec: f64,
    max_keys: usize,
    buckets: Mutex<HashMap<String, TokenBucket>>,
}

impl RateLimiter {
    /// A limiter giving each key a bucket of `capacity` refilled at `refill_per_sec`.
    pub fn new(capacity: u32, refill_per_sec: f64) -> Self {
        RateLimiter {
            capacity,
            refill_per_sec,
            max_keys: 100_000,
            buckets: Mutex::new(HashMap::new()),
        }
    }

    /// Take a token for `key`. On refusal returns how long until one is available.
    pub fn check(&self, key: &str) -> Result<(), Duration> {
        self.check_at(key, Instant::now())
    }

    /// [`check`](Self::check) at a given instant.
    pub fn check_at(&self, key: &str, now: Instant) -> Result<(), Duration> {
        let Ok(mut map) = self.buckets.lock() else {
            return Err(Duration::from_secs(1));
        };
        if !map.contains_key(key) && map.len() >= self.max_keys {
            // Full buckets carry no state worth keeping.
            map.retain(|_, b| !b.is_full_at(now));
            if map.len() >= self.max_keys {
                return Err(Duration::from_secs(1));
            }
        }
        map.entry(key.to_string())
            .or_insert_with(|| {
                let mut b = TokenBucket::new(self.capacity, self.refill_per_sec);
                b.last = now;
                b
            })
            .try_take_at(now)
    }

    /// Drop the bucket for `key` (on disconnect).
    pub fn forget(&self, key: &str) {
        if let Ok(mut map) = self.buckets.lock() {
            map.remove(key);
        }
    }

    /// Number of keys tracked.
    pub fn len(&self) -> usize {
        self.buckets.lock().map(|m| m.len()).unwrap_or(0)
    }

    /// True when no key is tracked.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_bursts_then_refills() {
        let t0 = Instant::now();
        let mut b = TokenBucket::new(3, 2.0);
        b.last = t0;
        assert!(b.try_take_at(t0).is_ok());
        assert!(b.try_take_at(t0).is_ok());
        assert!(b.try_take_at(t0).is_ok());
        let wait = b.try_take_at(t0).unwrap_err();
        assert!(wait <= Duration::from_millis(500) && wait > Duration::ZERO);
        assert!(b.try_take_at(t0 + Duration::from_millis(500)).is_ok());
        assert!(b.try_take_at(t0 + Duration::from_millis(500)).is_err());
        // Never exceeds capacity after a long idle period.
        let later = t0 + Duration::from_secs(3600);
        for _ in 0..3 {
            assert!(b.try_take_at(later).is_ok());
        }
        assert!(b.try_take_at(later).is_err());
    }

    #[test]
    fn non_refilling_bucket() {
        let mut b = TokenBucket::new(1, 0.0);
        assert!(b.try_take().is_ok());
        assert_eq!(b.try_take().unwrap_err(), Duration::MAX);
        let mut nan = TokenBucket::new(0, f64::NAN);
        assert!(nan.try_take().is_ok());
        assert!(nan.try_take().is_err());
    }

    #[test]
    fn limiter_is_per_key() {
        let t0 = Instant::now();
        let l = RateLimiter::new(2, 1.0);
        assert!(l.check_at("a", t0).is_ok());
        assert!(l.check_at("a", t0).is_ok());
        assert!(l.check_at("a", t0).is_err());
        assert!(l.check_at("b", t0).is_ok());
        assert_eq!(l.len(), 2);
        l.forget("a");
        assert!(l.check_at("a", t0).is_ok());
    }

    #[test]
    fn limiter_bounds_its_memory() {
        let t0 = Instant::now();
        let mut l = RateLimiter::new(1, 1.0);
        l.max_keys = 3;
        for k in ["a", "b", "c"] {
            assert!(l.check_at(k, t0).is_ok());
        }
        // All buckets are empty, so a fourth key is refused rather than growing the map.
        assert!(l.check_at("d", t0).is_err());
        // Once they refill, idle buckets are evicted to make room.
        assert!(l.check_at("d", t0 + Duration::from_secs(5)).is_ok());
        assert!(l.len() <= 3);
    }
}
