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

/// "12 KB of 96 KB" or "0.8 MB of 4.2 MB", as the server counts.
pub(crate) fn part_of(part: u64, whole: u64) -> String {
    format!("{} of {}", in_unit(part, whole), in_unit(whole, whole))
}

/// `bytes` in the unit that `whole` is said in.
fn in_unit(bytes: u64, whole: u64) -> String {
    let (kilobytes, megabytes) = (bytes as f64 / 1e3, bytes as f64 / 1e6);
    match whole {
        ..950_000 => format!("{:.0} KB", kilobytes.ceil()),
        950_000..10_000_000 => format!("{megabytes:.1} MB"),
        _ => format!("{megabytes:.0} MB"),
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
