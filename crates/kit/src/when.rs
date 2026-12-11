//! Times as a list of conversations and a conversation show them, in
//! the person's time zone and the Deskbar clock's 12- or 24-hour style
//! (`settings::watch`: `clock.twenty_four_hour`). (Telegram's, moved
//! here when Phone wanted the same.)

use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{DateTime, Datelike, Local, TimeZone};

/// The Deskbar clock's style, as app_server last said it (the kit's watch
/// of the look keeps it: `theme`).
static TWENTY_FOUR_HOUR: AtomicBool = AtomicBool::new(false);

/// Whether times are said in 24 hours, as the Deskbar clock says them
/// (false outside Olo): kept as the settings change, and the windows
/// draw again when it does. For a body, where `settings::current()`
/// would be a round trip to app_server each time it is made.
pub fn twenty_four_hour() -> bool {
    TWENTY_FOUR_HOUR.load(Ordering::Relaxed)
}

/// The clock's style as app_server says it now: whether it changed.
pub(crate) fn set_twenty_four_hour(on: bool) -> bool {
    TWENTY_FOUR_HOUR.swap(on, Ordering::Relaxed) != on
}

fn local(unix: i64) -> DateTime<Local> {
    Local.timestamp_opt(unix, 0).single().unwrap_or_else(Local::now)
}

/// "1:05 PM" or "13:05".
pub fn time(unix: i64, h24: bool) -> String {
    clock_time(&local(unix), h24)
}

fn clock_time(t: &DateTime<Local>, h24: bool) -> String {
    if h24 { t.format("%H:%M").to_string() } else { t.format("%-I:%M %p").to_string() }
}

/// A compact timestamp. Today is shown as a clock time. Other days
/// include the localized month and day.
pub fn date_and_time(unix: i64, now: i64, h24: bool) -> String {
    let t = local(unix);
    let at = clock_time(&t, h24);
    if t.date_naive() == local(now).date_naive() {
        return at;
    }
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let month = crate::words::tr(MONTHS[t.month0() as usize]);
    crate::tr!("{} {}, {}", month, t.day(), at)
}

/// A chat row's time: today's as a time, this week's as a day, this
/// year's as a date, else with the year.
pub fn short(unix: i64, now: i64, h24: bool) -> String {
    let (t, n) = (local(unix), local(now));
    let days = n.date_naive().signed_duration_since(t.date_naive()).num_days();
    match days {
        ..=0 => time(unix, h24),
        1..=6 => t.format("%a").to_string(),
        _ if t.year() == n.year() => t.format("%b %-d").to_string(),
        _ => t.format("%-m/%-d/%y").to_string(),
    }
}

/// A conversation's day heading, in the person's words: "Today",
/// "Yesterday", "Monday", "October 12", "October 12, 2025". (The names
/// of days and months are English still: docs/TODO.md, formats.)
pub fn day(unix: i64, now: i64) -> String {
    match days_ago(unix, now) {
        ..=0 => crate::words::tr("Today").into(),
        1 => crate::words::tr("Yesterday").into(),
        _ => day_en(unix, now),
    }
}

/// [`day`] in English, for programs and agents (a conversation copied
/// as text).
pub fn day_en(unix: i64, now: i64) -> String {
    let (t, n) = (local(unix), local(now));
    match days_ago(unix, now) {
        ..=0 => "Today".into(),
        1 => "Yesterday".into(),
        2..=6 => t.format("%A").to_string(),
        _ if t.year() == n.year() => t.format("%B %-d").to_string(),
        _ => t.format("%B %-d, %Y").to_string(),
    }
}

/// When `unix` was, set in a sentence, in the person's words: "today
/// at 1:05 PM", "yesterday at 1:05 PM", "Monday at 1:05 PM". Each said
/// whole: a language puts its words for "today" and "at" where it
/// does.
pub fn day_at(unix: i64, now: i64, h24: bool) -> String {
    let at = time(unix, h24);
    match days_ago(unix, now) {
        ..=0 => crate::tr!("today at {}", at),
        1 => crate::tr!("yesterday at {}", at),
        _ => crate::tr!("{} at {}", day_en(unix, now), at),
    }
}

/// A moment to come, briefly: "3:05 PM" today, else "Dec 15, 12:50 AM",
/// and with its year where it falls in another ("Jan 2, 2027, 9:00
/// AM"). ([`day_at`] says what has been; this, what will be. Month
/// names are English still.)
pub fn ahead(unix: i64, now: i64, h24: bool) -> String {
    let (t, n) = (local(unix), local(now));
    let at = time(unix, h24);
    match days_ago(unix, now) {
        0 => at,
        _ if t.year() == n.year() => format!("{}, {at}", t.format("%b %-d")),
        _ => format!("{}, {at}", t.format("%b %-d, %Y")),
    }
}

/// How many days before `now`'s `unix` was (0: the same day, less if
/// it's to come).
fn days_ago(unix: i64, now: i64) -> i64 {
    local(now).date_naive().signed_duration_since(local(unix).date_naive()).num_days()
}

/// The day `unix` falls on (to tell days apart).
pub fn day_number(unix: i64) -> i32 {
    local(unix).date_naive().num_days_from_ce()
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days() {
        let now = now();
        assert_eq!(day(now, now), "Today");
        assert_eq!(day(now - 86_400, now), "Yesterday");
        assert_eq!(day_en(now - 86_400, now), "Yesterday");
        assert!(day_at(now, now, true).starts_with("today at "));
        assert!(short(now, now, true).contains(':'));
        assert_eq!(short(now - 3 * 86_400, now, true).len(), 3);
    }

    #[test]
    fn timestamp_includes_the_day_only_when_it_differs() {
        let moment = Local.with_ymd_and_hms(2026, 12, 9, 14, 2, 0).single().unwrap().timestamp();
        let tomorrow = Local.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).single().unwrap().timestamp();
        assert_eq!(date_and_time(moment, moment, true), "14:02");
        assert_eq!(date_and_time(moment, tomorrow, true), "Dec 9, 14:02");
        assert_eq!(date_and_time(moment, tomorrow, false), "Dec 9, 2:02 PM");
    }
}
