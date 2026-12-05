//! Wall-clock text for agents, who cannot see the date or how long anything
//! took unless they are told. Everything here is local time on the machine
//! running Herdr, written the way a person reads it.
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// `YYYY-MM-DD HH:MM TZ` for a Unix time, in the host's time zone. The zone is
/// its abbreviation where the system has one, such as `EST`, and the numeric
/// offset, such as `+0100`, where it does not.
pub(crate) fn stamp(epoch_secs: u64) -> String {
    let zone = crate::platform::usage::local_time(epoch_secs, c"%Z");
    let zone = if zone.trim().is_empty() || zone == "?" {
        crate::platform::usage::local_time(epoch_secs, c"%z")
    } else {
        zone
    };
    let date = crate::platform::usage::local_time(epoch_secs, c"%Y-%m-%d %H:%M");
    format!("{date} {}", zone.trim())
}

pub(crate) fn now_stamp() -> String {
    stamp(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs()),
    )
}

/// How long something took, to the second and no finer than it needs:
/// `45s`, `9m11s`, `1h02m`, `2d03h`.
pub(crate) fn elapsed(duration: Duration) -> String {
    let total = duration.as_secs();
    let (days, hours, minutes, seconds) = (
        total / 86_400,
        total / 3_600 % 24,
        total / 60 % 60,
        total % 60,
    );
    match (days, hours, minutes) {
        (0, 0, 0) => format!("{seconds}s"),
        (0, 0, _) => format!("{minutes}m{seconds:02}s"),
        (0, _, _) => format!("{hours}h{minutes:02}m"),
        _ => format!("{days}d{hours:02}h"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_reads_the_way_a_person_says_it() {
        for (secs, text) in [
            (0, "0s"),
            (45, "45s"),
            (60, "1m00s"),
            (551, "9m11s"),
            (3_599, "59m59s"),
            (3_600, "1h00m"),
            (3_725, "1h02m"),
            (86_399, "23h59m"),
            (86_400, "1d00h"),
            (183_600, "2d03h"),
        ] {
            assert_eq!(elapsed(Duration::from_secs(secs)), text, "{secs}s");
        }
        assert_eq!(
            elapsed(Duration::from_millis(9_999)),
            "9s",
            "never rounds up"
        );
    }

    #[test]
    fn stamp_is_a_date_a_clock_and_a_zone() {
        // 2026-11-30 05:20:00 UTC. Whatever zone the machine is in, the shape holds.
        let text = stamp(1_796_016_000);
        let parts: Vec<&str> = text.split(' ').collect();
        assert_eq!(parts.len(), 3, "{text}");
        let date: Vec<&str> = parts[0].split('-').collect();
        assert_eq!(
            date.iter().map(|p| p.len()).collect::<Vec<_>>(),
            [4, 2, 2],
            "{text}"
        );
        let clock: Vec<&str> = parts[1].split(':').collect();
        assert_eq!(
            clock.iter().map(|p| p.len()).collect::<Vec<_>>(),
            [2, 2],
            "{text}"
        );
        assert!(
            parts[0]
                .chars()
                .chain(parts[1].chars())
                .all(|c| c.is_ascii_digit() || "-:".contains(c)),
            "{text}"
        );
        assert!(!parts[2].is_empty() && parts[2].is_ascii(), "{text}");
        // The date and clock are the host's own, from the same call the usage
        // readers use, so the two agree.
        assert_eq!(
            format!("{} {}", parts[0], parts[1]),
            crate::platform::usage::local_time(1_796_016_000, c"%Y-%m-%d %H:%M")
        );
        // One minute later reads one minute later, and an unrepresentable
        // time does not panic.
        assert_ne!(stamp(1_796_016_060), text);
        let _ = stamp(u64::MAX);
        assert!(now_stamp().len() >= "2026-11-30 00:20 UTC".len());
    }
}
