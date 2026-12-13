use crate::diagnostics::{Report, State};
use std::num::NonZeroU32;

pub type Sample<'a> = Result<Vec<Report<'a>>, String>;

pub fn exit_code(reports: &[Report<'_>]) -> u8 {
    u8::from(reports.iter().any(|r| r.state != State::Matched))
}

// Keep errors in the stream so a new valid snapshot is always reported
// after an observation gap, even when the mount state did not change.
pub fn poll<'a>(
    count: Option<NonZeroU32>,
    mut inspect: impl FnMut() -> Sample<'a>,
    mut wait: impl FnMut(),
    mut emit: impl FnMut(&Sample<'a>) -> Result<(), String>,
) -> Result<u8, String> {
    let mut remaining = count.map(NonZeroU32::get);
    let mut previous = None;
    loop {
        let current = inspect();
        if previous.as_ref() != Some(&current) {
            emit(&current)?;
        }
        if let Some(n) = &mut remaining {
            *n -= 1;
            if *n == 0 {
                return Ok(current.as_deref().map_or(2, exit_code));
            }
        }
        previous = Some(current);
        wait();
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
            read_only: Some(false),
            state,
            detail: String::new(),
            services: Vec::new(),
        }])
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
            || waits += 1,
            |event| {
                events.push(event.as_deref().map_or(2, exit_code));
                Ok(())
            },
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
                || {},
                |_| {
                    events += 1;
                    Ok(())
                },
            );
            assert_eq!(result, Ok(expected));
            assert_eq!(events, 1);
        }
    }
}
