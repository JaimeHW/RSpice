//! Dates, sizes and licences in words.

use rspice_publication::format::Licence;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// Every licence of a page, in the order of the list.
pub(crate) const LICENCES: [Licence; 7] = [
    Licence::AllRightsReserved,
    Licence::CcBy4,
    Licence::CcBySa4,
    Licence::Cc0,
    Licence::CernOhlP2,
    Licence::CernOhlS2,
    Licence::Mit,
];

/// What a licence lets people do.
pub(crate) fn licence_words(licence: Licence) -> &'static str {
    match licence {
        Licence::AllRightsReserved => {
            "People may look at this page. They must ask you before they use the design."
        }
        Licence::CcBy4 => "People may use and change the design if they name you.",
        Licence::CcBySa4 => {
            "People may use and change the design if they name you and share their changes \
             under the same licence."
        }
        Licence::Cc0 => "People may do anything with the design, without naming you.",
        Licence::CernOhlP2 => {
            "People may build, change and sell the design if they keep your notices."
        }
        Licence::CernOhlS2 => {
            "People may build, change and sell the design if they share the full sources under \
             the same licence."
        }
        Licence::Mit => "People may do anything with the design if they keep your notice.",
    }
}

fn local(stamp: &str) -> Option<OffsetDateTime> {
    let instant = OffsetDateTime::parse(stamp, &Rfc3339).ok()?;
    let milliseconds = u64::try_from(instant.unix_timestamp_nanos() / 1_000_000).ok()?;
    crate::time_compat::local_date_time(milliseconds)
}

/// "29 Dec 2026", on the reader's own calendar.
pub(crate) fn short_date(stamp: &str) -> String {
    date(stamp, 3)
}

/// "20 November 2026", on the reader's own calendar.
pub(crate) fn long_date(stamp: &str) -> String {
    date(stamp, usize::MAX)
}

fn date(stamp: &str, letters: usize) -> String {
    let Some(day) = local(stamp) else {
        return stamp.to_owned();
    };
    let month = MONTHS[usize::from(u8::from(day.month())) - 1];
    let month = &month[..month.len().min(letters)];
    format!("{} {month} {}", day.day(), day.year())
}

/// "10 minutes ago", or the date once it is more than a day.
pub(crate) fn when(stamp: &str) -> String {
    let now = crate::time_compat::checked_unix_time_ms().unwrap_or(0) / 1000;
    let then = OffsetDateTime::parse(stamp, &Rfc3339).map_or(0, OffsetDateTime::unix_timestamp);
    let seconds = i64::try_from(now).unwrap_or(0) - then;
    let count = |number: i64, what: &str| match number {
        1 => format!("1 {what} ago"),
        number => format!("{number} {what}s ago"),
    };
    match seconds {
        ..60 => "just now".to_owned(),
        60..3_600 => count(seconds / 60, "minute"),
        3_600..86_400 => count(seconds / 3_600, "hour"),
        _ => format!("on {}", long_date(stamp)),
    }
}

/// The seconds of `stamp` since 1970, to put dates in order.
pub(crate) fn seconds(stamp: &str) -> f64 {
    OffsetDateTime::parse(stamp, &Rfc3339).map_or(0.0, |at| at.unix_timestamp() as f64)
}

/// How a day is said beside the time.
enum Day {
    Today,
    Yesterday,
    Other,
}

fn day_of(moment: OffsetDateTime) -> Day {
    let now = crate::time_compat::checked_unix_time_ms().ok();
    let today = now
        .and_then(crate::time_compat::local_date_time)
        .map(OffsetDateTime::date);
    match today {
        Some(today) if moment.date() == today => Day::Today,
        Some(today) if moment.date().next_day() == Some(today) => Day::Yesterday,
        _ => Day::Other,
    }
}

fn clock(moment: OffsetDateTime) -> String {
    format!("{:02}:{:02}", moment.hour(), moment.minute())
}

/// "Today, 14:02", "Yesterday, 18:20" or "27 Dec 2026, 10:14".
pub(crate) fn moment(stamp: &str) -> String {
    let Some(at) = local(stamp) else {
        return stamp.to_owned();
    };
    let day = match day_of(at) {
        Day::Today => "Today".to_owned(),
        Day::Yesterday => "Yesterday".to_owned(),
        Day::Other => short_date(stamp),
    };
    format!("{day}, {}", clock(at))
}

/// [`moment`], without the time once it is older than yesterday.
pub(crate) fn recent_moment(stamp: &str) -> String {
    match local(stamp).map(day_of) {
        Some(Day::Today | Day::Yesterday) => moment(stamp),
        _ => short_date(stamp),
    }
}

/// "As today, 14:02", "As yesterday, 18:20" or "As on 21 Dec 2026, 09:12", for
/// what is the same as it was then.
pub(crate) fn same_as(stamp: &str) -> String {
    let Some(at) = local(stamp) else {
        return stamp.to_owned();
    };
    let day = match day_of(at) {
        Day::Today => "today".to_owned(),
        Day::Yesterday => "yesterday".to_owned(),
        Day::Other => format!("on {}", short_date(stamp)),
    };
    format!("As {day}, {}", clock(at))
}

/// "21 December 2026, 09:12", also today.
pub(crate) fn long_moment(stamp: &str) -> String {
    match local(stamp) {
        Some(at) => format!("{}, {}", long_date(stamp), clock(at)),
        None => stamp.to_owned(),
    }
}

/// "14:02", "yesterday" or "27 Dec 2026", for a line with little room.
pub(crate) fn short_when(stamp: &str) -> String {
    let Some(at) = local(stamp) else {
        return stamp.to_owned();
    };
    match day_of(at) {
        Day::Today => clock(at),
        Day::Yesterday => "yesterday".to_owned(),
        Day::Other => short_date(stamp),
    }
}

/// "12 KB of 96 KB", "0.8 MB of 4.2 MB" or "1.2 GB of 1.9 GB", as the server
/// counts.
pub(crate) fn part_of(part: u64, whole: u64) -> String {
    format!("{} of {}", in_unit(part, whole), size(whole))
}

/// "96 KB", "214 MB" or "1.9 GB", as the server counts.
pub(crate) fn size(bytes: u64) -> String {
    in_unit(bytes, bytes)
}

/// `bytes` in the unit that `whole` is said in, or in its own when it is so
/// much less that nothing would be left of it.
pub(crate) fn in_unit(bytes: u64, whole: u64) -> String {
    const GIGABYTES: u64 = 999_500_000;
    let (kilobytes, megabytes) = (bytes as f64 / 1e3, bytes as f64 / 1e6);
    match whole {
        ..950_000 => format!("{:.0} KB", kilobytes.ceil()),
        950_000..10_000_000 => format!("{megabytes:.1} MB"),
        10_000_000..GIGABYTES => format!("{megabytes:.0} MB"),
        GIGABYTES.. if bytes < 50_000_000 => size(bytes),
        _ => {
            let gigabytes = (bytes as f64 / 1e8).round() / 10.0;
            match gigabytes >= 10.0 && gigabytes.fract() == 0.0 {
                true => format!("{gigabytes:.0} GB"),
                false => format!("{gigabytes:.1} GB"),
            }
        }
    }
}

/// What is needed and what is free, which is less, so that the two do not
/// read the same.
pub(crate) fn needs_and_free(needs: u64, free: u64, whole: u64) -> (String, String) {
    let (said, left) = (size(needs), in_unit(free, whole));
    if said != left {
        return (said, left);
    }
    let megabytes = |bytes: u64| format!("{} MB", bytes / 1_000_000);
    let kilobytes = |bytes: u64| format!("{} KB", bytes / 1_000);
    match needs / 1_000_000 == free / 1_000_000 {
        true => (kilobytes(needs), kilobytes(free)),
        false => (megabytes(needs), megabytes(free)),
    }
}

/// "a, b and c".
pub(crate) fn joined<T: AsRef<str>>(names: &[T]) -> String {
    match names {
        [] => String::new(),
        [only] => only.as_ref().to_owned(),
        [first @ .., last] => {
            let first: Vec<&str> = first.iter().map(AsRef::as_ref).collect();
            format!("{} and {}", first.join(", "), last.as_ref())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_said_in_the_unit_of_the_whole() {
        assert_eq!(size(96_000), "96 KB");
        assert_eq!(size(5_400_000), "5.4 MB");
        assert_eq!(size(214_000_000), "214 MB");
        // Rounded up to a thousand, it is the next unit.
        assert_eq!(size(999_600_000), "1.0 GB");
        assert_eq!(size(20_000_000_000), "20 GB");
        assert_eq!(part_of(1_200_000_000, 1_900_000_000), "1.2 GB of 1.9 GB");
        assert_eq!(part_of(700_000_000, 20_000_000_000), "0.7 GB of 20 GB");
        assert_eq!(part_of(0, 1_900_000_000), "0 KB of 1.9 GB");
        assert_eq!(part_of(12_000_000, 1_900_000_000), "12 MB of 1.9 GB");
        // What does not fit never reads as if it did.
        let limit = 20_000_000_000;
        let said = |needs, free| {
            let (needs, free) = needs_and_free(needs, free, limit);
            format!("{needs}, {free}")
        };
        assert_eq!(said(1_900_000_000, 700_000_000), "1.9 GB, 0.7 GB");
        assert_eq!(said(1_912_000_000, 1_908_000_000), "1912 MB, 1908 MB");
        assert_eq!(said(1_912_400_000, 1_912_100_000), "1912400 KB, 1912100 KB");
    }
}
