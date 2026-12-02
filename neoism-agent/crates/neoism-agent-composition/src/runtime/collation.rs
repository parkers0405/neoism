use super::*;
use icu_collator::{
    options::{AlternateHandling, CaseLevel, CollatorOptions, Strength},
    preferences::{CollationCaseFirst, CollationNumericOrdering, CollationType},
    Collator, CollatorBorrowed, CollatorPreferences,
};
use icu_locale_core::Locale;
use std::{cmp::Ordering, sync::LazyLock};

impl Engine {
    pub(super) fn locale_compare(&self, text: &str, args: &[V], depth: usize) -> R<V> {
        const KEYS: [&str; 7] = ["usage", "localeMatcher", "collation", "numeric", "caseFirst", "sensitivity", "ignorePunctuation"];
        static ROOT: LazyLock<Option<CollatorBorrowed<'static>>> =
            LazyLock::new(|| Collator::try_new(Default::default(), CollatorOptions::default()).ok());
        let invalid = |kind, message| fault(kind, message, usize::MAX, false);
        const MAX_TEXT: usize = 16 * 1024;
        let other = args.first().unwrap_or(&V::Undefined);
        if text.len() > MAX_TEXT || matches!(other, V::Str(s) if s.len() > MAX_TEXT) {
            return Err(fault("limit", "localeCompare input exceeds 16 KiB", usize::MAX, true));
        }
        let other = self.text(other)?;
        if other.len() > MAX_TEXT {
            return Err(fault("limit", "localeCompare input exceeds 16 KiB", usize::MAX, true));
        }
        self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, (text.len() + other.len()) as u64)?;
        let (locales, settings) = (args.get(1).unwrap_or(&V::Undefined), args.get(2).unwrap_or(&V::Undefined));
        let order = if matches!((locales, settings), (V::Undefined, V::Undefined)) {
            ROOT.as_ref().map_or_else(|| text.encode_utf16().cmp(other.encode_utf16()), |c| c.compare(text, &other))
        } else {
            let mut locale = None;
            let parse = |value: &V| -> R<Locale> {
                let V::Str(tag) = value else { return Err(invalid("type", "localeCompare language tags must be strings")); };
                if tag.len() > 256 || tag.contains('_') {
                    return Err(invalid("range", "Invalid localeCompare language tag"));
                }
                self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, tag.len() as u64 + 1)?;
                Locale::try_from_str(tag).map_err(|_| invalid("range", "Invalid localeCompare language tag"))
            };
            match locales {
                V::Undefined => {},
                V::Str(_) => locale = Some(parse(locales)?),
                V::Array(id) => {
                    if self.state.lock().unwrap().arrays[*id].len() > 32 {
                        return Err(fault("limit", "localeCompare accepts at most 32 language tags", usize::MAX, true));
                    }
                    for tag in self.array_snapshot(*id)? { locale.get_or_insert(parse(&tag)?); }
                }
                _ => return Err(invalid("type", "localeCompare locales must be a string or native array")),
            }
            let locale = locale.unwrap_or(icu_locale_core::locale!("en-US"));
            let values = match settings {
                V::Undefined => KEYS.map(|_| V::Undefined),
                V::Object(id) => {
                    let mut state = self.state.lock().unwrap();
                    let bytes = KEYS.iter().filter_map(|key| state.objects[*id].get(*key))
                        .map(literal_spread::owned_clone_bytes).sum::<usize>();
                    self.admit(&mut state, bytes)?;
                    KEYS.map(|key| state.objects[*id].get(key).cloned().unwrap_or(V::Undefined))
                }
                _ => return Err(invalid("type", "localeCompare options must be a native record")),
            };
            let option = |index: usize, allowed: &[&str]| -> R<Option<String>> {
                match &values[index] {
                    V::Undefined => Ok(None),
                    value => {
                        if matches!(value, V::Str(s) if s.len() > 256) {
                            return Err(fault("range", format!("Invalid localeCompare {} option", KEYS[index]), usize::MAX, false));
                        }
                        let value = value.text()?;
                        if value.len() > 256 || (!allowed.is_empty() && !allowed.contains(&value.as_str())) {
                            Err(fault("range", format!("Invalid localeCompare {} option", KEYS[index]), usize::MAX, false))
                        } else { Ok(Some(value)) }
                    }
                }
            };
            let usage = option(0, &["sort", "search"])?;
            option(1, &["lookup", "best fit"])?;
            let mut prefs = CollatorPreferences::from(&locale);
            if let Some(name) = option(2, &[])? {
                if !name.split('-').all(|part| (3..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric())) {
                    return Err(invalid("range", "Invalid localeCompare collation option"));
                }
                if !matches!(name.as_str(), "search" | "standard") {
                    let named = format!("und-u-co-{name}");
                    if let Some(collation) = Locale::try_from_str(&named).ok().and_then(|locale| CollatorPreferences::from(&locale).collation_type) {
                        prefs.collation_type = Some(collation);
                    }
                }
            }
            if usage.as_deref() == Some("search") { prefs.collation_type = Some(CollationType::Search); }
            if !matches!(values[3], V::Undefined) {
                prefs.numeric_ordering = Some(if values[3].truthy() { CollationNumericOrdering::True } else { CollationNumericOrdering::False });
            }
            if let Some(case) = option(4, &["upper", "lower", "false"])? {
                prefs.case_first = Some(match case.as_str() {
                    "upper" => CollationCaseFirst::Upper,
                    "lower" => CollationCaseFirst::Lower,
                    _ => CollationCaseFirst::False,
                });
            }
            let mut options = CollatorOptions::default();
            options.strength = Some(match option(5, &["base", "accent", "case", "variant"])?.as_deref() {
                Some("base") => Strength::Primary,
                Some("accent") => Strength::Secondary,
                Some("case") => { options.case_level = Some(CaseLevel::On); Strength::Primary }
                _ => Strength::Tertiary,
            });
            if values[6].truthy() { options.alternate_handling = Some(AlternateHandling::Shifted); }
            Collator::try_new(prefs, options).ok().map_or_else(
                || text.encode_utf16().cmp(other.encode_utf16()), |c| c.compare(text, &other),
            )
        };
        Ok(V::Num(match order { Ordering::Less => -1.0, Ordering::Equal => 0.0, Ordering::Greater => 1.0 }))
    }
}