//! One persisted loss edge per verified attachment. Successful short
//! remounts clear the normal retry budget, never the disconnect history.
use crate::{diagnostics::State, state::Store};
use serde::{Deserialize, Serialize};

const WINDOW: u64 = 600;
const LIMIT: usize = 3;

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Breaker {
    attached: bool,
    losses: Vec<u64>,
}

impl Breaker {
    pub fn load(store: &Store) -> Result<Self, String> {
        let saved: Self = store.load("disconnects.json")?;
        if saved.losses.len() > LIMIT || saved.losses.contains(&0) {
            return Err("invalid disconnect history".into());
        }
        Ok(saved)
    }

    pub fn open(&self) -> bool {
        self.losses.len() >= LIMIT
    }

    fn transition(&mut self, state: State, now: u64) -> bool {
        if self.open() {
            return false;
        }
        match state {
            State::Matched if !self.attached => self.attached = true,
            State::Missing | State::DeviceMissing if self.attached => {
                self.attached = false;
                self.losses.retain(|&t| now.saturating_sub(t) < WINDOW);
                self.losses.push(now);
            }
            _ => return false,
        }
        true
    }

    pub fn observe(&mut self, store: &Store, state: State) -> Result<(), String> {
        if self.transition(state, crate::recovery::now_secs()) {
            store.save("disconnects.json", self)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn counts_distinct_losses_across_restarts_and_latches() {
        let mut breaker = Breaker::default();
        assert!(!breaker.transition(State::Missing, 1));
        for t in [2, 100, 300] {
            assert!(breaker.transition(State::Matched, t));
            for state in [
                State::IoTimeout,
                State::IoError,
                State::ReadOnly,
                State::Unknown,
            ] {
                assert!(!breaker.transition(state, t));
            }
            assert!(breaker.transition(State::DeviceMissing, t + 1));
            assert!(!breaker.transition(State::Missing, t + 2));
            breaker = serde_json::from_str(&serde_json::to_string(&breaker).unwrap()).unwrap();
        }
        assert!(breaker.open());
        assert!(!breaker.transition(State::Matched, 10000));
        assert!(breaker.open());
    }

    #[test]
    fn expired_incidents_drop_out_but_clock_rollback_cannot_erase_them() {
        let mut breaker = Breaker::default();
        for t in [1, 601, 580] {
            breaker.transition(State::Matched, t);
            breaker.transition(State::Missing, t);
        }
        assert_eq!(breaker.losses, [601, 580]);
        assert!(!breaker.open());
    }
}
