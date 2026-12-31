//! Time labels for chart axes, in US Eastern time (the market's clock), without a time-zone crate.

/// Days since 1970-01-01 -> (year, month, day).
pub fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Days since 1970-01-01 of a civil date.
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Day of week of a day number: 0 = Sunday.
pub fn weekday(days: i64) -> i64 {
    (days + 4).rem_euclid(7)
}

/// Day number of the n-th (1-based) Sunday of a month.
fn nth_sunday(year: i64, month: u32, n: i64) -> i64 {
    // days from civil
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 } as i64;
    let doy = (153 * mp + 2) / 5;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let first = era * 146_097 + doe - 719_468;
    let to_sunday = (7 - weekday(first)) % 7;
    first + to_sunday + (n - 1) * 7
}

/// Offset of US Eastern time from UTC at unix time `t`, in seconds (-4 h in summer time, else -5 h).
pub fn et_offset(t: u64) -> i64 {
    let (y, _, _) = civil((t / 86_400) as i64);
    // DST starts the 2nd Sunday of March at 02:00 EST (07:00 UTC), ends the 1st Sunday of November at 02:00 EDT (06:00 UTC).
    let start = nth_sunday(y, 3, 2) * 86_400 + 7 * 3600;
    let end = nth_sunday(y, 11, 1) * 86_400 + 6 * 3600;
    let t = t as i64;
    if t >= start && t < end { -4 * 3600 } else { -5 * 3600 }
}

/// Unix time of a wall clock (given as seconds since the epoch of the same digits read as UTC) in a US zone as TWS
/// names it ("US/Eastern", "America/Chicago", "EST5EDT", ...); `None` for a zone this does not know.
pub fn wall_to_unix(wall: i64, zone: &str) -> Option<u64> {
    let z = zone.trim().to_ascii_lowercase();
    // hours from Eastern
    let k: i64 = match z.as_str() {
        "utc" | "gmt" | "z" => return u64::try_from(wall).ok(),
        "us/eastern" | "america/new_york" | "est" | "edt" | "est5edt" | "et" => 0,
        "us/central" | "america/chicago" | "cst" | "cdt" | "cst6cdt" | "ct" => -1,
        "us/mountain" | "america/denver" | "mst" | "mdt" | "mst7mdt" | "mt" => -2,
        "us/pacific" | "america/los_angeles" | "pst" | "pdt" | "pst8pdt" | "pt" => -3,
        _ => return None,
    };
    let guess = u64::try_from(wall + 5 * 3600 - k * 3600).ok()?;
    let off = et_offset(guess) + k * 3600;
    u64::try_from(wall - off).ok()
}

/// Seconds since the epoch, shifted so that the UTC fields of the result are the Eastern wall clock.
pub fn et_wall(t: u64) -> i64 {
    t as i64 + et_offset(t)
}

pub fn et_hm(t: u64) -> String {
    let s = et_wall(t).rem_euclid(86_400);
    format!("{:02}:{:02}", s / 3600, s % 3600 / 60)
}

pub fn et_hms(t: u64) -> String {
    let s = et_wall(t).rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
}

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// "Dec 21" for the Eastern calendar day of `t`.
pub fn et_date(t: u64) -> String {
    let (_, m, d) = civil(et_wall(t).div_euclid(86_400));
    format!("{} {d}", MONTHS[m as usize - 1])
}

/// "Dec 21" for the UTC calendar day of `t` (daily bars are stamped at UTC midnight).
pub fn utc_date(t: u64) -> String {
    let (_, m, d) = civil((t / 86_400) as i64);
    format!("{} {d}", MONTHS[m as usize - 1])
}

/// Eastern calendar day number of `t`.
pub fn et_day(t: u64) -> i64 {
    et_wall(t).div_euclid(86_400)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn winter_and_summer_offsets() {
        assert_eq!(et_hm(1_797_883_200), "15:00"); // 2026-12-21 20:00 UTC, EST
        assert_eq!(et_hm(1_782_907_200), "08:00"); // 2026-07-01 12:00 UTC, EDT
        assert_eq!(et_date(1_797_883_200), "Dec 21");
    }

    #[test]
    fn civil_roundtrip() {
        for d in [0i64, 19_000, 20_443, 21_000] {
            let (y, m, dd) = civil(d);
            assert_eq!(days_from_civil(y, m, dd), d);
        }
        assert_eq!(days_from_civil(2026, 12, 22), 20_809);
        assert_eq!(weekday(days_from_civil(2026, 12, 22)), 2); // Tuesday
    }

    #[test]
    fn dst_switch_days_2026() {
        // 2026: starts Mar 8, ends Nov 1.
        assert_eq!(et_offset(1_772_953_199), -5 * 3600); // 2026-03-08 06:59:59 UTC
        assert_eq!(et_offset(1_772_953_200), -4 * 3600); // 07:00:00 UTC
        assert_eq!(et_offset(1_793_512_799), -4 * 3600); // 2026-11-01 05:59:59 UTC
        assert_eq!(et_offset(1_793_512_800), -5 * 3600);
    }

    #[test]
    fn tws_wall_clocks() {
        // 2026-11-10 20:17:28 US/Central = 2026-11-11 02:17:28 UTC (standard time)
        let wall = days_from_civil(2026, 11, 10) * 86_400 + 20 * 3600 + 17 * 60 + 28;
        assert_eq!(wall_to_unix(wall, "US/Central"), Some((days_from_civil(2026, 11, 11) * 86_400 + 2 * 3600 + 17 * 60 + 28) as u64));
        // summer: 2026-07-01 09:30:00 US/Eastern = 13:30 UTC
        let wall = days_from_civil(2026, 7, 1) * 86_400 + 9 * 3600 + 30 * 60;
        assert_eq!(wall_to_unix(wall, "US/Eastern"), Some((days_from_civil(2026, 7, 1) * 86_400 + 13 * 3600 + 30 * 60) as u64));
        assert_eq!(wall_to_unix(wall, "Asia/Tokyo"), None);
    }
}
