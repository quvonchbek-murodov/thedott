use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Reads a time as agents and Kubernetes write it, such as `2026-12-24T09:30:00.000Z`.
pub(crate) fn seconds(time: &str) -> Option<i64> {
    let number = |from: usize, to: usize| time.get(from..to)?.parse::<i32>().ok();
    // SAFETY: All zeros is a valid `tm`, and the pointer is to a value that outlives the call.
    unsafe {
        let mut utc: libc::tm = std::mem::zeroed();
        (utc.tm_year, utc.tm_mon, utc.tm_mday) = (number(0, 4)? - 1900, number(5, 7)? - 1, number(8, 10)?);
        (utc.tm_hour, utc.tm_min, utc.tm_sec) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
        Some(libc::timegm(&mut utc)).filter(|seconds| *seconds > 0)
    }
}

/// The time so many seconds after 1970. Anybody can write any number into a commit, also one that is too large for this.
pub(crate) fn system_time(seconds: u64) -> Option<SystemTime> {
    UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
}

/// The time of the day here, such as `14:32`.
pub fn clock(time: SystemTime) -> Option<String> {
    let local = local(time)?;
    Some(format!("{:02}:{:02}", local.tm_hour, local.tm_min))
}

/// The time of the day here to the second, as `ps` writes it.
pub(crate) fn exact_clock(time: SystemTime) -> Option<String> {
    let local = local(time)?;
    Some(format!("{:02}:{:02}:{:02}", local.tm_hour, local.tm_min, local.tm_sec))
}

/// The time of the day here, after the day unless that is today, such as `on Mon 28 Dec at 14:32`.
pub fn day_and_clock(time: SystemTime) -> Option<String> {
    let (day, today, clock) = (local(time)?, local(SystemTime::now())?, clock(time)?);
    if (day.tm_year, day.tm_yday) == (today.tm_year, today.tm_yday) {
        return Some(format!("at {clock}"));
    }
    Some(format!("on {} at {clock}", day_name(&day)?))
}

/// The day here with its year, such as `Mon 28 Dec 2026`.
pub(crate) fn full_day(time: SystemTime) -> Option<String> {
    let day = local(time)?;
    Some(format!("{} {}", day_name(&day)?, day.tm_year + 1900))
}

/// Such as `Mon 28 Dec`.
fn day_name(day: &libc::tm) -> Option<String> {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let name = DAYS.get(usize::try_from(day.tm_wday).ok()?)?;
    let month = MONTHS.get(usize::try_from(day.tm_mon).ok()?)?;
    Some(format!("{name} {} {month}", day.tm_mday))
}

fn local(time: SystemTime) -> Option<libc::tm> {
    let seconds: libc::time_t = time.duration_since(UNIX_EPOCH).ok()?.as_secs().try_into().ok()?;
    // SAFETY: All zeros is a valid `tm`, and both pointers are to values that outlive the call.
    unsafe {
        let mut local: libc::tm = std::mem::zeroed();
        (!libc::localtime_r(&seconds, &mut local).is_null()).then_some(local)
    }
}
