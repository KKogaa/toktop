//! Usage events, time windows, and aggregation shared by every source.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::sources::Harness;

const MS_PER_HOUR: i64 = 3_600_000;
const MS_PER_DAY: i64 = 24 * MS_PER_HOUR;

/// One billable request, as reported by a harness log.
#[derive(Debug, Clone, Serialize)]
pub struct UsageEvent {
    pub harness: Harness,
    pub model: String,
    pub project: String,
    pub session: String,
    pub timestamp: String,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

/// Token totals for a set of events.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct UsageTotals {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl UsageTotals {
    pub fn add_event(&mut self, event: &UsageEvent) {
        self.input += event.input;
        self.output += event.output;
        self.cache_read += event.cache_read;
        self.cache_write += event.cache_write;
    }
}

/// Time window used to group usage against provider limit periods.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub enum Window {
    #[serde(rename = "5h")]
    H5,
    #[serde(rename = "24h")]
    H24,
    #[serde(rename = "7d")]
    D7,
    #[serde(rename = "30d")]
    D30,
    #[serde(rename = "all")]
    All,
}

impl Window {
    pub const ALL: [Window; 5] = [
        Window::H5,
        Window::H24,
        Window::D7,
        Window::D30,
        Window::All,
    ];

    pub const VALID_LIST: &'static str = "5h, 24h, 7d, 30d, all";

    pub fn name(self) -> &'static str {
        match self {
            Window::H5 => "5h",
            Window::H24 => "24h",
            Window::D7 => "7d",
            Window::D30 => "30d",
            Window::All => "all",
        }
    }

    pub fn duration_ms(self) -> Option<i64> {
        match self {
            Window::H5 => Some(5 * MS_PER_HOUR),
            Window::H24 => Some(24 * MS_PER_HOUR),
            Window::D7 => Some(7 * MS_PER_DAY),
            Window::D30 => Some(30 * MS_PER_DAY),
            Window::All => None,
        }
    }
}

impl fmt::Display for Window {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Window {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "5h" => Ok(Window::H5),
            "24h" => Ok(Window::H24),
            "7d" => Ok(Window::D7),
            "30d" => Ok(Window::D30),
            "all" | "all-time" => Ok(Window::All),
            _ => Err(format!(
                "invalid window '{s}'; valid windows: {}",
                Self::VALID_LIST
            )),
        }
    }
}

/// Current wall-clock time as Unix epoch milliseconds.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Parse an RFC3339/ISO-8601 timestamp into Unix epoch milliseconds.
///
/// Supports `Z`/`z` and `+HH:MM`/`-HH:MM` offsets, optional fractional seconds,
/// and validates Gregorian calendar dates including leap years.
pub fn parse_timestamp_ms(input: &str) -> Option<i64> {
    let bytes = input.as_bytes();
    if bytes.len() < 20 {
        return None;
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }

    let year = parse_digits(&bytes[0..4])?;
    let month = parse_digits(&bytes[5..7])? as u32;
    let day = parse_digits(&bytes[8..10])? as u32;
    let hour = parse_digits(&bytes[11..13])? as u32;
    let minute = parse_digits(&bytes[14..16])? as u32;
    let second = parse_digits(&bytes[17..19])? as u32;

    if !(1..=12).contains(&month)
        || day == 0
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }

    let mut pos = 19;
    let mut millis: i64 = 0;
    if bytes.get(pos) == Some(&b'.') {
        pos += 1;
        let frac_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        let frac = &bytes[frac_start..pos];
        if frac.is_empty() {
            return None;
        }
        let mut scale = 100_i64;
        for &b in frac.iter().take(3) {
            millis += i64::from(b - b'0') * scale;
            scale /= 10;
        }
    }

    let offset_ms = match bytes.get(pos)? {
        b'Z' | b'z' => {
            if pos + 1 != bytes.len() {
                return None;
            }
            0
        }
        sign @ (b'+' | b'-') => {
            if pos + 6 != bytes.len() || bytes[pos + 3] != b':' {
                return None;
            }
            let off_h = parse_digits(&bytes[pos + 1..pos + 3])?;
            let off_m = parse_digits(&bytes[pos + 4..pos + 6])?;
            if off_h > 23 || off_m > 59 {
                return None;
            }
            let total = (off_h * 60 + off_m) * 60_000;
            if *sign == b'+' {
                total
            } else {
                -total
            }
        }
        _ => return None,
    };

    let days = days_from_civil(year, month, day);
    let secs = days
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second))?;
    let local_ms = secs.checked_mul(1_000)?.checked_add(millis)?;
    local_ms.checked_sub(offset_ms)
}

fn parse_digits(slice: &[u8]) -> Option<i64> {
    if slice.is_empty() {
        return None;
    }
    let mut value: i64 = 0;
    for &b in slice {
        if !b.is_ascii_digit() {
            return None;
        }
        value = value * 10 + i64::from(b - b'0');
    }
    Some(value)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Whether an event falls inside `window` relative to `now_ms`.
///
/// Bounded windows include `[now_ms - duration, now_ms]` inclusive. `Window::All`
/// includes every event regardless of timestamp.
pub fn event_in_window(event: &UsageEvent, window: Window, now_ms: i64) -> bool {
    let Some(duration_ms) = window.duration_ms() else {
        return true;
    };
    let Some(ts) = parse_timestamp_ms(&event.timestamp) else {
        return false;
    };
    let start = now_ms.saturating_sub(duration_ms);
    ts >= start && ts <= now_ms
}

/// Filter events to those falling inside `window` relative to `now_ms`.
pub fn filter_window(events: &[UsageEvent], window: Window, now_ms: i64) -> Vec<UsageEvent> {
    events
        .iter()
        .filter(|event| event_in_window(event, window, now_ms))
        .cloned()
        .collect()
}

/// Sum events per model, ordered by model name.
pub fn total_by_model(events: &[UsageEvent]) -> BTreeMap<String, UsageTotals> {
    let mut totals: BTreeMap<String, UsageTotals> = BTreeMap::new();
    for event in events {
        totals
            .entry(event.model.clone())
            .or_default()
            .add_event(event);
    }
    totals
}
