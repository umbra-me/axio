const MILLIS_PER_DAY: i64 = 86_400_000;
const MILLIS_PER_MINUTE: i64 = 60_000;
const EPOCH_DAY: i64 = days_before_year(1970);

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Timestamp(i64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UtcOffset(i16);

impl UtcOffset {
    pub const UTC: Self = Self(0);

    pub fn from_minutes(minutes: i16) -> Option<Self> {
        (-1439..=1439).contains(&minutes).then_some(Self(minutes))
    }

    fn millis(self) -> i64 {
        i64::from(self.0) * MILLIS_PER_MINUTE
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Day {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

impl Timestamp {
    pub fn from_unix_millis(millis: i64) -> Option<Self> {
        let day = millis.div_euclid(MILLIS_PER_DAY) + EPOCH_DAY;
        (0..days_before_year(10_000))
            .contains(&day)
            .then_some(Self(millis))
    }

    pub fn unix_millis(self) -> i64 {
        self.0
    }

    /// ISO timestamps in the logs include seconds and a numeric offset or Z.
    /// Keep milliseconds and discard any additional fractional digits.
    pub fn parse(value: &str) -> Option<Self> {
        let [y @ .., b'-', m1, m2, b'-', d1, d2] = value.as_bytes().get(..10)? else {
            return None;
        };
        let [b'T' | b't', h1, h2, b':', m3, m4, b':', s1, s2, rest @ ..] =
            value.as_bytes().get(10..)?
        else {
            return None;
        };
        let year = decimal(y)?;
        let month = decimal(&[*m1, *m2])?;
        let day = decimal(&[*d1, *d2])?;
        let hour = decimal(&[*h1, *h2])?;
        let minute = decimal(&[*m3, *m4])?;
        let second = decimal(&[*s1, *s2])?;
        if year == 0 || !(1..=12).contains(&month) || hour > 23 || minute > 59 || second > 59 {
            return None;
        }
        let lengths = month_lengths(year);
        if !(1..=lengths[month as usize - 1]).contains(&day) {
            return None;
        }
        let (millis, zone) = if let Some(fraction) = rest.strip_prefix(b".") {
            let digits = fraction
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            let precision = digits.min(3);
            let millis = decimal(&fraction[..precision])? * 10_i32.pow(3 - precision as u32);
            (millis, &fraction[digits..])
        } else {
            (0, rest)
        };
        let offset = parse_offset(zone)?;
        let day_of_year = lengths[..month as usize - 1].iter().sum::<i32>() + day - 1;
        let utc = (days_before_year(year) + i64::from(day_of_year) - EPOCH_DAY) * MILLIS_PER_DAY
            + i64::from((hour * 3600 + minute * 60 + second) * 1000 + millis)
            - offset.millis();
        Self::from_unix_millis(utc)
    }

    pub fn day(self, offset: UtcOffset) -> Day {
        let days = (self.0 + offset.millis()).div_euclid(MILLIS_PER_DAY) + EPOCH_DAY;
        let (mut year, mut after) = (0, 10_001);
        while after - year > 1 {
            let middle = (year + after) / 2;
            if days_before_year(middle) <= days {
                year = middle;
            } else {
                after = middle;
            }
        }
        let mut day = days - days_before_year(year);
        let mut month = 1;
        for length in month_lengths(year).map(i64::from) {
            if day < length {
                break;
            }
            day -= length;
            month += 1;
        }
        Day {
            year,
            month,
            day: (day + 1) as u8,
        }
    }
}

fn decimal(bytes: &[u8]) -> Option<i32> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(bytes.iter().fold(0, |n, b| n * 10 + i32::from(b - b'0')))
}

fn parse_offset(zone: &[u8]) -> Option<UtcOffset> {
    match zone {
        [b'Z' | b'z'] => Some(UtcOffset::UTC),
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] => {
            let hour = decimal(&[*h1, *h2])? as i16;
            let minute = decimal(&[*m1, *m2])? as i16;
            if minute > 59 {
                return None;
            }
            let minutes = hour * 60 + minute;
            UtcOffset::from_minutes(if *sign == b'-' { -minutes } else { minutes })
        }
        _ => None,
    }
}

const fn days_before_year(year: i32) -> i64 {
    let y = (year - 1) as i64;
    365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400)
}

fn month_lengths(year: i32) -> [i32; 12] {
    let leap_day = i32::from(year % 4 == 0 && (year % 100 != 0 || year % 400 == 0));
    [31, 28 + leap_day, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
}
