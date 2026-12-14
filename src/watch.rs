use crate::diagnostics::{Report, State};
use std::{num::NonZeroU32, time::Duration};

pub type Sample<'a> = Result<Vec<Report<'a>>, String>;

#[derive(Default)]
pub struct Schedule {
    pub verify: bool,
    pub retry_after: Option<Duration>,
}

pub enum Phase {
    Inspect,
    Verify,
}

pub fn exit_code(reports: &[Report<'_>]) -> u8 {
    u8::from(reports.iter().any(|r| r.state != State::Matched))
}

// Keep errors in the stream so a new valid snapshot is always reported
// after an observation gap, even when the mount state did not change.
pub fn poll<'a>(
    count: Option<NonZeroU32>,
    mut inspect: impl FnMut() -> Sample<'a>,
    mut wait: impl FnMut(Option<Duration>),
    mut emit: impl FnMut(&Sample<'a>) -> Result<(), String>,
    mut maintain: impl FnMut(&Sample<'a>, Phase) -> Result<Schedule, String>,
) -> Result<u8, String> {
    let mut remaining = count.map(NonZeroU32::get);
    let mut previous = None;
    loop {
        let mut current = inspect();
        if previous.as_ref() != Some(&current) {
            emit(&current)?;
        }
        // Retry deadlines must also run on identical samples. A mount
        // command's exit status alone can never qualify as recovery.
        let mut next = maintain(&current, Phase::Inspect)?;
        if next.verify {
            let verified = inspect();
            if verified != current {
                emit(&verified)?;
            }
            if let Some(delay) = maintain(&verified, Phase::Verify)?.retry_after {
                next.retry_after = Some(next.retry_after.map_or(delay, |d| d.min(delay)));
            }
            current = verified;
        }
        if let Some(n) = &mut remaining {
            *n -= 1;
            if *n == 0 {
                return Ok(current.as_deref().map_or(2, exit_code));
            }
        }
        previous = Some(current);
        wait(next.retry_after);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(state: State) -> Sample<'static> {
        Ok(vec![Report {
            name: "data",
            path: "/srv",
            expected_uuid: "12345678-abcd-4321-9876-abcdef123456",
            expected_filesystem: "ext4",
            filesystem: Some("ext4".into()),
            device: Some("8:1".into()),
            mount_id: Some(12),
            read_only: Some(false),
            state,
            detail: String::new(),
            services: Vec::new(),
        }])
    }

    #[test]
    fn rearm_deadline_after_verification_shortens_the_wait() {
        let mut waits = Vec::new();
        let result = poll(
            NonZeroU32::new(2),
            || sample(State::Matched),
            |d| waits.push(d),
            |_| Ok(()),
            |_, phase| {
                Ok(match phase {
                    Phase::Inspect => Schedule {
                        verify: true,
                        retry_after: Some(Duration::from_secs(60)),
                    },
                    Phase::Verify => Schedule {
                        verify: false,
                        retry_after: Some(Duration::from_secs(2)),
                    },
                })
            },
        );
        assert_eq!(result, Ok(0));
        assert_eq!(waits, [Some(Duration::from_secs(2))]);
    }

    #[test]
    fn suppresses_duplicates_and_reports_recovery_after_an_error() {
        let samples = [
            sample(State::Matched),
            sample(State::Matched),
            sample(State::DeviceMissing),
            Err("unstable table".into()),
            Err("unstable table".into()),
            sample(State::DeviceMissing),
            sample(State::Matched),
        ];
        let count = NonZeroU32::new(samples.len() as u32);
        let mut iter = samples.into_iter();
        let mut events = Vec::new();
        let mut waits = 0;
        let result = poll(
            count,
            || iter.next().unwrap(),
            |_| waits += 1,
            |event| {
                events.push(event.as_deref().map_or(2, exit_code));
                Ok(())
            },
            |_, _| Ok(Schedule::default()),
        );
        assert_eq!(result, Ok(0));
        assert_eq!(events, [0, 1, 2, 1, 0]);
        assert_eq!(waits, 6);
    }

    #[test]
    fn counts_unchanged_samples_and_returns_the_final_status() {
        for expected in [1, 2] {
            let mut events = 0;
            let result = poll(
                NonZeroU32::new(2),
                || {
                    if expected == 1 {
                        sample(State::Missing)
                    } else {
                        Err("read failed".into())
                    }
                },
                |_| {},
                |_| {
                    events += 1;
                    Ok(())
                },
                |_, _| Ok(Schedule::default()),
            );
            assert_eq!(result, Ok(expected));
            assert_eq!(events, 1);
        }
    }

    #[test]
    fn maintenance_runs_on_unchanged_samples_and_verifies_the_last_attempt() {
        let mut states = [State::Missing, State::Missing, State::Matched].into_iter();
        let mut ticks = 0;
        let mut events = Vec::new();
        let code = poll(
            NonZeroU32::new(2),
            || sample(states.next().unwrap()),
            |delay| assert_eq!(delay, Some(Duration::from_secs(3))),
            |s| {
                events.push(exit_code(s.as_ref().unwrap()));
                Ok(())
            },
            |_, phase| {
                if matches!(phase, Phase::Inspect) {
                    ticks += 1;
                }
                Ok(Schedule {
                    verify: ticks == 2,
                    retry_after: Some(Duration::from_secs(3)),
                })
            },
        );
        assert_eq!(code, Ok(0));
        assert_eq!(ticks, 2);
        assert_eq!(events, [1, 0]);
    }
}
