//! "Edited 2 minutes ago" over a runbook's title, from its file's modification time.

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sept", "Oct", "Nov", "Dec",
];

/// Both times are epoch milliseconds.
pub fn edited_label(mtime: i64, now: i64) -> String {
    let ago = (now - mtime).max(0);
    if ago < MINUTE {
        return "Edited just now".into();
    }
    if ago < HOUR {
        return format!("Edited {} ago", plural(ago / MINUTE, "minute"));
    }
    // By the calendar, so "yesterday" isn't 24 hours.
    let (then, today) = (local(mtime), local(now));
    match day_number(&today) - day_number(&then) {
        0 => format!("Edited {} ago", plural(ago / HOUR, "hour")),
        1 => "Edited yesterday".into(),
        days if days < 7 => format!("Edited {days} days ago"),
        _ => {
            let month = MONTHS[then.tm_mon as usize];
            if then.tm_year == today.tm_year {
                format!("Edited {} {month}", then.tm_mday)
            } else {
                format!("Edited {} {month} {}", then.tm_mday, then.tm_year + 1900)
            }
        }
    }
}

fn plural(count: i64, unit: &str) -> String {
    format!("{count} {unit}{}", if count == 1 { "" } else { "s" })
}

fn local(ms: i64) -> libc::tm {
    let seconds = ms.div_euclid(1000) as libc::time_t;
    // SAFETY: localtime_r fills in the struct it is given, for which all zeros is valid.
    unsafe {
        let mut time: libc::tm = std::mem::zeroed();
        libc::localtime_r(&seconds, &mut time);
        time
    }
}

/// Days since a fixed date (days from civil, for the proleptic Gregorian calendar).
fn day_number(time: &libc::tm) -> i64 {
    let month = i64::from(time.tm_mon) + 1;
    let year = i64::from(time.tm_year) + 1900 - i64::from(month <= 2);
    let shifted = (month + 9) % 12;
    365 * year + year.div_euclid(4) - year.div_euclid(100)
        + year.div_euclid(400)
        + (153 * shifted + 2) / 5
        + i64::from(time.tm_mday)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A local time, so "yesterday" follows the calendar wherever the tests run.
    fn date(year: i32, month: i32, day: i32, hour: i32, minute: i32) -> i64 {
        // SAFETY: mktime only reads and normalizes the struct.
        unsafe {
            let mut time: libc::tm = std::mem::zeroed();
            time.tm_year = year - 1900;
            time.tm_mon = month - 1;
            time.tm_mday = day;
            time.tm_hour = hour;
            time.tm_min = minute;
            time.tm_isdst = -1;
            libc::mktime(&mut time) * 1000
        }
    }

    #[test]
    fn labels() {
        let at = |day, hour, minute| date(2026, 10, day, hour, minute);
        let now = at(28, 15, 30);
        for (then, now, label) in [
            (now - 20_000, now, "Edited just now"),
            (now + 5_000, now, "Edited just now"),
            (at(28, 15, 29), now, "Edited 1 minute ago"),
            (at(28, 15, 28), now, "Edited 2 minutes ago"),
            (at(28, 14, 0), now, "Edited 1 hour ago"),
            (at(28, 1, 0), now, "Edited 14 hours ago"),
            // Under an hour stays in minutes, even across midnight.
            (at(27, 23, 50), at(28, 0, 30), "Edited 40 minutes ago"),
            (at(27, 22, 0), at(28, 0, 30), "Edited yesterday"),
            (at(27, 9, 0), now, "Edited yesterday"),
            (at(24, 9, 0), now, "Edited 4 days ago"),
            (at(12, 9, 0), now, "Edited 12 Oct"),
            (date(2025, 12, 3, 0, 0), now, "Edited 3 Dec 2025"),
        ] {
            assert_eq!(edited_label(then, now), label);
        }
    }
}
