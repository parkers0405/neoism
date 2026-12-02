//! The deterministic Date slice. All civil arithmetic is proleptic Gregorian;
//! nothing here consults the clock, environment, locale, or time-zone database.
use super::*;
use std::num::NonZeroUsize;

const DAY_MS: i64 = 86_400_000;
const CLIP_MS: i64 = 8_640_000_000_000_000;
pub(super) const MAX_ISO_LEN: usize = 27;

// The original timestamp stays inline for compatibility with old checkpoints.
// Updates live in the run heap and are shared by all aliases of this identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Date {
    id: NonZeroUsize,
    #[serde(deserialize_with = "decode_millis")]
    ms: Option<i64>,
}

fn decode_millis<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<i64>, D::Error> {
    let ms = Option::<i64>::deserialize(de)?;
    if ms.is_some_and(|ms| !(-CLIP_MS..=CLIP_MS).contains(&ms)) {
        return Err(serde::de::Error::custom("Date milliseconds exceed TimeClip range"));
    }
    Ok(ms)
}

impl Date {
    pub(super) fn identity(self) -> usize { self.id.get() }
    pub(super) fn clone_in(self, state: &mut State) -> R<Self> {
        let id = state.function_ids.checked_add(1).and_then(NonZeroUsize::new)
            .ok_or_else(|| fault("limit", "Date identity overflow", usize::MAX, true))?;
        state.function_ids = id.get();
        Ok(Self { id, ms: state.date_updates.get(&self.id).copied().unwrap_or(self.ms) })
    }
    pub(super) fn valid_identity(self, last_id: usize) -> bool {
        self.id.get() <= last_id
    }
}

pub(super) const UPDATE_BYTES: usize = 64;

pub(super) fn valid_updates(updates: &BTreeMap<NonZeroUsize, Option<i64>>, last_id: usize, allocated: usize) -> bool {
    !updates.is_empty() && updates.len() <= allocated / UPDATE_BYTES && updates.iter().all(|(id, ms)| {
        id.get() <= last_id && ms.is_none_or(|ms| (-CLIP_MS..=CLIP_MS).contains(&ms))
    })
}

fn clip(ms: f64) -> Option<i64> {
    (ms.is_finite() && ms.abs() <= CLIP_MS as f64).then(|| ms.trunc() as i64)
}

fn number(ms: Option<i64>) -> V {
    V::Num(ms.map_or(f64::NAN, |ms| ms as f64))
}

// March-based 400-year eras. The caller supplies bounded years and a 1-based
// month; using a day in 1..=31 allows ISO's reference calendar rollover.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let y = year.rem_euclid(400);
    let m = (month + 9) % 12;
    era * 146_097 + y * 365 + y / 4 - y / 100 + (153 * m + 2) / 5 + day - 1 - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let d = days.rem_euclid(146_097);
    let y = (d - d / 1460 + d / 36_524 - d / 146_096) / 365;
    let doy = d - (y * 365 + y / 4 - y / 100);
    let m = (5 * doy + 2) / 153;
    let month = (m + 2) % 12 + 1;
    (era * 400 + y + i64::from(month <= 2), month, doy - (153 * m + 2) / 5 + 1)
}

pub(super) fn iso_string(ms: i64) -> String {
    let (year, month, day) = civil_from_days(ms.div_euclid(DAY_MS));
    let year = if (0..=9999).contains(&year) { format!("{year:04}") } else { format!("{year:+07}") };
    let t = ms.rem_euclid(DAY_MS);
    format!("{year}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        t / 3_600_000, t / 60_000 % 60, t / 1000 % 60, t % 1000)
}

fn digits(input: &mut &[u8], n: usize) -> Option<i64> {
    let head = input.get(..n)?;
    let mut value = 0;
    for &byte in head {
        if !byte.is_ascii_digit() { return None; }
        value = value * 10 + i64::from(byte - b'0');
    }
    *input = &input[n..];
    Some(value)
}

fn take(input: &mut &[u8], byte: u8) -> bool {
    if let Some(tail) = input.strip_prefix(&[byte]) {
        *input = tail;
        true
    } else {
        false
    }
}

fn parse_iso(mut input: &[u8]) -> Option<i64> {
    let year = if take(&mut input, b'-') {
        let year = digits(&mut input, 6)?;
        if year == 0 { return None; }
        -year
    } else {
        let width = if take(&mut input, b'+') { 6 } else { 4 };
        digits(&mut input, width)?
    };
    let mut month = 1;
    let mut day = 1;
    let mut full_date = false;
    if take(&mut input, b'-') {
        month = digits(&mut input, 2)?;
        if take(&mut input, b'-') {
            day = digits(&mut input, 2)?;
            full_date = true;
        }
    }
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) { return None; }
    let midnight = days_from_civil(year, month, day) * DAY_MS;
    if matches!(input, b"" | b"Z" | b"z") {
        return (-CLIP_MS..=CLIP_MS).contains(&midnight).then_some(midnight);
    }
    if !full_date || !(take(&mut input, b'T') || take(&mut input, b't')) { return None; }
    let h = digits(&mut input, 2)?;
    if !take(&mut input, b':') { return None; }
    let m = digits(&mut input, 2)?;
    let (mut s, mut ms) = (0, 0);
    if take(&mut input, b':') {
        s = digits(&mut input, 2)?;
        if take(&mut input, b'.') {
            let n = input.iter().take_while(|byte| byte.is_ascii_digit()).count();
            if n == 0 { return None; }
            let kept = n.min(3);
            ms = digits(&mut input, kept)? * [100, 10, 1][kept - 1];
            input = &input[n - kept..];
        }
    }
    if h > 24 || m > 59 || s > 59 || (h == 24 && (m != 0 || s != 0 || ms != 0)) { return None; }
    let offset = if take(&mut input, b'Z') || take(&mut input, b'z') {
        0
    } else {
        let sign = if take(&mut input, b'+') { 1 } else if take(&mut input, b'-') { -1 } else { return None; };
        let oh = digits(&mut input, 2)?;
        take(&mut input, b':');
        let om = digits(&mut input, 2)?;
        if oh > 23 || om > 59 { return None; }
        sign * (oh * 60 + om)
    };
    let time = midnight + ((h * 60 + m - offset) * 60 + s) * 1000 + ms;
    (input.is_empty() && (-CLIP_MS..=CLIP_MS).contains(&time)).then_some(time)
}

const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

fn parse_gmt(text: &str) -> Option<i64> {
    let mut fields = text.split_ascii_whitespace();
    let weekday = fields.next()?.strip_suffix(',')?;
    let day = fields.next()?;
    let month = fields.next()?;
    let month = MONTHS.iter().position(|m| m.eq_ignore_ascii_case(month))? as i64 + 1;
    let year = fields.next()?;
    let mut time = fields.next()?.as_bytes();
    if !DAYS.iter().any(|d| d.eq_ignore_ascii_case(weekday))
        || !fields.next()?.eq_ignore_ascii_case("GMT") || fields.next().is_some() { return None; }
    if !(1..=2).contains(&day.len()) || !day.bytes().all(|b| b.is_ascii_digit()) { return None; }
    let day = day.parse::<i64>().ok()?;
    let year_digits = year.strip_prefix('-').unwrap_or(year);
    if !(4..=6).contains(&year_digits.len()) || !year_digits.bytes().all(|b| b.is_ascii_digit()) { return None; }
    let year = year.parse::<i64>().ok()?;
    let hour = digits(&mut time, 2)?;
    if !take(&mut time, b':') { return None; }
    let minute = digits(&mut time, 2)?;
    if !take(&mut time, b':') { return None; }
    let second = digits(&mut time, 2)?;
    if !time.is_empty() || hour > 23 || minute > 59 || second > 59 || !(1..=31).contains(&day) { return None; }
    let days = days_from_civil(year, month, day);
    if civil_from_days(days) != (year, month, day) { return None; }
    let ms = days * DAY_MS + ((hour * 60 + minute) * 60 + second) * 1000;
    (-CLIP_MS..=CLIP_MS).contains(&ms).then_some(ms)
}

impl Engine {
    fn date_parse_text(&self, text: &str, depth: usize) -> R<Option<i64>> {
        self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, text.len() as u64)?;
        Ok(parse_iso(text.as_bytes()).or_else(|| parse_gmt(text)))
    }

    pub(super) fn date_parse(&self, value: &V, depth: usize) -> R<V> {
        Ok(number(match value {
            V::Str(text) => self.date_parse_text(text, depth)?,
            _ => None,
        }))
    }

    pub(super) fn date_utc(&self, args: &[V], depth: usize) -> R<V> {
        self.date_components(args, depth).map(number)
    }

    fn date_components(&self, args: &[V], depth: usize) -> R<Option<i64>> {
        let mut parts = [f64::NAN, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0];
        for (part, arg) in parts.iter_mut().zip(args) {
            *part = self.builtin_number(arg, depth)?.trunc();
        }
        if (0.0..=99.0).contains(&parts[0]) { parts[0] += 1900.0; }
        Ok(normalize_components(parts))
    }

    pub(super) fn date_construct(&self, args: &[V], depth: usize) -> R<V> {
        self.step(0, depth)?;
        let ms = match args {
            [] => return Err(fault("unsupported", "Date construction requires explicit arguments", usize::MAX, false)),
            [V::Str(text)] => self.date_parse_text(text, depth)?,
            [V::Date(date)] => self.date_millis(*date),
            [V::Undefined] => None,
            [value] => clip(value.number()?),
            _ => self.date_components(args, depth)?,
        };
        let mut state = self.state.lock().unwrap();
        self.admit(&mut state, std::mem::size_of::<Date>())?;
        // Share the existing persisted allocation sequence (kept under its
        // legacy `function_ids` wire name). Dates do not refer to that heap.
        let id = state.function_ids.checked_add(1).and_then(NonZeroUsize::new)
            .ok_or_else(|| fault("limit", "Date identity overflow", usize::MAX, true))?;
        state.function_ids = id.get();
        Ok(V::Date(Date { id, ms }))
    }

    pub(super) fn date_millis(&self, date: Date) -> Option<i64> {
        self.state.lock().unwrap().date_updates.get(&date.id).copied().unwrap_or(date.ms)
    }

    pub(super) fn date_method(&self, date: Date, name: &str, args: &[V], depth: usize) -> R<V> {
        let current = self.date_millis(date);
        if let Some((offset, count)) = crate::members::date_setter(name) {
            let first = self.builtin_number(args.first().unwrap_or(&V::Undefined), depth)?;
            let ms = if name == "setTime" {
                clip(first)
            } else {
                let mut given = [first.trunc(), 0.0, 0.0, 0.0];
                let count = count.min(args.len().max(1));
                for (target, value) in given[1..count].iter_mut().zip(args.iter().skip(1)) {
                    *target = self.builtin_number(value, depth)?.trunc();
                }
                let time = match current {
                    Some(time) => time,
                    None if offset == 0 => 0,
                    None => return Ok(number(None)),
                };
                let (year, month, day) = civil_from_days(time.div_euclid(DAY_MS));
                let clock = time.rem_euclid(DAY_MS);
                let mut parts = [year, month - 1, day, clock / 3_600_000, clock / 60_000 % 60, clock / 1_000 % 60, clock % 1_000]
                    .map(|part| part as f64);
                parts[offset..offset + count].copy_from_slice(&given[..count]);
                normalize_components(parts)
            };
            let mut state = self.state.lock().unwrap();
            if !state.date_updates.contains_key(&date.id) { self.admit(&mut state, UPDATE_BYTES)?; }
            state.date_updates.insert(date.id, ms);
            return Ok(number(ms));
        }
        match name {
            "getTime" | "valueOf" => Ok(number(current)),
            "toUTCString" | "toGMTString" | "toDateString" | "toTimeString" => {
                let Some(ms) = current else { return self.string("Invalid Date".into()); };
                let days = ms.div_euclid(DAY_MS);
                let time = ms.rem_euclid(DAY_MS);
                let (year, month, day) = civil_from_days(days);
                self.reserve(64)?;
                let year = if year < 0 { format!("-{:04}", -year) } else { format!("{year:04}") };
                let weekday = DAYS[(days + 4).rem_euclid(7) as usize];
                let month = MONTHS[(month - 1) as usize];
                let (hour, minute, second) = (time / 3_600_000, time / 60_000 % 60, time / 1_000 % 60);
                self.string(match name {
                    "toDateString" => format!("{weekday} {month} {day:02} {year}"),
                    "toTimeString" => format!("{hour:02}:{minute:02}:{second:02} GMT+0000 (Coordinated Universal Time)"),
                    _ => format!("{weekday}, {day:02} {month} {year} {hour:02}:{minute:02}:{second:02} GMT"),
                })
            }
            "getUTCFullYear" | "getUTCMonth" | "getUTCDate" | "getUTCDay" | "getUTCHours"
            | "getUTCMinutes" | "getUTCSeconds" | "getUTCMilliseconds" | "getFullYear" | "getMonth" | "getDate"
            | "getDay" | "getHours" | "getMinutes" | "getSeconds" | "getMilliseconds" | "getTimezoneOffset" => Ok(number(current.map(|ms| {
                let days = ms.div_euclid(DAY_MS);
                let time = ms.rem_euclid(DAY_MS);
                match name {
                    "getUTCFullYear" | "getFullYear" => civil_from_days(days).0,
                    "getUTCMonth" | "getMonth" => civil_from_days(days).1 - 1,
                    "getUTCDate" | "getDate" => civil_from_days(days).2,
                    "getUTCDay" | "getDay" => (days + 4).rem_euclid(7), // The epoch was a Thursday.
                    "getUTCHours" | "getHours" => time / 3_600_000,
                    "getUTCMinutes" | "getMinutes" => time / 60_000 % 60,
                    "getUTCSeconds" | "getSeconds" => time / 1_000 % 60,
                    "getTimezoneOffset" => 0,
                    _ => time % 1_000,
                }
            }))),
            "toISOString" | "toJSON" | "toString" => match current {
                Some(ms) => self.string(iso_string(ms)),
                None if name == "toJSON" => Ok(V::Null),
                None if name == "toString" => self.string("Invalid Date".into()),
                None => Err(fault("range", "Invalid time value.", usize::MAX, false)),
            },
            _ => Err(fault("unsupported", "Unsupported Date method", usize::MAX, false)),
        }
    }
}

fn normalize_components(parts: [f64; 7]) -> Option<i64> {
    let [year, month, day, h, m, s, ms] = parts;
    if !parts.iter().all(|part| part.is_finite()) { return None; }
    let year = year + (month / 12.0).floor();
    // Match the reference's MakeDay guard before conversion to integers.
    if year.abs() > 400_000.0 { return None; }
    let first = days_from_civil(year as i64, month.rem_euclid(12.0) as i64 + 1, 1);
    let days = first as f64 + day - 1.0;
    let time = h * 3_600_000.0 + m * 60_000.0 + s * 1000.0 + ms;
    clip(days * DAY_MS as f64 + time)
}