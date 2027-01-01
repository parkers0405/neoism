//! Decimal formatter adapted from PsychoScript 0.1.3 (see LICENSE-psychoscript).
//! Compiled ICU4X data only; no process locale, services or host Intl.
use super::{Engine, Fault, V, R, fault};
use icu_locale_core::Locale;
use fixed_decimal::{
    Decimal, RoundingIncrement, Sign, SignDisplay, SignedRoundingMode, UnsignedRoundingMode,
};
use icu_decimal::options::{DecimalFormatterOptions, GroupingStrategy};
use icu_decimal::{DecimalFormatter, DecimalFormatterPreferences};
use icu_locale_core::extensions::unicode::Value as KeywordValue;
use icu_locale_core::preferences::extensions::unicode::keywords::NumberingSystem;
use writeable::Writeable;

/// The options `Intl.NumberFormat` reads, in the reference's order (its `numberFormatOptions`); the digit options and
/// `roundingIncrement` convert with the number hint.
const NUMBER_OPTIONS: [&str; 21] = [
    "localeMatcher",
    "numberingSystem",
    "style",
    "currency",
    "currencyDisplay",
    "currencySign",
    "unit",
    "unitDisplay",
    "notation",
    "minimumIntegerDigits",
    "minimumFractionDigits",
    "maximumFractionDigits",
    "minimumSignificantDigits",
    "maximumSignificantDigits",
    "roundingIncrement",
    "roundingMode",
    "roundingPriority",
    "trailingZeroDisplay",
    "compactDisplay",
    "useGrouping",
    "signDisplay",
];

struct Request<'a> {
    method: &'static str,
    locale: Locale,
    engine: &'a Engine,
    depth: usize,
    options: Vec<V>,
}

fn range_error(message: String) -> Fault { fault("range", message, usize::MAX, false) }
fn type_error(message: String) -> Fault { fault("type", message, usize::MAX, false) }

impl Engine {
    pub(super) async fn locale_field(&self, record: &V, key: &str, depth: usize) -> R<V> {
        match self.own_getter(record, key)? {
            Some(getter) => self.call(getter, vec![record.clone()], depth + 1).await,
            None => self.class_member(record.clone(), key.into(), true),
        }
    }

    pub(super) async fn locale_args(&self, args: &[V], names: &[&str], boolean: Option<usize>, numeric: std::ops::RangeInclusive<usize>, depth: usize) -> R<(Vec<String>, Vec<V>)> {
        let locales = args.first().unwrap_or(&V::Undefined);
        let settings = args.get(1).unwrap_or(&V::Undefined);
        if matches!(locales, V::Null) || matches!(settings, V::Null) {
            return Err(type_error("Cannot convert undefined or null to object.".into()));
        }
        let mut tags = match locales {
            V::Undefined => vec![],
            V::Array(id) => self.array_snapshot(*id)?,
            V::Object(id) | V::GetterRecord(id) => {
                let mut tags = Vec::new();
                if let V::Num(n) = self.locale_field(locales, "length", depth).await? {
                    if n.trunc() > 10_000_000.0 { return Err(range_error("Invalid array length".into())); }
                    let len = n as usize;
                    self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, len as u64)?;
                    for i in 0..len {
                        let key = i.to_string();
                        let present = { let s = self.state.lock().unwrap(); super::prototype::owner(&s.prototypes, &s.objects, *id, &key).is_some() };
                        if present {
                            self.reserve(std::mem::size_of::<V>())?;
                            tags.push(self.locale_field(locales, &key, depth).await?);
                        }
                    }
                }
                tags
            }
            other => vec![other.clone()],
        };
        let mut options = Vec::with_capacity(names.len());
        for key in names {
            options.push(if matches!(settings, V::Object(_) | V::GetterRecord(_)) {
                self.locale_field(settings, key, depth).await?
            } else { V::Undefined });
        }
        // Read every property first, then convert tags and options, then validate.
        // A later getter can change what an earlier option's valueOf returns.
        for tag in &mut tags { *tag = self.locale_primitive(tag, false, depth).await?; }
        for (i, value) in options.iter_mut().enumerate() {
            *value = if Some(i) == boolean && !matches!(value, V::Undefined) { V::Bool(value.truthy()) }
                else { self.locale_primitive(value, numeric.contains(&i), depth).await? };
        }
        let tags = tags.iter().map(|v| self.locale_text(v, depth)).collect::<R<_>>()?;
        Ok((tags, options))
    }

    pub(super) async fn number_locale(&self, input: &V, args: &[V], depth: usize) -> R<V> {
        let (tags, options) = self.locale_args(args, &NUMBER_OPTIONS, None, 9..=14, depth).await?;
        let locale = selected_locale(&tags)?;
        let method = match input { V::Num(_) => "Number.prototype.toLocaleString", _ => "BigInt.prototype.toLocaleString" };
        let request = Request { method, locale, options, engine: self, depth };
        // Bound decimal scratch and localized glyphs before formatting. Binary64
        // needs at most 324 leading zeroes; use the actual bit length for BigInt.
        let digits = match input { V::BigInt(big) => (big.bits() / 3 + 2) as usize, _ => 326 } + 101;
        self.reserve(digits * 12)?;
        self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, digits as u64)?;
        self.string(format(input, &request)?)
    }

    pub(super) fn locale_text(&self, value: &V, depth: usize) -> R<String> {
        if let V::Str(s) = value {
            self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, 1 + s.len() as u64)?;
        }
        if matches!(value, V::IteratorSymbol | V::AsyncIteratorSymbol) { return Err(type_error("Cannot convert a symbol to a string".into())); }
        self.text(value)
    }

    pub(super) async fn locale_primitive(&self, value: &V, numeric: bool, depth: usize) -> R<V> {
        match value {
            V::Array(_) => self.method(value.clone(), "toString", vec![], depth + 1).await,
            V::Object(_) | V::GetterRecord(_) => {
                for key in if numeric { ["valueOf", "toString"] } else { ["toString", "valueOf"] } {
                    match self.locale_field(value, key, depth).await? {
                        V::Undefined if key == "toString" => return self.string("[object Object]".into()),
                        callback @ (V::Function(..) | V::Method(..)) => {
                            let converted = self.call(callback, vec![], depth + 1).await?;
                            if matches!(converted, V::Null | V::Undefined | V::Bool(_) | V::Num(_) | V::BigInt(_) | V::Str(_) | V::Str16(_) | V::IteratorSymbol | V::AsyncIteratorSymbol) { return Ok(converted); }
                        }
                        _ => (),
                    }
                }
                Err(type_error("Cannot convert object to primitive value".into()))
            }
            _ => Ok(value.clone()),
        }
    }
}

pub(super) fn selected_locale(tags: &[String]) -> R<Locale> {
    let mut locale = None;
    for tag in tags {
        locale.get_or_insert(Locale::try_from_str(tag).map_err(|_| range_error(format!("invalid language tag: {tag}")))?);
    }
    Ok(locale.unwrap_or(icu_locale_core::locale!("en-US")))
}

impl Request<'_> {
    fn get(&self, name: &str) -> Option<&V> {
        let at = NUMBER_OPTIONS.iter().position(|n| *n == name)?;
        self.options.get(at).filter(|v| !matches!(v, V::Undefined))
    }

    /// GetOption for a string: one of `allowed`, or the host's RangeError `message`.
    fn string(
        &self,
        name: &str,
        allowed: &[&str],
        message: &str,
    ) -> R<Option<String>> {
        let Some(value) = self.get(name) else {
            return Ok(None);
        };
        let text = self.engine.locale_text(value, self.depth)?;
        if !allowed.is_empty() && !allowed.contains(&text.as_str()) {
            return Err(range_error(message.into()));
        }
        Ok(Some(text))
    }

    /// GetNumberOption / DefaultNumberOption: an integer in `min..=max`, or the host's RangeError.
    fn number(&self, name: &str, min: f64, max: f64) -> R<Option<f64>> {
        let Some(value) = self.get(name) else {
            return Ok(None);
        };
        if matches!(value, V::BigInt(_)) { return Err(type_error("Conversion from 'BigInt' to 'number' is not allowed.".into())); }
        if matches!(value, V::IteratorSymbol | V::AsyncIteratorSymbol) { return Err(type_error("Cannot convert a symbol to a number".into())); }
        let n = self.engine.builtin_number(value, self.depth)?;
        if n.is_nan() || n < min || n > max {
            return Err(range_error(format!("{name} is out of range")));
        }
        Ok(Some(n.floor()))
    }
}

/// How the digits are rounded (the spec's `[[RoundingType]]`).
#[derive(Clone, Copy, PartialEq)]
enum RoundingType {
    Fraction,
    Significant,
    MorePrecision,
    LessPrecision,
}

/// The resolved digit, rounding, grouping and sign options.
struct Resolved {
    min_integer: i16,
    min_fraction: i16,
    max_fraction: i16,
    min_significant: i16,
    max_significant: i16,
    rounding: RoundingType,
    increment: u16,
    mode: SignedRoundingMode,
    strip_if_integer: bool,
    grouping: GroupingStrategy,
    sign: SignDisplay,
    numbering_system: Option<String>,
}

const STYLES: [&str; 4] = ["decimal", "percent", "currency", "unit"];
const ROUNDING_MODES: [&str; 9] = [
    "ceil",
    "floor",
    "expand",
    "trunc",
    "halfCeil",
    "halfFloor",
    "halfExpand",
    "halfTrunc",
    "halfEven",
];
const INCREMENTS: [u16; 15] = [
    1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1000, 2000, 2500, 5000,
];

/// Formats `input` for the resolved locale and options.
fn format(input: &V, request: &Request) -> R<String> {
    let resolved = resolve(request)?;
    let mut prefs = DecimalFormatterPreferences::from(&request.locale);
    // The option wins over the locale's `-u-nu-`; one with no data falls back to the locale's own.
    if let Some(nu) = resolved
        .numbering_system
        .as_deref()
        .and_then(|nu| KeywordValue::try_from_str(nu).ok())
        .and_then(|value| NumberingSystem::try_from(&value).ok())
    {
        prefs.numbering_system = Some(nu);
    }
    let formatter =
        DecimalFormatter::try_new(prefs, DecimalFormatterOptions::from(resolved.grouping))
            .or_else(|_| DecimalFormatter::try_new(Default::default(), Default::default()))
            .map_err(|_| range_error("Internal error: no number formatting data".into()))?;
    let number = match input {
        V::Num(x) if x.is_nan() => {
            return Ok(symbol(&formatter, "NaN", nan_sign(&resolved)));
        }
        V::Num(x) if x.is_infinite() => {
            let mut one = Decimal::from(1);
            if *x < 0.0 {
                one.set_sign(Sign::Negative);
            }
            one.apply_sign_display(resolved.sign);
            return Ok(symbol(&formatter, "∞", one.sign));
        }
        // Rust writes a finite double as its shortest round-trip decimal, without an exponent.
        V::Num(x) => format!("{x}"),
        V::BigInt(big) => request.engine.bigint_text(big, 10)?,
        _ => unreachable!("numeric receiver"),
    };
    let Ok(mut decimal) = Decimal::try_from_str(&number) else {
        return Ok(number);
    };
    round(&mut decimal, &resolved);
    if resolved.strip_if_integer {
        decimal.absolute.trim_end_if_integer();
    }
    decimal.absolute.pad_start(resolved.min_integer);
    decimal.apply_sign_display(resolved.sign);
    Ok(formatter.format(&decimal).write_to_string().into_owned())
}

/// The sign a NaN shows: only `always` gives it one, a plus.
fn nan_sign(resolved: &Resolved) -> Sign {
    match resolved.sign {
        SignDisplay::Always => Sign::Positive,
        _ => Sign::None,
    }
}

/// `text` (NaN or infinity) in the locale's sign pattern: its signed `1` with the digit replaced.
fn symbol(formatter: &DecimalFormatter, text: &str, sign: Sign) -> String {
    let one = formatter
        .format(&Decimal::from(1))
        .write_to_string()
        .into_owned();
    let signed = formatter
        .format(&Decimal::from(1).with_sign(sign))
        .write_to_string()
        .into_owned();
    match signed.rfind(&one) {
        Some(at) => format!("{}{text}{}", &signed[..at], &signed[at + one.len()..]),
        None => text.to_owned(),
    }
}

/// Rounds `decimal` as `FormatNumericToString` does: to fraction digits, significant digits, or whichever of the two
/// is more or less precise.
fn round(decimal: &mut Decimal, resolved: &Resolved) {
    match resolved.rounding {
        RoundingType::Fraction => {
            *decimal = round_fraction(decimal.clone(), resolved);
        }
        RoundingType::Significant => {
            *decimal = round_significant(decimal.clone(), resolved).0;
        }
        RoundingType::MorePrecision | RoundingType::LessPrecision => {
            let (significant, magnitude) = round_significant(decimal.clone(), resolved);
            let fraction = round_fraction(decimal.clone(), resolved);
            let significant_first = magnitude <= -resolved.max_fraction;
            *decimal = if significant_first == (resolved.rounding == RoundingType::MorePrecision) {
                significant
            } else {
                fraction
            };
        }
    }
}

/// ToRawFixed: rounded to `max_fraction` digits by the increment, then at least `min_fraction`.
fn round_fraction(mut decimal: Decimal, resolved: &Resolved) -> Decimal {
    // An increment is 1, 2, 5 or 25 at a power of ten.
    let n = resolved.increment;
    let (base, shift) = match n.is_multiple_of(25) && matches!(n / 25, 1 | 10 | 100) {
        true => (25, (n / 25).ilog10() as i16),
        false => (n / 10u16.pow(n.ilog10()), n.ilog10() as i16),
    };
    let step = match base {
        2 => RoundingIncrement::MultiplesOf2,
        5 => RoundingIncrement::MultiplesOf5,
        25 => RoundingIncrement::MultiplesOf25,
        _ => RoundingIncrement::MultiplesOf1,
    };
    decimal.round_with_mode_and_increment(-resolved.max_fraction + shift, resolved.mode, step);
    decimal.absolute.trim_end();
    decimal.absolute.pad_end(-resolved.min_fraction);
    decimal
}

/// ToRawPrecision: rounded to `max_significant` digits, then at least `min_significant`; with the rounding's
/// magnitude, the position of its last digit.
fn round_significant(mut decimal: Decimal, resolved: &Resolved) -> (Decimal, i16) {
    let start = decimal.absolute.nonzero_magnitude_start();
    decimal.round_with_mode(start - resolved.max_significant + 1, resolved.mode);
    let start = decimal.absolute.nonzero_magnitude_start();
    decimal.absolute.trim_end();
    decimal
        .absolute
        .pad_end(start - resolved.min_significant + 1);
    (decimal, start - resolved.max_significant + 1)
}

/// Resolves the options in `Intl.NumberFormat`'s order, failing as the host does, then refuses what is not
/// formatted here.
fn resolve(request: &Request) -> R<Resolved> {
    request.string(
        "localeMatcher",
        &["lookup", "best fit"],
        "localeMatcher must be either \"lookup\" or \"best fit\"",
    )?;
    let numbering_system = request.string("numberingSystem", &[], "")?;
    if numbering_system.as_ref().is_some_and(|nu| !well_formed_type(nu))
    {
        return Err(range_error(
            "numberingSystem is not a well-formed numbering system value".into(),
        ));
    }
    let style = request
        .string(
            "style",
            &STYLES,
            "style must be either \"decimal\", \"percent\", \"currency\", or \"unit\"",
        )?
        .unwrap_or_else(|| "decimal".into());
    let currency = request.string("currency", &[], "")?;
    if currency.as_ref().is_some_and(|code| !(code.len() == 3 && code.bytes().all(|b| b.is_ascii_alphabetic())))
    {
        return Err(range_error(
            "currency is not a well-formed currency code".into(),
        ));
    }
    request.string(
        "currencyDisplay",
        &["code", "symbol", "narrowSymbol", "name"],
        "currencyDisplay must be either \"code\", \"symbol\", or \"name\"",
    )?;
    request.string(
        "currencySign",
        &["standard", "accounting"],
        "currencySign must be either \"standard\" or \"accounting\"",
    )?;
    let unit = request.string("unit", &[], "")?;
    if unit.as_ref().is_some_and(|unit| !well_formed_unit(unit))
    {
        return Err(range_error(
            "unit is not a well-formed unit identifier".into(),
        ));
    }
    request.string(
        "unitDisplay",
        &["short", "narrow", "long"],
        "unitDisplay must be either \"short\", \"narrow\", or \"long\"",
    )?;
    if style == "currency" && currency.is_none() {
        return Err(type_error("currency must be a string".into()));
    }
    if style == "unit" && unit.is_none() {
        return Err(type_error("unit must be a string".into()));
    }
    let notation = request
        .string(
            "notation",
            &["standard", "scientific", "engineering", "compact"],
            "notation must be either \"standard\", \"scientific\", \"engineering\", or \"compact\"",
        )?
        .unwrap_or_else(|| "standard".into());

    // SetNumberFormatDigitOptions, with the decimal style's defaults (0 and 3 fraction digits).
    let min_integer = request
        .number("minimumIntegerDigits", 1.0, 21.0)?
        .unwrap_or(1.0) as i16;
    let has = |name: &str| request.get(name).is_some();
    let increment = request
        .number("roundingIncrement", 1.0, 5000.0)?
        .unwrap_or(1.0) as u16;
    if !INCREMENTS.contains(&increment) {
        return Err(range_error(
            "roundingIncrement must be one of 1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1000, 2000, 2500, 5000"
                .into(),
        ));
    }
    let mode = request
        .string(
            "roundingMode",
            &ROUNDING_MODES,
            "roundingMode must be either \"ceil\", \"floor\", \"expand\", \"trunc\", \"halfCeil\", \"halfFloor\", \"halfExpand\", \"halfTrunc\", or \"halfEven\"",
        )?
        .unwrap_or_else(|| "halfExpand".into());
    let priority = request
        .string(
            "roundingPriority",
            &["auto", "morePrecision", "lessPrecision"],
            "roundingPriority must be either \"auto\", \"morePrecision\", or \"lessPrecision\"",
        )?
        .unwrap_or_else(|| "auto".into());
    let trailing = request.string(
        "trailingZeroDisplay",
        &["auto", "stripIfInteger"],
        "trailingZeroDisplay must be either \"auto\" or \"stripIfInteger\"",
    )?;
    let (min_default, max_default) = if increment != 1 { (0, 0) } else { (0, 3) };
    let has_significant = has("minimumSignificantDigits") || has("maximumSignificantDigits");
    let has_fraction = has("minimumFractionDigits") || has("maximumFractionDigits");
    let need_significant = priority != "auto" || has_significant;
    let need_fraction = priority != "auto" || !has_significant;
    let (mut min_significant, mut max_significant) = (1, 21);
    if need_significant && has_significant {
        let min = request
            .number("minimumSignificantDigits", 1.0, 21.0)?
            .unwrap_or(1.0);
        let max = request
            .number("maximumSignificantDigits", min, 21.0)?
            .unwrap_or(21.0);
        (min_significant, max_significant) = (min as i16, max as i16);
    }
    let (mut min_fraction, mut max_fraction) = (min_default, max_default);
    if need_fraction && has_fraction {
        let min = request.number("minimumFractionDigits", 0.0, 100.0)?;
        let max = request.number("maximumFractionDigits", 0.0, 100.0)?;
        (min_fraction, max_fraction) = match (min, max) {
            (None, Some(max)) => ((min_default as f64).min(max) as i16, max as i16),
            (Some(min), None) => (min as i16, (max_default as f64).max(min) as i16),
            (Some(min), Some(max)) if min > max => {
                return Err(range_error(
                    "Computed minimumFractionDigits is larger than maximumFractionDigits".into(),
                ));
            }
            (Some(min), Some(max)) => (min as i16, max as i16),
            (None, None) => (min_default, max_default),
        };
    }
    let rounding = match priority.as_str() {
        "morePrecision" => RoundingType::MorePrecision,
        "lessPrecision" => RoundingType::LessPrecision,
        _ if has_significant => RoundingType::Significant,
        _ => RoundingType::Fraction,
    };
    if increment != 1 {
        if rounding != RoundingType::Fraction {
            return Err(type_error(
                "rounding type is not fraction-digits while roundingIncrement is specified".into(),
            ));
        }
        if max_fraction != min_fraction {
            return Err(range_error(
                "maximumFractionDigits and minimumFractionDigits are different while roundingIncrement is specified"
                    .into(),
            ));
        }
    }
    request.string(
        "compactDisplay",
        &["short", "long"],
        "compactDisplay must be either \"short\" or \"long\"",
    )?;
    let grouping = match request.get("useGrouping") {
        None => GroupingStrategy::Auto,
        Some(V::Bool(true)) => GroupingStrategy::Always,
        Some(value) if !value.truthy() => GroupingStrategy::Never,
        Some(value) => match request.engine.locale_text(value, request.depth)?.as_str() {
            "true" | "false" | "auto" => GroupingStrategy::Auto,
            "always" => GroupingStrategy::Always,
            "min2" => GroupingStrategy::Min2,
            _ => {
                return Err(range_error(
                    "useGrouping must be either true, false, \"min2\", \"auto\", or \"always\""
                        .into(),
                ));
            }
        },
    };
    let sign = match request
        .string(
            "signDisplay",
            &["auto", "never", "always", "exceptZero", "negative"],
            "signDisplay must be either \"auto\", \"never\", \"always\", \"exceptZero\", or \"negative\"",
        )?
        .as_deref()
    {
        Some("never") => SignDisplay::Never,
        Some("always") => SignDisplay::Always,
        Some("exceptZero") => SignDisplay::ExceptZero,
        Some("negative") => SignDisplay::Negative,
        _ => SignDisplay::Auto,
    };

    // Valid, but not formatted here: say so, rather than format it as something else.
    if style != "decimal" {
        return Err(range_error(format!(
            "{}: style \"{style}\" is not supported in the Rust implementation, only \"decimal\"; format the number yourself, e.g. with toFixed",
            request.method
        )));
    }
    if notation != "standard" {
        return Err(range_error(format!(
            "{}: notation \"{notation}\" is not supported in the Rust implementation, only \"standard\"",
            request.method
        )));
    }
    Ok(Resolved {
        min_integer,
        min_fraction,
        max_fraction,
        min_significant,
        max_significant,
        rounding,
        increment,
        mode: rounding_mode(&mode),
        strip_if_integer: trailing.as_deref() == Some("stripIfInteger"),
        grouping,
        sign,
        numbering_system,
    })
}

fn rounding_mode(name: &str) -> SignedRoundingMode {
    use UnsignedRoundingMode as U;
    match name {
        "ceil" => SignedRoundingMode::Ceil,
        "floor" => SignedRoundingMode::Floor,
        "expand" => SignedRoundingMode::Unsigned(U::Expand),
        "trunc" => SignedRoundingMode::Unsigned(U::Trunc),
        "halfCeil" => SignedRoundingMode::HalfCeil,
        "halfFloor" => SignedRoundingMode::HalfFloor,
        "halfTrunc" => SignedRoundingMode::Unsigned(U::HalfTrunc),
        "halfEven" => SignedRoundingMode::Unsigned(U::HalfEven),
        _ => SignedRoundingMode::Unsigned(U::HalfExpand),
    }
}

/// A Unicode locale `type`: subtags of 3 to 8 letters or digits, joined by `-`.
fn well_formed_type(value: &str) -> bool {
    value
        .split('-')
        .all(|s| (3..=8).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// IsWellFormedUnitIdentifier: a sanctioned unit, or two joined by `-per-`.
fn well_formed_unit(unit: &str) -> bool {
    const SANCTIONED: [&str; 45] = [
        "acre",
        "bit",
        "byte",
        "celsius",
        "centimeter",
        "day",
        "degree",
        "fahrenheit",
        "fluid-ounce",
        "foot",
        "gallon",
        "gigabit",
        "gigabyte",
        "gram",
        "hectare",
        "hour",
        "inch",
        "kilobit",
        "kilobyte",
        "kilogram",
        "kilometer",
        "liter",
        "megabit",
        "megabyte",
        "meter",
        "microsecond",
        "mile",
        "mile-scandinavian",
        "milliliter",
        "millimeter",
        "millisecond",
        "minute",
        "month",
        "nanosecond",
        "ounce",
        "percent",
        "petabyte",
        "pound",
        "second",
        "stone",
        "terabit",
        "terabyte",
        "week",
        "yard",
        "year",
    ];
    if SANCTIONED.contains(&unit) {
        return true;
    }
    match unit.split_once("-per-") {
        Some((a, b)) => SANCTIONED.contains(&a) && SANCTIONED.contains(&b),
        None => false,
    }
}