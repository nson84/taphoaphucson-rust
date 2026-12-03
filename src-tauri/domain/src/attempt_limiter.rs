use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

const MAX_FAILURES: u8 = 5;
const LOCK_DURATION: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct AttemptLimiter {
    states: HashMap<String, AttemptState>,
}

#[derive(Default)]
struct AttemptState {
    failures: u8,
    locked_until: Option<Instant>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AttemptError {
    Rejected,
    Locked { retry_seconds: u64 },
}

impl AttemptLimiter {
    /// Checks and records one attempt under the same mutable borrow.
    pub fn verify(
        &mut self,
        key: &str,
        now: Instant,
        matches: impl FnOnce() -> bool,
    ) -> Result<(), AttemptError> {
        self.try_verify(key, now, || Ok::<_, std::convert::Infallible>(matches()))
            .unwrap()
    }

    /// A verification infrastructure error does not count as a rejected credential.
    pub fn try_verify<E>(
        &mut self,
        key: &str,
        now: Instant,
        matches: impl FnOnce() -> Result<bool, E>,
    ) -> Result<Result<(), AttemptError>, E> {
        if let Some(until) = self.states.get(key).and_then(|state| state.locked_until) {
            if now < until {
                return Ok(Err(AttemptError::Locked {
                    retry_seconds: (until - now).as_secs() + 1,
                }));
            }
            self.states.remove(key);
        }
        if matches()? {
            self.states.remove(key);
            return Ok(Ok(()));
        }
        let state = self.states.entry(key.to_owned()).or_default();
        state.failures += 1;
        if state.failures == MAX_FAILURES {
            state.locked_until = Some(now + LOCK_DURATION);
        }
        Ok(Err(AttemptError::Rejected))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locks_only_the_failed_key_and_reopens_at_the_deadline() {
        let now = Instant::now();
        let mut limiter = AttemptLimiter::default();
        for _ in 0..5 {
            assert_eq!(
                limiter.verify("pin:admin", now, || false),
                Err(AttemptError::Rejected)
            );
        }
        assert_eq!(
            limiter.verify("pin:admin", now + Duration::from_secs(59), || panic!(
                "must not verify"
            )),
            Err(AttemptError::Locked { retry_seconds: 2 }),
        );
        assert!(limiter.verify("backup", now, || true).is_ok());
        assert!(limiter
            .verify("pin:admin", now + LOCK_DURATION, || true)
            .is_ok());
    }

    #[test]
    fn success_clears_failure_history() {
        let now = Instant::now();
        let mut limiter = AttemptLimiter::default();
        for _ in 0..2 {
            for _ in 0..4 {
                assert_eq!(
                    limiter.verify("pin:admin", now, || false),
                    Err(AttemptError::Rejected)
                );
            }
            assert!(limiter.verify("pin:admin", now, || true).is_ok());
        }
    }
}
