use crate::run::Occurrence;
use serde::{Deserialize, Serialize};
use std::{fmt, io, time::SystemTime};

pub const MINUTE_MS: i64 = 60_000;
pub const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct Date(i32);

impl Date {
    pub fn new(year: i32, month: u8, day: u8) -> io::Result<Self> {
        if !(1..=9999).contains(&year)
            || !(1..=12).contains(&month)
            || !(1..=month_days(year, month)).contains(&day)
        {
            return Err(bad_time("invalid calendar date"));
        }
        let earlier_months: i32 = (1..month).map(|m| i32::from(month_days(year, m))).sum();
        Ok(Self(year_start(year) + earlier_months + i32::from(day) - 1))
    }

    fn parts(self) -> (i32, u8, u8) {
        let (mut first, mut end) = (1, 10_000);
        while end - first > 1 {
            let mid = (first + end) / 2;
            if year_start(mid) <= self.0 {
                first = mid;
            } else {
                end = mid;
            }
        }
        let mut day = self.0 - year_start(first);
        let mut month = 1;
        while day >= i32::from(month_days(first, month)) {
            day -= i32::from(month_days(first, month));
            month += 1;
        }
        (first, month, (day + 1) as u8)
    }

    pub fn weekday(self) -> u8 {
        (self.0 + 3).rem_euclid(7) as u8
    }

    fn midnight(self) -> i64 {
        i64::from(self.0) * DAY_MS
    }

    fn next(self) -> io::Result<Self> {
        Civil::from_ms(self.midnight() + DAY_MS).map(|civil| civil.date)
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (year, month, day) = self.parts();
        write!(f, "{year:04}-{month:02}-{day:02}")
    }
}

impl From<Date> for String {
    fn from(date: Date) -> Self {
        date.to_string()
    }
}

impl TryFrom<String> for Date {
    type Error = io::Error;

    fn try_from(text: String) -> io::Result<Self> {
        let bytes = text.as_bytes();
        if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
            return Err(bad_time("expected yyyy-mm-dd"));
        }
        Self::new(
            digits(&bytes[..4])?,
            digits(&bytes[5..7])?,
            digits(&bytes[8..])?,
        )
    }
}

fn year_start(year: i32) -> i32 {
    let previous = year - 1;
    previous * 365 + previous / 4 - previous / 100 + previous / 400 - 719_162
}

fn month_days(year: i32, month: u8) -> u8 {
    match month {
        2 => 28 + u8::from(year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)),
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Civil {
    pub date: Date,
    ms_since_midnight: i64,
}

impl Civil {
    /// Reads an epoch value on a clock with no UTC offset.
    pub fn from_ms(ms: i64) -> io::Result<Self> {
        let day = ms.div_euclid(DAY_MS);
        if !(i64::from(year_start(1))..i64::from(year_start(10_000))).contains(&day) {
            return Err(bad_time("time outside supported calendar"));
        }
        Ok(Self {
            date: Date(day as i32),
            ms_since_midnight: ms.rem_euclid(DAY_MS),
        })
    }

    pub fn minute(self) -> u16 {
        (self.ms_since_midnight / MINUTE_MS) as u16
    }

    fn nominal_ms(self) -> i64 {
        self.date.midnight() + self.ms_since_midnight
    }
}

pub trait Clock {
    fn now(&self) -> i64;
    fn local(&self, utc_ms: i64) -> io::Result<Civil>;
}

pub struct HostClock;

impl Clock for HostClock {
    fn now(&self) -> i64 {
        crate::epoch_ms(SystemTime::now())
    }

    fn local(&self, utc_ms: i64) -> io::Result<Civil> {
        host_local(utc_ms)
    }
}

#[cfg(unix)]
#[repr(C)]
struct Tm {
    sec: std::ffi::c_int,
    min: std::ffi::c_int,
    hour: std::ffi::c_int,
    mday: std::ffi::c_int,
    mon: std::ffi::c_int,
    year: std::ffi::c_int,
    wday: std::ffi::c_int,
    yday: std::ffi::c_int,
    isdst: std::ffi::c_int,
    gmtoff: std::ffi::c_long,
    zone: *const std::ffi::c_char,
}

#[cfg(unix)]
fn host_local(utc_ms: i64) -> io::Result<Civil> {
    unsafe extern "C" {
        fn localtime_r(time: *const i64, result: *mut Tm) -> *mut Tm;
    }
    let secs = utc_ms.div_euclid(1000);
    let mut local = std::mem::MaybeUninit::<Tm>::uninit();
    // macOS, glibc and musl fill a caller-owned struct tm on success.
    if unsafe { localtime_r(&secs, local.as_mut_ptr()) }.is_null() {
        return Err(io::Error::last_os_error());
    }
    let local = unsafe { local.assume_init() };
    Ok(Civil {
        date: Date::new(local.year + 1900, (local.mon + 1) as u8, local.mday as u8)?,
        ms_since_midnight: i64::from(local.hour) * HOUR_MS
            + i64::from(local.min) * MINUTE_MS
            + i64::from(local.sec) * 1000
            + utc_ms.rem_euclid(1000),
    })
}

#[cfg(all(test, unix))]
#[test]
fn unix_tm_matches_platform_layout() {
    use std::mem::{align_of, offset_of, size_of};
    assert_eq!(
        (
            size_of::<Tm>(),
            align_of::<Tm>(),
            offset_of!(Tm, gmtoff),
            offset_of!(Tm, zone)
        ),
        (56, 8, 40, 48)
    );
    assert_eq!(offset_of!(Tm, sec), 0);
    assert_eq!(offset_of!(Tm, hour), 8);
    assert_eq!(offset_of!(Tm, year), 20);
}

#[cfg(windows)]
#[repr(C)]
struct WindowsSystemTime {
    year: u16,
    month: u16,
    weekday: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    millisecond: u16,
}

#[cfg(all(test, windows))]
#[test]
fn windows_system_time_matches_kernel_layout() {
    use std::mem::{align_of, offset_of, size_of};
    assert_eq!(
        (
            size_of::<WindowsSystemTime>(),
            align_of::<WindowsSystemTime>()
        ),
        (16, 2)
    );
    assert_eq!(offset_of!(WindowsSystemTime, day), 6);
    assert_eq!(offset_of!(WindowsSystemTime, millisecond), 14);
}

#[cfg(windows)]
fn host_local(utc_ms: i64) -> io::Result<Civil> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SystemTimeToTzSpecificLocalTimeEx(
            zone: *const std::ffi::c_void,
            utc: *const WindowsSystemTime,
            local: *mut WindowsSystemTime,
        ) -> i32;
    }

    let nominal = Civil::from_ms(utc_ms)?;
    let (year, month, day) = nominal.date.parts();
    let utc = WindowsSystemTime {
        year: year as u16,
        month: u16::from(month),
        weekday: 0,
        day: u16::from(day),
        hour: nominal.minute() / 60,
        minute: nominal.minute() % 60,
        second: (nominal.ms_since_midnight / 1000 % 60) as u16,
        millisecond: (nominal.ms_since_midnight % 1000) as u16,
    };
    let mut local = std::mem::MaybeUninit::<WindowsSystemTime>::uninit();
    // A null zone selects the active Windows time zone. Success initializes local.
    if unsafe { SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &utc, local.as_mut_ptr()) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let local = unsafe { local.assume_init() };
    Ok(Civil {
        date: Date::new(i32::from(local.year), local.month as u8, local.day as u8)?,
        ms_since_midnight: i64::from(local.hour) * HOUR_MS
            + i64::from(local.minute) * MINUTE_MS
            + i64::from(local.second) * 1000
            + i64::from(local.millisecond),
    })
}

fn resolve(clock: &dyn Clock, date: Date, minute: u16) -> io::Result<i64> {
    let target = date.midnight() + i64::from(minute) * MINUTE_MS;
    let offset = |utc| clock.local(utc).map(|local| local.nominal_ms() - utc);

    // Probe both sides of the date for offset changes. Verify each inverse by
    // round-trip because applying an offset alone would normalize a DST gap.
    let mut earlier = target - 36 * HOUR_MS;
    let mut before = offset(earlier)?;
    let mut exact = None;
    let mut gap = None;
    for step in 0..=12 {
        let later = target + (step * 6 - 36) * HOUR_MS;
        let after = offset(later)?;
        let candidate = target - after;
        if clock.local(candidate)?.nominal_ms() == target {
            exact = Some(exact.map_or(candidate, |best: i64| best.min(candidate)));
        }
        if after > before {
            let (mut left, mut right) = (earlier, later);
            while right - left > 1 {
                let mid = left + (right - left) / 2;
                if offset(mid)? == before {
                    left = mid;
                } else {
                    right = mid;
                }
            }
            if (right + before..right + after).contains(&target) {
                gap = Some(right);
            }
        }
        earlier = later;
        before = after;
    }
    exact
        .or(gap)
        .ok_or_else(|| bad_time("cannot resolve host civil time"))
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Schedule {
    Once {
        #[serde(rename = "atMs")]
        at_ms: i64,
    },
    Every {
        minutes: u32,
    },
    Daily {
        minute: u16,
    },
    Weekdays {
        minute: u16,
        days: Vec<u8>,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Slot {
    pub due_ms: i64,
    pub date: Option<Date>,
}

impl Slot {
    pub fn instant(due_ms: i64) -> Self {
        Self { due_ms, date: None }
    }

    pub fn occurrence(self, job_id: &str) -> String {
        match self.date {
            Some(date) => Occurrence::civil(job_id, &date.to_string()),
            None => Occurrence::interval(job_id, self.due_ms),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Due {
    Future,
    Fire { late: bool },
    Missed,
    Expired,
}

pub fn disposition(now: i64, slot: Slot, grace_ms: i64, expires_ms: Option<i64>) -> Due {
    if now < slot.due_ms {
        return Due::Future;
    }
    match expires_ms {
        Some(expires) if now > expires => Due::Expired,
        None if now.saturating_sub(slot.due_ms) > grace_ms => Due::Missed,
        _ => Due::Fire {
            late: now > slot.due_ms,
        },
    }
}

impl Schedule {
    pub fn validate(&self) -> io::Result<()> {
        match self {
            Self::Every { minutes } if *minutes < 15 => {
                Err(bad_time("interval must be at least 15 minutes"))
            }
            Self::Daily { minute } | Self::Weekdays { minute, .. } if *minute >= 1440 => {
                Err(bad_time("invalid civil minute"))
            }
            Self::Weekdays { days, .. } if days.is_empty() || days.iter().any(|&day| day > 6) => {
                Err(bad_time("invalid weekday set"))
            }
            _ => Ok(()),
        }
    }

    pub fn grace_ms(&self) -> i64 {
        match self {
            Self::Every { minutes } => {
                (i64::from(*minutes) * MINUTE_MS / 2).clamp(2 * MINUTE_MS, 2 * HOUR_MS)
            }
            _ => 2 * HOUR_MS,
        }
    }

    pub fn first(&self, clock: &dyn Clock, now: i64) -> io::Result<Slot> {
        self.validate()?;
        match self {
            Self::Once { at_ms } => Ok(Slot::instant(*at_ms)),
            Self::Every { minutes } => {
                let period = i64::from(*minutes) * MINUTE_MS;
                Ok(Slot::instant(
                    now.checked_add(period)
                        .ok_or_else(|| bad_time("interval overflow"))?,
                ))
            }
            _ => self.find(clock, clock.local(now)?.date, now),
        }
    }

    pub fn refresh(&self, clock: &dyn Clock, mut slot: Slot) -> io::Result<Slot> {
        if let Some(minute) = self.minute() {
            let date = slot
                .date
                .ok_or_else(|| bad_time("civil schedule has no date"))?;
            slot.due_ms = resolve(clock, date, minute)?;
        }
        Ok(slot)
    }

    pub fn advance(&self, clock: &dyn Clock, slot: Slot, now: i64) -> io::Result<Option<Slot>> {
        self.validate()?;
        match self {
            Self::Once { .. } => Ok(None),
            Self::Every { minutes } => {
                let period = i128::from(*minutes) * i128::from(MINUTE_MS);
                let elapsed = (i128::from(now) - i128::from(slot.due_ms)).max(0);
                let next = i128::from(slot.due_ms) + (elapsed / period + 1) * period;
                let next = i64::try_from(next).map_err(|_| bad_time("interval overflow"))?;
                Ok(Some(Slot::instant(next)))
            }
            _ => {
                let date = slot
                    .date
                    .ok_or_else(|| bad_time("civil schedule has no date"))?;
                let next = date.next()?.max(clock.local(now)?.date);
                self.find(clock, next, now.saturating_add(1)).map(Some)
            }
        }
    }

    fn minute(&self) -> Option<u16> {
        match self {
            Self::Daily { minute } | Self::Weekdays { minute, .. } => Some(*minute),
            _ => None,
        }
    }

    fn find(&self, clock: &dyn Clock, mut date: Date, earliest: i64) -> io::Result<Slot> {
        let minute = self
            .minute()
            .ok_or_else(|| bad_time("schedule is not civil"))?;
        loop {
            if !matches!(self, Self::Weekdays { days, .. } if !days.contains(&date.weekday())) {
                let due_ms = resolve(clock, date, minute)?;
                if due_ms >= earliest {
                    return Ok(Slot {
                        due_ms,
                        date: Some(date),
                    });
                }
            }
            date = date.next()?;
        }
    }
}

fn digits<T: std::str::FromStr>(text: &[u8]) -> io::Result<T> {
    if text.is_empty() || !text.iter().all(u8::is_ascii_digit) {
        return Err(bad_time("expected digits"));
    }
    std::str::from_utf8(text)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| bad_time("number out of range"))
}

pub fn parse_minute(text: &str) -> io::Result<u16> {
    let bytes = text.as_bytes();
    if bytes.len() != 5 || bytes[2] != b':' {
        return Err(bad_time("expected hh:mm"));
    }
    let hour: u16 = digits(&bytes[..2])?;
    let minute: u16 = digits(&bytes[3..])?;
    if hour >= 24 || minute >= 60 {
        return Err(bad_time("invalid hh:mm"));
    }
    Ok(hour * 60 + minute)
}

pub fn parse_rfc3339(text: &str) -> io::Result<i64> {
    let bytes = text.as_bytes();
    if !text.is_ascii()
        || bytes.len() < 20
        || !matches!(bytes[10], b'T' | b't')
        || bytes[16] != b':'
    {
        return Err(bad_time("expected RFC 3339 time with UTC offset"));
    }
    let date = Date::try_from(text[..10].to_owned())?;
    let minute = parse_minute(&text[11..16])?;
    let second: i64 = digits(&bytes[17..19])?;
    if second >= 60 {
        return Err(bad_time("invalid seconds or leap second"));
    }
    let mut zone = &text[19..];
    let mut millis = 0;
    if let Some(fraction) = zone.strip_prefix('.') {
        let digits_end = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if digits_end == 0 {
            return Err(bad_time("empty fractional second"));
        }
        for (byte, place) in fraction.bytes().take(digits_end.min(3)).zip([100, 10, 1]) {
            millis += i64::from(byte - b'0') * place;
        }
        zone = &fraction[digits_end..];
    }
    let offset = match zone.as_bytes() {
        [b'Z' | b'z'] => 0,
        [sign @ (b'+' | b'-'), _, _, b':', _, _] => {
            let minutes = i64::from(parse_minute(&zone[1..])?);
            if *sign == b'+' { minutes } else { -minutes }
        }
        _ => return Err(bad_time("expected RFC 3339 UTC offset")),
    };
    Ok(date.midnight() + (i64::from(minute) - offset) * MINUTE_MS + second * 1000 + millis)
}

fn bad_time(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn date(year: i32, month: u8, day: u8) -> Date {
        Date::new(year, month, day).unwrap()
    }

    pub(crate) struct FakeClock {
        pub now: i64,
        pub initial_offset: i64,
        pub change: Option<(i64, i64)>,
    }

    impl Clock for FakeClock {
        fn now(&self) -> i64 {
            self.now
        }

        fn local(&self, utc_ms: i64) -> io::Result<Civil> {
            let offset = self
                .change
                .filter(|&(at, _)| utc_ms >= at)
                .map_or(self.initial_offset, |(_, offset)| offset);
            Civil::from_ms(utc_ms + offset)
        }
    }

    #[test]
    fn gap_uses_first_valid_instant_on_the_same_date() {
        let day = date(2026, 3, 8);
        let two_am = day.midnight() + 2 * HOUR_MS;
        let jump = two_am + 5 * HOUR_MS;
        let clock = FakeClock {
            now: jump,
            initial_offset: -5 * HOUR_MS,
            change: Some((jump, -4 * HOUR_MS)),
        };
        let schedule = Schedule::Daily { minute: 150 };
        let slot = schedule.find(&clock, day, jump).unwrap();
        assert_eq!(slot.due_ms, jump);
        assert_eq!(slot.occurrence("job"), "job:2026-03-08");
        assert_eq!(
            schedule.advance(&clock, slot, jump).unwrap().unwrap().date,
            Some(date(2026, 3, 9))
        );
    }

    #[test]
    fn overlap_chooses_earlier_instant_and_one_date_key() {
        let day = date(2026, 11, 1);
        let one_thirty = day.midnight() + 90 * MINUTE_MS;
        let rollback = day.midnight() + 6 * HOUR_MS;
        let clock = FakeClock {
            now: rollback,
            initial_offset: -4 * HOUR_MS,
            change: Some((rollback, -5 * HOUR_MS)),
        };
        let schedule = Schedule::Daily { minute: 90 };
        let slot = schedule.find(&clock, day, i64::MIN).unwrap();
        assert_eq!(slot.due_ms, one_thirty + 4 * HOUR_MS);
        assert_eq!(slot.occurrence("job"), "job:2026-11-01");
        assert_eq!(
            schedule
                .advance(&clock, slot, one_thirty + 5 * HOUR_MS)
                .unwrap()
                .unwrap()
                .date,
            Some(date(2026, 11, 2))
        );
    }

    #[test]
    fn catch_up_advances_past_all_missed_slots_in_one_step() {
        let schedule = Schedule::Every { minutes: 15 };
        let period = 15 * MINUTE_MS;
        let now = 5 * period + 1;
        let clock = FakeClock {
            now,
            initial_offset: 0,
            change: None,
        };
        let first = Slot::instant(0);
        assert_eq!(
            disposition(now, first, 6 * period, None),
            Due::Fire { late: true }
        );
        assert_eq!(disposition(now, first, period / 2, None), Due::Missed);
        assert_eq!(
            schedule.advance(&clock, first, now).unwrap(),
            Some(Slot::instant(6 * period))
        );
        assert_eq!(disposition(now, first, 0, Some(now - 1)), Due::Expired);
        assert_eq!(
            disposition(now, first, 0, Some(now)),
            Due::Fire { late: true }
        );
    }

    #[test]
    fn host_clock_round_trips_the_current_minute() {
        let clock = HostClock;
        let now = clock.now().div_euclid(MINUTE_MS) * MINUTE_MS;
        let local = clock.local(now).unwrap();
        let chosen = resolve(&clock, local.date, local.minute()).unwrap();
        assert_eq!(clock.local(chosen).unwrap(), local);
        assert!(chosen <= now);
    }

    #[test]
    fn rfc3339_accepts_offsets_and_rejects_invalid_dates() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00.123456Z").unwrap(), 123);
        assert_eq!(parse_rfc3339("1969-12-31T19:00:00-05:00").unwrap(), 0);
        assert!(parse_rfc3339("2026-02-29T12:00:00Z").is_err());
        assert!(parse_rfc3339("2024-02-29T12:00:00").is_err());
        assert_eq!(date(2024, 2, 29).weekday(), 3);
    }
}
