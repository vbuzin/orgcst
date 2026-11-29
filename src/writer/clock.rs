//! A clock line: `CLOCK: [ts]` while it runs, `CLOCK: [ts]--[ts] =>  H:MM`
//! once it is closed.

use crate::{ClockInput, OperationError, TimestampShape};

/// A clock line as Org writes one, without its line break: `CLOCK: ` and
/// the stamps as [`crate::timestamp`] writes them, then for a closed clock
/// ` => ` and its duration as `org-clock-out` writes it, the hours in two
/// columns (`=>  1:35`, `=> 12:05`).
///
/// # Errors
///
/// [`OperationError::InvalidClock`] for a running clock given a duration,
/// a closed one without one, or stamps that are not inactive;
/// [`OperationError::InvalidTimestamp`] for stamps the timestamp writer
/// refuses.
pub fn clock(input: &ClockInput) -> Result<String, OperationError> {
    match (input.timestamp.shape, input.minutes) {
        (TimestampShape::Inactive, None) | (TimestampShape::InactiveRange, Some(_)) => {}
        _ => return Err(OperationError::InvalidClock),
    }
    let stamps = crate::timestamp(&input.timestamp)?;
    Ok(match input.minutes {
        Some(minutes) => format!("CLOCK: {stamps} => {:>2}:{:02}", minutes / 60, minutes % 60),
        None => format!("CLOCK: {stamps}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TimestampInput, TimestampPoint};

    fn at(day: u8, hour: u8, minute: u8) -> TimestampPoint {
        TimestampPoint {
            year: 2026,
            month: 11,
            day,
            hour: Some(hour),
            minute: Some(minute),
        }
    }

    fn input(end: Option<TimestampPoint>, minutes: Option<u32>) -> ClockInput {
        ClockInput {
            timestamp: TimestampInput {
                shape: if end.is_some() {
                    TimestampShape::InactiveRange
                } else {
                    TimestampShape::Inactive
                },
                start: Some(at(30, 9, 10)),
                end,
                repeater: None,
                delay: None,
                diary_sexp: None,
                day_name: None,
                end_day_name: None,
            },
            minutes,
        }
    }

    #[test]
    fn a_closed_clock_is_written_as_org_clock_out_writes_it() {
        assert_eq!(
            clock(&input(Some(at(30, 10, 45)), Some(95))).unwrap(),
            "CLOCK: [2026-11-30 09:10]--[2026-11-30 10:45] =>  1:35"
        );
        assert_eq!(
            clock(&input(Some(at(30, 21, 15)), Some(725))).unwrap(),
            "CLOCK: [2026-11-30 09:10]--[2026-11-30 21:15] => 12:05"
        );
    }

    #[test]
    fn a_running_clock_has_its_start_alone() {
        assert_eq!(
            clock(&input(None, None)).unwrap(),
            "CLOCK: [2026-11-30 09:10]"
        );
    }

    #[test]
    fn shape_and_duration_agree() {
        assert_eq!(
            clock(&input(None, Some(5))),
            Err(OperationError::InvalidClock)
        );
        assert_eq!(
            clock(&input(Some(at(30, 10, 0)), None)),
            Err(OperationError::InvalidClock)
        );
        let mut active = input(None, None);
        active.timestamp.shape = TimestampShape::Active;
        assert_eq!(clock(&active), Err(OperationError::InvalidClock));
    }

    #[test]
    fn a_written_clock_reads_back_as_the_clock_it_writes() {
        let line = clock(&input(Some(at(30, 10, 45)), Some(95))).unwrap();
        let doc = crate::parse(&format!("* T\n:LOGBOOK:\n{line}\n:END:\n"));
        let c = doc.clocks().next().expect("a clock");
        assert_eq!(c.minutes(), Some(95));
        assert!(c.timestamp().is_some());
    }
}
