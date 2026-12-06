//! A checkpointable RegExp subset. Oxc parses ECMAScript syntax; a whitelist
//! translates regular terms to PikeVM; straight-line assertions/references use
//! an owned deterministic sequence matcher. Neither path backtracks.
use super::*;
use oxc_allocator::Allocator;
use oxc_regular_expression::{ast, LiteralParser, Options};
use regex_automata::{nfa::thompson::{pikevm::PikeVM, Config, WhichCaptures}, util::syntax, Anchored, Input};
mod sequence;
use sequence::{Matcher, Groups};
use std::collections::BTreeSet;
use std::fmt::Write;

const MAX_PATTERN: usize = 512;
const MAX_INPUT: usize = 16 * 1024;
const MAX_GROUP_OPENS: usize = 32;
const MAX_CAPTURES: usize = 16;
const MAX_REPEAT: u64 = 64;
const MAX_TRANSLATED: usize = 16 * 1024;
const MAX_EXPANDED_TERMS: usize = 2048;
const MAX_NFA: usize = 32 * 1024;
const MAX_WORK: usize = 1_000_000;
const COMPILE_BYTES: usize = 256 * 1024;
const INDEX_VIEW_BYTES: usize = 128;
const COMPILE_FUEL: u64 = 512;
const JS_SPACE: &str = r"\x09-\x0D\x20\xA0\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}";

#[derive(Debug, Serialize, Deserialize)]
struct Spec {
    source: Arc<String>,
    flags: Arc<String>,
}

#[derive(Serialize, Deserialize)]
struct MatchData {
    index: usize,
    input: Arc<String>,
    #[serde(default)]
    unit_spans: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    groups: BTreeMap<String, Option<(usize, usize)>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    indices: Option<Vec<Option<(usize, usize)>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    index_view: Option<usize>,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Heap {
    specs: Vec<Arc<Spec>>,
    matches: BTreeMap<usize, MatchData>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    last_indices: BTreeMap<usize, u64>,
}

impl Heap {
    pub(super) fn clone_handle(state: &mut State, engine: &Engine, id: usize) -> R<V> {
        engine.admit(state, COMPILE_BYTES)?;
        let spec = state.regex.specs[id].clone();
        let copy = state.regex.specs.len();
        state.regex.specs.push(spec); // Immutable pattern; new lastIndex defaults to zero.
        Ok(V::RegExp(copy))
    }
    pub(super) fn contains(&self, id: usize) -> bool {
        id < self.specs.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.specs.is_empty() && self.matches.is_empty()
    }

    pub(super) fn valid(&self, allocated: usize, arrays: usize) -> bool {
        self.matches.values().fold(self.specs.len().saturating_mul(COMPILE_BYTES), |bytes, data| {
            bytes.saturating_add(if data.index_view.is_some() { INDEX_VIEW_BYTES } else { COMPILE_BYTES })
        }) <= allocated
            && self.specs.iter().all(|spec| check_source(&spec.source, &spec.flags).is_ok())
            && self.last_indices.iter().all(|(&id, &bits)| self.contains(id) && bits != 0)
            && self.matches.iter().all(|(id, data)| {
                if data.input.len() > MAX_INPUT { return false; }
                let units = data.input.encode_utf16().count();
                let boundary = |p| if data.unit_spans { p <= units } else { data.input.is_char_boundary(p) };
                *id < arrays && data.index <= units
                    && data.groups.len() <= MAX_CAPTURES && data.groups.iter().all(|(name, span)| {
                        !name.is_empty() && name.len() <= MAX_PATTERN && !blocked(name)
                            && span.is_none_or(|(start, end)| start <= end
                                && boundary(start) && boundary(end))
                    }) && data.indices.as_ref().is_none_or(|indices| {
                        !indices.is_empty() && indices.len() <= MAX_CAPTURES + 1
                            && indices[0].is_some_and(|(start, _)| boundary(start)
                                && (if data.unit_spans { start } else { data.input[..start].encode_utf16().count() }) == data.index)
                            && indices.iter().flatten().all(|&(start, end)| start <= end
                                && boundary(start) && boundary(end))
                    }) && data.index_view.is_none_or(|parent| {
                        parent < *id && !data.unit_spans && data.indices.is_none() && data.groups.is_empty() && data.input.is_empty()
                            && data.index == 0 && self.matches.get(&parent).is_some_and(|m| m.indices.is_some() && m.index_view.is_none() && !m.groups.is_empty())
                    })
            })
    }
}

pub(super) fn is_match_property(key: &str) -> bool {
    matches!(key, "index" | "input" | "groups" | "indices")
}

fn error(kind: &'static str, message: &'static str) -> Fault {
    fault(kind, message, usize::MAX, kind == "limit")
}

fn unsupported() -> Fault {
    error("unsupported", "RegExp pattern is outside the bounded syntax subset")
}

struct GlobalScan {
    next: usize,
    factor: usize,
    work: usize,
    anchored: Anchored,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MatchCursor {
    spec: usize,
    input: Arc<String>,
    work: usize,
}

impl MatchCursor {
    pub(super) fn retained_bytes(&self) -> usize { 128 + self.input.len() }

    pub(super) fn valid(&self, heap: Option<&Heap>, position: Option<usize>) -> bool {
        self.input.len() <= MAX_INPUT && self.work <= MAX_WORK
            && position.is_none_or(|p| p == self.input.len() + 1 || self.input.is_char_boundary(p))
            && heap.and_then(|h| h.specs.get(self.spec)).is_some_and(|s| s.flags.contains('g'))
    }
}

impl GlobalScan {
    fn new(re: &Matcher, sticky: bool) -> Self {
        Self { next: 0, work: 0,
            factor: re.factor(),
            anchored: if sticky { Anchored::Yes } else { Anchored::No } }
    }

    fn input<'a>(&mut self, engine: &Engine, text: &'a str, depth: usize) -> R<Option<Input<'a>>> {
        if self.next > text.len() { return Ok(None); }
        engine.step(0, depth)?;
        let next_work = (text.len() - self.next + 1).saturating_mul(self.factor);
        self.work = self.work.saturating_add(next_work);
        if self.work > MAX_WORK { return Err(error("limit", "RegExp global scan work limit exceeded")); }
        if self.next != 0 {
            engine.charge_steps(&mut engine.state.lock().unwrap(), 0, depth, (next_work as u64).div_ceil(64))?;
        }
        Ok(Some(Input::new(text).span(self.next..text.len()).anchored(self.anchored)))
    }

    fn advance(&mut self, text: &str, start: usize, end: usize) {
        self.next = if start != end { end } else { end + text[end..].chars().next().map_or(1, char::len_utf8) };
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplacementMatch {
    start: usize,
    end: usize,
    offset: usize,
    captures: Vec<Option<(usize, usize)>>,
}

// Match before entering script, just like PsychoScript. Callback writes to
// lastIndex (or reentrant calls on the same RegExp) cannot change this plan.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Replacement {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    regex: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    literal: Option<(String, bool)>,
    input: Arc<String>,
    pub(super) callback: V,
    names: BTreeMap<String, usize>,
    matches: Vec<ReplacementMatch>,
    next: usize,
    pending: bool,
    output: String,
}

impl Replacement {
    fn match_bytes(count: usize) -> usize {
        2 * std::mem::size_of::<ReplacementMatch>() + count * std::mem::size_of::<Option<(usize, usize)>>()
    }

    pub(super) fn valid(&self, heap: Option<&Heap>, allocated: usize, steps: u64, in_flight: bool) -> bool {
        if self.input.len() > MAX_INPUT || self.matches.len() > self.input.len() + 1 { return false; }
        let Some(first) = self.matches.first() else { return false; };
        let count = first.captures.len();
        let (global, sticky, unicode, extra) = match (self.regex, &self.literal) {
            (Some(id), None) => {
                let Some(spec) = heap.and_then(|heap| heap.specs.get(id)) else { return false; };
                (spec.flags.contains('g'), spec.flags.contains('y'), spec.flags.contains(['u','v']), 0)
            }
            (None, Some((needle, all))) if count == 0 && self.names.is_empty() && needle.len() <= self.input.len() => {
                let spans = self.input.match_indices(needle.as_str()).take(if *all { usize::MAX } else { 1 });
                if !spans.map(|(start, text)| (start, start + text.len())).eq(self.matches.iter().map(|m| (m.start, m.end))) { return false; }
                (*all, false, true, needle.len())
            }
            _ => return false,
        };
        let len = self.input.len();
        if count > MAX_CAPTURES || self.names.len() > count
            || (!global && self.matches.len() != 1)
            || self.matches.len() as u64 > steps
            || self.next >= self.matches.len() || self.pending != in_flight
            || (self.next == 0 && !self.output.is_empty())
            || (!unicode && self.input.chars().any(|ch| ch.len_utf16() > 1))
            || 128usize.saturating_add(len)
                .saturating_add(extra)
                .saturating_add(self.matches.len() * Self::match_bytes(count))
                .saturating_add(self.output.len().saturating_mul(2)) > allocated
        {
            return false;
        }
        let mut named = BTreeSet::new();
        if !self.names.iter().all(|(name, &index)| !name.is_empty() && name.len() <= MAX_PATTERN
            && !blocked(name) && (1..=count).contains(&index) && named.insert(index))
        {
            return false;
        }
        let mut next_start = 0;
        let (mut previous, mut offset) = (0, 0);
        self.matches.iter().all(|m| {
            if m.start < next_start || (global && sticky && m.start != next_start) || m.start > m.end
                || !self.input.is_char_boundary(m.start) || !self.input.is_char_boundary(m.end)
                || m.captures.len() != count || !m.captures.iter().flatten().all(|&(start, end)| {
                    start <= end
                        && self.input.is_char_boundary(start) && self.input.is_char_boundary(end)
                })
            {
                return false;
            }
            next_start = if m.start == m.end { m.end + self.input[m.end..].chars().next().map_or(1, char::len_utf8) } else { m.end };
            offset += self.input[previous..m.start].encode_utf16().count();
            previous = m.start;
            m.offset == offset
        })
    }

    pub(super) fn next_args(&mut self, engine: &Engine) -> R<Vec<V>> {
        let m = &self.matches[self.next];
        let count = m.captures.len() + 3 + usize::from(!self.names.is_empty());
        engine.reserve(count * std::mem::size_of::<V>())?;
        let mut args = Vec::with_capacity(count);
        let capture = |start, end| primitive_slice(engine, &self.input, start, end);
        args.push(capture(m.start, m.end)?);
        for span in &m.captures {
            args.push(match *span {
                Some((start, end)) => capture(start, end)?,
                None => V::Undefined,
            });
        }
        args.push(V::Num(m.offset as f64));
        args.push(V::Str(self.input.clone()));
        if !self.names.is_empty() {
            let mut groups = BTreeMap::new();
            for (name, &index) in &self.names {
                engine.reserve(64 + name.len())?;
                groups.insert(name.clone(), args[index].clone());
            }
            args.push(engine.object(groups)?);
        }
        self.pending = true;
        Ok(args)
    }

    pub(super) fn accept(&mut self, engine: &Engine, value: V, depth: usize) -> R<Option<V>> {
        let replacement = engine.text(&value)?;
        let m = &self.matches[self.next];
        let tail = self.next.checked_sub(1).map_or(0, |prev| self.matches[prev].end);
        let gap = &self.input[tail..m.start];
        let suffix = if self.next + 1 == self.matches.len() { &self.input[m.end..] } else { "" };
        let bytes = gap.len().saturating_add(replacement.len()).saturating_add(suffix.len());
        engine.charge_steps(&mut engine.state.lock().unwrap(), 0, depth, bytes as u64)?;
        engine.reserve(bytes.saturating_mul(2))?;
        self.output.push_str(gap);
        self.output.push_str(&replacement);
        self.output.push_str(suffix);
        self.pending = false;
        self.next += 1;
        if self.next == self.matches.len() {
            engine.string(std::mem::take(&mut self.output)).map(Some)
        } else {
            Ok(None)
        }
    }
}

fn primitive_slice(engine: &Engine, input: &str, start: usize, end: usize) -> R<V> {
    engine.reserve(end - start + 32)?;
    Ok(V::Str(Arc::new(input[start..end].to_owned())))
}

pub(super) fn replacement_callable(value: &V) -> bool {
    matches!(value, V::Function(..) | V::Builtin(_) | V::Method(..) | V::Tool(_) | V::Resolver { .. })
}

fn check_source(source: &str, flags: &str) -> R<()> {
    if flags.len() > 8 { return Err(error("syntax", "Invalid RegExp flags")); }
    if source.len() > MAX_PATTERN || source.bytes().filter(|byte| *byte == b'(').count() > MAX_GROUP_OPENS || flags.contains('v') && source.bytes().filter(|&b| b == b'[').count() > 32 {
        return Err(error("limit", "RegExp pattern size or nesting limit exceeded"));
    }
    let mut seen = 0u8;
    for flag in flags.bytes() {
        let bit = match flag {
            b'i' => 1, b'm' => 2, b's' => 4, b'u' => 8,
            b'd' => 16,
            b'y' => 32,
            b'g' => 64,
            b'v' => 128,
            _ => return Err(error("syntax", "Invalid RegExp flag")),
        };
        if seen & bit != 0 {
            return Err(error("syntax", "Duplicate RegExp flag"));
        }
        seen |= bit;
    }
    if seen & 136 == 136 { return Err(error("syntax", "RegExp flags u and v are mutually exclusive")); }
    Ok(())
}

struct Translation {
    text: String,
    captures: usize,
    names: BTreeMap<String, usize>,
    repeated_capture: bool,
    expanded_terms: usize,
    active: ast::Modifier,
    required: ast::Modifier,
}

impl Translation {
    fn disjunction(&mut self, node: &ast::Disjunction<'_>, repeating: bool, expansion: usize) -> R<()> {
        for (i, alternative) in node.body.iter().enumerate() {
            if i != 0 { self.text.push('|'); }
            for term in &alternative.body {
                self.term(term, repeating, expansion)?;
            }
        }
        Ok(())
    }

    fn character(&mut self, value: u32) -> R<()> {
        if char::from_u32(value).is_none() || (self.active.contains(ast::Modifier::I) && value > 127) {
            return Err(unsupported());
        }
        write!(&mut self.text, "\\u{{{value:X}}}").expect("writing to String");
        Ok(())
    }

    fn shorthand(&mut self, kind: ast::CharacterClassEscapeKind) {
        use ast::CharacterClassEscapeKind::*;
        let (negative, body) = match kind {
            D => (false, "0-9"), NegativeD => (true, "0-9"),
            W => (false, "A-Za-z0-9_"), NegativeW => (true, "A-Za-z0-9_"),
            S => (false, JS_SPACE), NegativeS => (true, JS_SPACE),
        };
        self.text.push('[');
        if negative { self.text.push('^'); }
        self.text.push_str(body);
        self.text.push(']');
    }

    fn term(&mut self, node: &ast::Term<'_>, repeating: bool, expansion: usize) -> R<()> {
        use ast::{BoundaryAssertionKind::*, Term::*};
        if self.text.len() > MAX_TRANSLATED {
            return Err(error("limit", "RegExp translated pattern size limit exceeded"));
        }
        self.expanded_terms = self.expanded_terms.saturating_add(expansion);
        if self.expanded_terms > MAX_EXPANDED_TERMS {
            return Err(error("limit", "RegExp pattern expansion limit exceeded"));
        }
        match node {
            BoundaryAssertion(assertion) => self.text.push_str(match assertion.kind {
                Start => "^", End => "$", Boundary => r"(?-u:\b)", NegativeBoundary => r"(?-u:\B)",
            }),
            Character(c) => self.character(c.value)?,
            Dot(_) => self.text.push_str(if self.active.contains(ast::Modifier::S) {
                "(?s:.)"
            } else {
                r"[^\r\n\u{2028}\u{2029}]"
            }),
            CharacterClassEscape(class) => self.shorthand(class.kind),
            CharacterClass(class) => self.class(class, 0)?,
            CapturingGroup(group) => {
                self.captures += 1;
                if self.captures > MAX_CAPTURES {
                    return Err(error("limit", "RegExp capture count limit exceeded"));
                }
                if let Some(name) = &group.name {
                    if blocked(name.as_str()) || self.names.insert(name.to_string(), self.captures).is_some() {
                        return Err(error("unsupported", "RegExp capture names must be unique and cannot be prototype keys"));
                    }
                }
                self.repeated_capture |= repeating;
                self.text.push('(');
                self.disjunction(&group.body, repeating, expansion)?;
                self.text.push(')');
            }
            IgnoreGroup(group) => {
                let old = self.active;
                if let Some(modifiers) = &group.modifiers {
                    self.active = (old | modifiers.enabling) & !modifiers.disabling;
                    self.required |= self.active;
                    self.text.push_str("(?");
                    for (flag, ch) in [(ast::Modifier::I, 'i'), (ast::Modifier::M, 'm')] {
                        if modifiers.enabling.contains(flag) { self.text.push(ch); }
                    }
                    if modifiers.disabling.intersects(ast::Modifier::I | ast::Modifier::M) {
                        self.text.push('-');
                        for (flag, ch) in [(ast::Modifier::I, 'i'), (ast::Modifier::M, 'm')] {
                            if modifiers.disabling.contains(flag) { self.text.push(ch); }
                        }
                    }
                    self.text.push(':');
                } else {
                    self.text.push_str("(?:");
                }
                self.disjunction(&group.body, repeating, expansion)?;
                self.active = old;
                self.text.push(')');
            }
            Quantifier(q) => {
                if q.min > MAX_REPEAT || q.max.is_some_and(|max| max > MAX_REPEAT) {
                    return Err(error("limit", "RegExp counted repetition limit exceeded"));
                }
                let copies = q.max.unwrap_or(q.min + 1).max(1) as usize;
                self.term(&q.body, repeating || q.max.is_none_or(|max| max > 1), expansion.saturating_mul(copies))?;
                match q.max {
                    Some(max) if max == q.min => write!(&mut self.text, "{{{max}}}"),
                    Some(max) => write!(&mut self.text, "{{{},{max}}}", q.min),
                    None => write!(&mut self.text, "{{{},}}", q.min),
                }.expect("writing to String");
                if !q.greedy { self.text.push('?'); }
            }
            _ => return Err(unsupported()),
        }
        Ok(())
    }
}

impl Translation {
    fn class(&mut self, class: &ast::CharacterClass<'_>, depth: usize) -> R<()> {
        use ast::{CharacterClassContents as C, CharacterClassContentsKind::*};
        if depth > 32 { return Err(error("limit", "RegExp class nesting limit exceeded")); }
        if class.body.is_empty() {
            self.text.push_str(if class.negative { "[\\s\\S]" } else { "[a&&b]" });
            return Ok(());
        }
        self.text.push('[');
        if class.negative { self.text.push('^'); }
        for (i, element) in class.body.iter().enumerate() {
            if i > 0 { self.text.push_str(match class.kind { Union => "", Intersection => "&&", Subtraction => "--" }); }
            match element {
                C::Character(c) => self.character(c.value)?,
                C::CharacterClassEscape(c) => self.shorthand(c.kind),
                C::CharacterClassRange(r) => { self.character(r.min.value)?; self.text.push('-'); self.character(r.max.value)?; }
                C::NestedCharacterClass(c) => self.class(c, depth + 1)?,
                _ => return Err(unsupported()),
            }
        }
        self.text.push(']');
        Ok(())
    }
}

fn compile(engine: &Engine, spec: &Spec, capture: bool, unit_mode: bool, depth: usize) -> R<(Matcher, usize, BTreeMap<String, usize>, ast::Modifier)> {
    check_source(&spec.source, &spec.flags)?;
    engine.step(0, depth)?;
    engine.charge_steps(&mut engine.state.lock().unwrap(), 0, depth, COMPILE_FUEL)?;
    engine.reserve(COMPILE_BYTES)?;
    let alloc = Allocator::default();
    let pattern = LiteralParser::new(&alloc, &spec.source, Some(&spec.flags), Options::default())
        .parse().map_err(|_| error("syntax", "Invalid RegExp pattern"))?;
    let mut active = ast::Modifier::empty();
    for (flag, ch) in [(ast::Modifier::I, 'i'), (ast::Modifier::M, 'm'), (ast::Modifier::S, 's')] {
        if spec.flags.contains(ch) { active |= flag; }
    }
    let mut translated = Translation { text: String::new(), captures: 0, names: BTreeMap::new(), repeated_capture: false, expanded_terms: 0, active, required: active };
    if unit_mode || sequence::needed(&pattern.body) {
        let (seq, count, names) = sequence::compile(&pattern.body, active)?;
        engine.step(0, depth)?;
        return Ok((Matcher::Sequence(seq), count, names, active));
    }
    translated.disjunction(&pattern.body, false, 1)?;
    if translated.text.len() > MAX_TRANSLATED {
        return Err(error("limit", "RegExp translated pattern size limit exceeded"));
    }
    if capture && translated.repeated_capture {
        return Err(error("unsupported", "RegExp.exec does not support captures under repetition"));
    }
    let re = PikeVM::builder()
        .syntax(syntax::Config::new().nest_limit(64).case_insensitive(spec.flags.contains('i')).multi_line(spec.flags.contains('m')))
        .thompson(Config::new().nfa_size_limit(Some(MAX_NFA)).which_captures(if capture { WhichCaptures::All } else { WhichCaptures::Implicit }))
        .build(&translated.text)
        .map_err(|e| if e.size_limit().is_some() {
            error("limit", "RegExp compiled pattern size limit exceeded")
        } else {
            unsupported()
        })?;
    engine.step(0, depth)?;
    Ok((Matcher::Regular(re), translated.captures, translated.names, translated.required))
}

fn primitive(engine: &Engine, value: &V) -> R<Arc<String>> {
    match value {
        V::Str(s) => Ok(s.clone()),
        V::Undefined | V::Null | V::Bool(_) | V::Num(_) | V::BigInt(_) => Ok(Arc::new(engine.text(value)?)),
        _ => Err(error("type", "RegExp requires primitive string arguments")),
    }
}

impl Engine {
    pub(super) fn regexp_literal(&self, source: &str, flags: &str, depth: usize) -> R<V> {
        check_source(source, flags)?;
        self.reserve(source.len() + flags.len() + 64)?;
        self.regexp_spec(Spec { source: Arc::new(source.into()), flags: Arc::new(flags.into()) }, depth)
    }

    pub(super) fn regexp_escape(&self, value: V, depth: usize) -> R<V> {
        use std::fmt::Write as _;

        let V::Str(text) = value else { return Err(error("type", "RegExp.escape expects a string")); };
        self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, text.len() as u64)?;
        let capacity = text.len().saturating_mul(4);
        self.reserve(capacity)?;
        let mut out = String::with_capacity(capacity);
        for (index, ch) in text.chars().enumerate() {
            match ch {
                c if index == 0 && c.is_ascii_alphanumeric() => write!(out, "\\x{:02x}", c as u32).unwrap(),
                '^' | '$' | '\\' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '/' => {
                    out.push('\\');
                    out.push(ch);
                }
                '\t' => out.push_str("\\t"),
                '\n' => out.push_str("\\n"),
                '\u{b}' => out.push_str("\\v"),
                '\u{c}' => out.push_str("\\f"),
                '\r' => out.push_str("\\r"),
                ',' | '-' | '=' | '<' | '>' | '#' | '&' | '!' | '%' | ':' | ';' | '@' | '~' | '\'' | '`' | '"' => {
                    write!(out, "\\x{:02x}", ch as u32).unwrap();
                }
                c if js_whitespace(c) && c as u32 <= 0xff => write!(out, "\\x{:02x}", c as u32).unwrap(),
                c if js_whitespace(c) => write!(out, "\\u{:04x}", c as u32).unwrap(),
                c => out.push(c),
            }
        }
        self.string(out)
    }

    pub(super) fn regexp_property(&self, id: usize, key: &str) -> R<V> {
        let spec = self.state.lock().unwrap().regex.specs.get(id).cloned()
            .ok_or_else(|| error("checkpoint", "Invalid RegExp handle"))?;
        if let Some(flag) = crate::members::regexp_flag(key) {
            return Ok(V::Bool(spec.flags.contains(flag)));
        }
        match key {
            "lastIndex" => Ok(V::Num(self.regexp_last_index(id))),
            "flags" => self.string("dgimsuvy".chars().filter(|&flag| spec.flags.contains(flag)).collect()),
            "source" if spec.source.is_empty() => self.string("(?:)".into()),
            "source" => {
                self.reserve(spec.source.len().saturating_mul(6))?;
                let mut out = String::with_capacity(spec.source.len());
                let mut in_class = false;
                let mut escaped = false;
                for ch in spec.source.chars() {
                    match ch {
                        '\n' | '\r' | '\u{2028}' | '\u{2029}' => {
                            if !escaped { out.push('\\'); }
                            out.push_str(match ch { '\n' => "n", '\r' => "r", '\u{2028}' => "u2028", _ => "u2029" });
                        }
                        '/' if !escaped && !in_class => out.push_str("\\/"),
                        _ => {
                            if !escaped && matches!(ch, '[' | ']') { in_class = ch == '['; }
                            out.push(ch);
                        }
                    }
                    escaped = !escaped && ch == '\\';
                }
                self.string(out)
            }
            _ => Err(error("unsupported", "Unsupported RegExp member")),
        }
    }

    fn regexp_last_index(&self, id: usize) -> f64 {
        f64::from_bits(self.state.lock().unwrap().regex.last_indices.get(&id).copied().unwrap_or_default())
    }

    pub(super) fn regexp_set_last_index(&self, id: usize, value: &V) -> R<()> {
        let n = if matches!(value, V::Str(_) | V::Undefined) { self.builtin_number(value, 0)? } else { value.number()? };
        let mut state = self.state.lock().unwrap();
        if !state.regex.contains(id) { return Err(fault("checkpoint", "Invalid RegExp assignment target", usize::MAX, true)); }
        if n.to_bits() == 0 {
            state.regex.last_indices.remove(&id);
        } else {
            // Each RegExp already reserves a slot in regexp_spec.
            state.regex.last_indices.insert(id, n.to_bits());
        }
        Ok(())
    }

    fn regexp_input<'a>(&self, spec: &Spec, input: &'a str, id: Option<usize>) -> Option<Input<'a>> {
        let sticky = spec.flags.contains('y');
        if !sticky && !spec.flags.contains('g') { return Some(Input::new(input)); }
        let start = id.map_or(0.0, |id| self.regexp_last_index(id).trunc().max(0.0));
        if start > input.len() as f64 { return None; }
        let start = start as usize;
        let offset = if input.is_ascii() { Some(start) } else {
            let mut units = 0;
            input.char_indices().find_map(|(offset, ch)| {
                let previous = units;
                units += ch.len_utf16();
                (previous == start).then_some(offset)
            }).or_else(|| (units == start).then_some(input.len()))
        }?;
        Some(Input::new(input).span(offset..input.len()).anchored(if sticky { Anchored::Yes } else { Anchored::No }))
    }

    fn regexp_commit_index(&self, spec: &Spec, id: Option<usize>, input: &str, end: Option<usize>) -> R<()> {
        if let Some(id) = id.filter(|_| spec.flags.contains(['g', 'y'])) {
            let next = end.map_or(0, |end| input[..end].encode_utf16().count());
            self.regexp_set_last_index(id, &V::Num(next as f64))?;
        }
        Ok(())
    }

    // Byte-oriented compound consumers cannot represent an initial offset
    // between surrogate halves. Do not silently turn it into end-of-input.
    fn compound_input<'a>(&self, spec: &Spec, text: &'a str, id: usize) -> R<Option<Input<'a>>> {
        let input = self.regexp_input(spec, text, Some(id));
        if input.is_none() && self.regexp_last_index(id).trunc() < text.encode_utf16().count() as f64 {
            return Err(error("unsupported", "Compound RegExp operation starts inside a surrogate pair"));
        }
        Ok(input)
    }

    pub(super) fn regexp_construct(&self, value: V, flags: Option<&V>, depth: usize, copy: bool) -> R<V> {
        let flags = flags.filter(|arg| !matches!(arg, V::Undefined));
        let id = if let V::RegExp(id) = &value { Some(*id) } else { None };
        let mut inherited_flags = None;
        let source = if let Some(id) = id {
            let state = self.state.lock().unwrap();
            let spec = state.regex.specs.get(id).ok_or_else(|| error("checkpoint", "Invalid RegExp handle"))?;
            if flags.is_none() {
                if !copy { return Ok(value); }
                inherited_flags = Some(spec.flags.clone());
            }
            spec.source.clone()
        } else if matches!(value, V::Undefined) {
            self.reserve(32)?;
            Arc::new(String::new())
        } else {
            primitive(self, &value)?
        };
        let flags = if let Some(flags) = flags {
            primitive(self, flags)?
        } else if let Some(flags) = inherited_flags {
            flags
        } else {
            self.reserve(32)?;
            Arc::new(String::new())
        };
        self.regexp_spec(Spec { source, flags }, depth)
    }

    fn regexp_spec(&self, spec: Spec, depth: usize) -> R<V> {
        compile(self, &spec, false, false, depth)?;
        self.reserve(128)?;
        let mut state = self.state.lock().unwrap();
        let id = state.regex.specs.len();
        state.regex.specs.push(Arc::new(spec));
        Ok(V::RegExp(id))
    }

    pub(super) fn regexp_call(&self, id: usize, method: &str, value: Option<&V>, depth: usize) -> R<V> {
        if !crate::members::regexp_method(method) {
            return Err(error("unsupported", "Unsupported RegExp method"));
        }
        if method == "toString" {
            let V::Str(source) = self.regexp_property(id, "source")? else { unreachable!() };
            let V::Str(flags) = self.regexp_property(id, "flags")? else { unreachable!() };
            self.reserve(source.len() + flags.len() + 2)?;
            return self.string(format!("/{source}/{flags}"));
        }
        let spec = self.state.lock().unwrap().regex.specs.get(id).cloned()
            .ok_or_else(|| error("checkpoint", "Invalid RegExp handle"))?;
        let input = primitive(self, value.unwrap_or(&V::Undefined))?;
        self.regexp_match(spec, Some(id), method, input, depth)
    }

    pub(super) fn regexp_string_match(&self, pattern: V, input: Arc<String>, search: bool, depth: usize) -> R<V> {
        let (spec, id) = match pattern {
            V::RegExp(id) => (self.state.lock().unwrap().regex.specs.get(id).cloned()
                .ok_or_else(|| error("checkpoint", "Invalid RegExp handle"))?, Some(id)),
            V::Undefined => (Arc::new(Spec { source: Arc::default(), flags: Arc::default() }), None),
            other => (Arc::new(Spec { source: primitive(self, &other)?, flags: Arc::default() }), None),
        };
        if !search && spec.flags.contains('g') {
            let id = id.expect("global match requires a native regex");
            self.regexp_set_last_index(id, &V::Num(0.0))?;
            let (re, _, _) = self.regexp_matcher(&spec, &input, false, depth)?;
            let mut cache = re.create_cache();
            let mut scan = GlobalScan::new(&re, spec.flags.contains('y'));
            let mut values = Vec::new();
            while let Some(search) = scan.input(self, &input, depth)? {
                let Some(found) = re.find(&mut cache, search) else { break; };
                self.reserve(std::mem::size_of::<V>() + 32 + found.len())?;
                values.push(V::Str(Arc::new(input[found.start()..found.end()].to_owned())));
                scan.advance(&input, found.start(), found.end());
            }
            return if values.is_empty() { Ok(V::Null) } else { self.array(values) };
        }
        self.regexp_match(spec, id.filter(|_| !search), if search { "search" } else { "exec" }, input, depth)
    }

    pub(super) fn regexp_match_all(&self, pattern: V, input: Arc<String>, depth: usize) -> R<V> {
        let id = match pattern {
            V::RegExp(id) => id,
            pattern => {
                let flags = V::Str(Arc::new("g".into()));
                let V::RegExp(id) = self.regexp_construct(pattern, Some(&flags), depth, false)? else { unreachable!() };
                id
            }
        };
        let spec = self.state.lock().unwrap().regex.specs.get(id).cloned()
            .ok_or_else(|| error("checkpoint", "Invalid RegExp handle"))?;
        if !spec.flags.contains('g') { return Err(error("type", "matchAll requires a global RegExp")); }
        if input.len() > MAX_INPUT { return Err(error("limit", "RegExp input size limit exceeded")); }
        self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, input.len() as u64)?;
        let position = self.compound_input(&spec, &input, id)?.map(|input| input.start());
        self.regex_iterator(MatchCursor { spec: id, input, work: 0 }, position)
    }

    pub(super) fn regexp_cursor_next(&self, cursor: &mut MatchCursor, position: usize, depth: usize) -> R<Option<(V, usize)>> {
        if position > cursor.input.len() { return Ok(None); }
        let spec = self.state.lock().unwrap().regex.specs.get(cursor.spec).cloned()
            .ok_or_else(|| error("checkpoint", "Invalid RegExp cursor"))?;
        let input = cursor.input.clone();
        let (re, count, names) = self.regexp_matcher(&spec, &input, true, depth)?;
        let mut scan = GlobalScan::new(&re, spec.flags.contains('y'));
        scan.next = position;
        scan.work = cursor.work;
        // The matcher has already charged for a full-input scan on this pull.
        let work = (input.len() - position + 1).saturating_mul(scan.factor);
        scan.work = scan.work.saturating_add(work);
        if scan.work > MAX_WORK { return Err(error("limit", "RegExp global cursor work limit exceeded")); }
        let mut captures = re.create_captures();
        re.captures(&mut re.create_cache(), Input::new(input.as_str()).span(position..input.len()).anchored(scan.anchored), &mut captures);
        cursor.work = scan.work;
        let Some(full) = captures.get_group(0) else { return Ok(None); };
        scan.advance(&input, full.start, full.end);
        let value = self.regexp_capture_array(&spec, input, count, names, &captures, full.start)?;
        Ok(Some((value, scan.next)))
    }

    fn regexp_matcher(&self, spec: &Spec, input: &str, capture: bool, depth: usize) -> R<(Matcher, usize, BTreeMap<String, usize>)> {
        if input.len() > MAX_INPUT {
            return Err(error("limit", "RegExp input size limit exceeded"));
        }
        if !spec.flags.contains(['u','v']) && input.chars().any(|c| c.len_utf16() > 1) {
            return Err(error("unsupported", "RegExp input with astral characters requires the u flag"));
        }
        // Rebuild the same bounded native state on each operation, whether or
        // not a checkpoint intervened. No compiled or cached state is durable.
        let (re, capture_count, names, modifiers) = compile(self, spec, capture, false, depth)?;
        if modifiers.contains(ast::Modifier::I) && !input.is_ascii() {
            return Err(error("unsupported", "RegExp ignore-case matching requires ASCII input"));
        }
        if modifiers.contains(ast::Modifier::M) && input.contains(['\r', '\u{2028}', '\u{2029}']) {
            return Err(error("unsupported", "RegExp multiline matching supports LF line breaks only"));
        }
        let work = (input.len() + 1).saturating_mul(re.factor());
        if work > MAX_WORK {
            return Err(error("limit", "RegExp match work limit exceeded"));
        }
        self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, (work as u64).div_ceil(64))?;
        self.reserve(re.scratch_bytes())?;
        Ok((re, capture_count, names))
    }

    pub(super) async fn regexp_split(&self, id: usize, input: Arc<String>, limit: usize, depth: usize) -> R<V> {
        let spec = self.state.lock().unwrap().regex.specs.get(id).cloned()
            .ok_or_else(|| error("checkpoint", "Invalid RegExp handle"))?;
        let (re, count, _) = self.regexp_matcher(&spec, &input, true, depth)?;
        let mut cache = re.create_cache();
        let mut captures = re.create_captures();
        let factor = re.factor();
        let mut work = (input.len() + 1).saturating_mul(factor);
        let mut pieces = Vec::new();
        let mut push = |text: Option<&str>| -> R<()> {
            self.reserve(64usize.saturating_add(text.map_or(0, str::len)))?;
            pieces.push(match text { Some(text) => self.string(text.to_owned())?, None => V::Undefined });
            Ok(())
        };
        if input.is_empty() {
            if !re.is_match(&mut cache, input.as_str()) { push(Some(""))?; }
            return self.array(pieces);
        }
        let mut end = 0;
        let mut start = 0;
        let mut emitted = 0;
        while start < input.len() {
            self.checkpoint(0, depth).await?;
            re.captures(&mut cache, Input::new(input.as_str()).span(start..input.len()), &mut captures);
            let Some(full) = captures.get_group(0) else { break; };
            if full.start == input.len() { break; }
            if full.end == end {
                // A zero-width separator at the previous boundary does not
                // consume a field. Advance to the next representable scalar.
                start = end + input[end..].chars().next().unwrap().len_utf8();
            } else {
                push(Some(&input[end..full.start]))?;
                emitted += 1;
                if emitted == limit { return self.array(pieces); }
                for group in 1..=count {
                    push(captures.get_group(group).map(|span| &input[span.start..span.end]))?;
                    emitted += 1;
                    if emitted == limit { return self.array(pieces); }
                }
                end = full.end;
                start = end;
            }
            if start < input.len() {
                let next_work = (input.len() - start + 1).saturating_mul(factor);
                work = work.saturating_add(next_work);
                if work > MAX_WORK { return Err(error("limit", "RegExp split work limit exceeded")); }
                self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, (next_work as u64).div_ceil(64))?;
            }
        }
        push(Some(&input[end..]))?;
        self.array(pieces)
    }

    pub(super) fn regexp_replacement(&self, id: usize, input: Arc<String>, callback: &V, all: bool, depth: usize) -> R<Option<Replacement>> {
        let spec = self.state.lock().unwrap().regex.specs.get(id).cloned()
            .ok_or_else(|| error("checkpoint", "Invalid RegExp handle"))?;
        let global = spec.flags.contains('g');
        if all && !global { return Err(error("type", "replaceAll requires a global RegExp")); }
        if !matches!(callback, V::Function(f, ..) if !f.asynchronous && !f.generator) {
            return Err(error("unsupported", "RegExp replacement requires a synchronous script closure; wrap other callables in a synchronous arrow"));
        }
        let (re, count, names) = self.regexp_matcher(&spec, &input, true, depth)?;
        let mut cache = re.create_cache();
        let mut captures = re.create_captures();
        let mut scan = GlobalScan::new(&re, spec.flags.contains('y'));
        if global { self.regexp_set_last_index(id, &V::Num(0.0))?; }
        let mut matches = Vec::new();
        let (mut previous, mut offset) = (0, 0);
        loop {
            let search = if global { scan.input(self, &input, depth)? } else { self.compound_input(&spec, &input, id)? };
            let full = search.and_then(|search| {
                re.captures(&mut cache, search, &mut captures);
                captures.get_group(0)
            });
            self.step(0, depth)?;
            if !global { self.regexp_commit_index(&spec, Some(id), &input, full.map(|m| m.end))?; }
            let Some(full) = full else { break; };
            self.reserve(Replacement::match_bytes(count))?;
            offset += input[previous..full.start].encode_utf16().count();
            previous = full.start;
            matches.push(ReplacementMatch {
                start: full.start, end: full.end, offset,
                captures: (1..=count).map(|n| captures.get_group(n).map(|span| (span.start, span.end))).collect(),
            });
            if !global { break; }
            scan.advance(&input, full.start, full.end);
        }
        if matches.is_empty() { return Ok(None); }
        self.reserve(128 + input.len())?;
        Ok(Some(Replacement { regex: Some(id), literal: None, input, callback: callback.clone(), names, matches, next: 0, pending: false, output: String::new() }))
    }

    pub(super) fn literal_replacement(&self, input: Arc<String>, search: &V, callback: &V, all: bool, depth: usize) -> R<Option<Replacement>> {
        if !matches!(callback, V::Function(f, ..) if !f.asynchronous && !f.generator) {
            return Err(error("unsupported", "Replacement requires a synchronous script closure"));
        }
        let needle = self.text(search)?;
        if input.len() > MAX_INPUT { return Err(error("limit", "Replacement input size limit exceeded")); }
        self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, input.len().saturating_add(needle.len()) as u64)?;
        let mut matches = Vec::new();
        let (mut previous, mut offset) = (0, 0);
        for (start, text) in input.match_indices(needle.as_str()).take(if all { usize::MAX } else { 1 }) {
            self.step(0, depth)?;
            self.reserve(Replacement::match_bytes(0))?;
            offset += input[previous..start].encode_utf16().count();
            previous = start;
            matches.push(ReplacementMatch { start, end: start + text.len(), offset, captures: Vec::new() });
        }
        if matches.is_empty() { return Ok(None); }
        self.reserve(128 + input.len() + needle.len())?;
        Ok(Some(Replacement { regex: None, literal: Some((needle, all)), input, callback: callback.clone(), names: BTreeMap::new(), matches, next: 0, pending: false, output: String::new() }))
    }

    pub(super) fn regexp_replace(&self, id: usize, input: Arc<String>, template: &V, all: bool, depth: usize) -> R<V> {
        let spec = self.state.lock().unwrap().regex.specs.get(id).cloned()
            .ok_or_else(|| error("checkpoint", "Invalid RegExp handle"))?;
        let global = spec.flags.contains('g');
        if all && !global { return Err(error("type", "replaceAll requires a global RegExp")); }
        let template = self.text(template)?;
        let (re, count, names) = self.regexp_matcher(&spec, &input, true, depth)?;
        let mut captures = re.create_captures();
        let mut cache = re.create_cache();
        let mut scan = GlobalScan::new(&re, spec.flags.contains('y'));
        if global { self.regexp_set_last_index(id, &V::Num(0.0))?; }
        let mut output = String::new();
        let mut append = |text: &str| -> R<()> {
            self.reserve(text.len().saturating_mul(2))?;
            output.push_str(text);
            Ok(())
        };
        let mut tail = 0;
        let mut matched = false;
        loop {
            let search = if global { scan.input(self, &input, depth)? } else { self.compound_input(&spec, &input, id)? };
            let full = if let Some(search) = search {
                re.captures(&mut cache, search, &mut captures);
                captures.get_group(0)
            } else { None };
            self.step(0, depth)?;
            if !global { self.regexp_commit_index(&spec, Some(id), &input, full.map(|m| m.end))?; }
            let Some(full) = full else { break; };
            self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, template.len() as u64)?;
            append(&input[tail..full.start])?;
            tail = full.end;
            matched = true;
        let mut rest = template.as_str();
        let mut can_expand_named = !names.is_empty();
        while let Some(dollar) = rest.find('$') {
            append(&rest[..dollar])?;
            rest = &rest[dollar + 1..];
            let (text, used) = match rest.as_bytes() {
                [b'$', ..] => ("$", 1),
                [b'&', ..] => (&input[full.start..full.end], 1),
                [b'`', ..] => (&input[..full.start], 1),
                [b'\'', ..] => (&input[full.end..], 1),
                [b'<', ..] if can_expand_named => match rest.find('>') {
                    Some(end) => {
                        let text = names.get(&rest[1..end]).and_then(|n| captures.get_group(*n))
                            .map_or("", |span| &input[span.start..span.end]);
                        (text, end + 1)
                    }
                    None => { can_expand_named = false; ("$", 0) }
                },
                [first, ..] if first.is_ascii_digit() => {
                    let first = usize::from(first - b'0');
                    let pair = rest.as_bytes().get(1).filter(|b| b.is_ascii_digit())
                        .map(|b| first * 10 + usize::from(b - b'0'));
                    let group = pair.filter(|n| (1..=count).contains(n)).map(|n| (n, 2))
                        .or_else(|| (1..=count).contains(&first).then_some((first, 1)));
                    match group {
                        Some((n, used)) => (captures.get_group(n).map_or("", |span| &input[span.start..span.end]), used),
                        None => ("$", 0),
                    }
                }
                _ => ("$", 0),
            };
            append(text)?;
            rest = &rest[used..];
        }
        append(rest)?;
            if !global { break; }
            scan.advance(&input, full.start, full.end);
        }
        if !matched { return Ok(V::Str(input)); }
        append(&input[tail..])?;
        self.string(output)
    }

    fn regexp_match(&self, spec: Arc<Spec>, id: Option<usize>, method: &str, input: Arc<String>, depth: usize) -> R<V> {
        let capture = method == "exec";
        if input.len() > MAX_INPUT { return Err(error("limit", "RegExp input size limit exceeded")); }
        let search = self.regexp_input(&spec, &input, id);
        let unicode = spec.flags.contains(['u','v']);
        if !unicode && input.chars().any(|c| c.len_utf16() > 1) || search.is_none() && id.is_some_and(|i| self.regexp_last_index(i).trunc() < input.encode_utf16().count() as f64) {
            let pos = id.filter(|_| spec.flags.contains(['g','y'])).map_or(0, |i| self.regexp_last_index(i).trunc().max(0.0) as usize);
            let (re, count, names, flags) = compile(self, &spec, capture, true, depth)?;
            if flags.contains(ast::Modifier::I) && !input.is_ascii() { return Err(unsupported()); }
            let work = (input.len()+1).saturating_mul(re.factor());
            if work > MAX_WORK { return Err(error("limit", "RegExp match work limit exceeded")); }
            self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, (work as u64).div_ceil(64))?;
            self.reserve(2*input.len() + re.scratch_bytes())?;
            let units: Vec<_> = input.encode_utf16().collect();
            let Matcher::Sequence(seq) = re else { unreachable!() };
            let slots = seq.units(&units, pos, unicode, spec.flags.contains('y'));
            self.step(0, depth)?;
            if let Some(i) = id.filter(|_| spec.flags.contains(['g','y'])) { self.regexp_set_last_index(i, &V::Num(slots[0].map_or(0, |s| s.end) as f64))?; }
            if method == "search" { return Ok(V::Num(slots[0].map_or(-1.0, |s| s.start as f64))); }
            if !capture { return Ok(V::Bool(slots[0].is_some())); }
            let Some(full) = slots[0] else { return Ok(V::Null); };
            let values = slots[..=count].iter().map(|s| match s { Some(s) => self.unit_string(units[s.start..s.end].iter().copied(), s.len()), None => Ok(V::Undefined) }).collect::<R<_>>()?;
            let value = self.array(values)?;
            let V::Array(slot) = value else { unreachable!() };
            let span = |i: usize| slots[i].map(|s| (s.start,s.end));
            self.state.lock().unwrap().regex.matches.insert(slot, MatchData { index: full.start, input, unit_spans: true, groups: names.into_iter().map(|(k,i)| (k,span(i))).collect(), indices: spec.flags.contains('d').then(|| (0..=count).map(span).collect()), index_view: None });
            return Ok(value);
        }
        let (re, capture_count, names) = self.regexp_matcher(&spec, &input, capture, depth)?;
        let mut cache = re.create_cache();
        if method == "search" {
            let found = search.and_then(|search| re.find(&mut cache, search));
            self.step(0, depth)?;
            return Ok(V::Num(found.map_or(-1.0, |m| input[..m.start()].encode_utf16().count() as f64)));
        }
        if !capture {
            let result = search.and_then(|search| re.find(&mut cache, search));
            self.step(0, depth)?;
            self.regexp_commit_index(&spec, id, &input, result.map(|m| m.end()))?;
            return Ok(V::Bool(result.is_some()));
        }
        let mut captures = re.create_captures();
        if let Some(search) = search { re.captures(&mut cache, search, &mut captures); }
        self.step(0, depth)?;
        self.regexp_commit_index(&spec, id, &input, captures.get_group(0).map(|m| m.end))?;
        let Some(full) = captures.get_group(0) else { return Ok(V::Null) };
        self.regexp_capture_array(&spec, input, capture_count, names, &captures, full.start)
    }

    fn regexp_capture_array(&self, spec: &Spec, input: Arc<String>, capture_count: usize, names: BTreeMap<String, usize>, captures: &Groups, start: usize) -> R<V> {
        let index = input[..start].encode_utf16().count();
        let count = capture_count + 1;
        self.reserve(count * std::mem::size_of::<V>() + 128)?;
        let mut values = Vec::with_capacity(count);
        for n in 0..count {
            values.push(if let Some(span) = captures.get_group(n) {
                self.reserve(span.len() + 32)?;
                V::Str(Arc::new(input[span.start..span.end].to_owned()))
            } else {
                V::Undefined
            });
        }
        let result = self.array(values)?;
        let V::Array(id) = result else { unreachable!("array allocation returns array") };
        let groups = names.into_iter().map(|(name, slot)| {
            (name, captures.get_group(slot).map(|span| (span.start, span.end)))
        }).collect();
        let indices = spec.flags.contains('d').then(|| (0..count).map(|n| {
            captures.get_group(n).map(|span| (span.start, span.end))
        }).collect());
        self.state.lock().unwrap().regex.matches.insert(id, MatchData { index, input, unit_spans: false, groups, indices, index_view: None });
        Ok(result)
    }

    pub(super) fn regexp_match_property(&self, id: usize, key: &str) -> R<V> {
        let state = self.state.lock().unwrap();
        if let Some(data) = state.regex.matches.get(&id) {
            let offset_pair = |input: &str, units: bool, span: Option<(usize, usize)>| -> R<V> {
                let Some((start, end)) = span else { return Ok(V::Undefined); };
                if units { return self.array(vec![V::Num(start as f64), V::Num(end as f64)]); }
                let start_units = input[..start].encode_utf16().count();
                let end_units = start_units + input[start..end].encode_utf16().count();
                self.array(vec![V::Num(start_units as f64), V::Num(end_units as f64)])
            };
            if let Some(parent_id) = data.index_view {
                let parent = &state.regex.matches[&parent_id];
                if key != "groups" || parent.groups.is_empty() { return Ok(V::Undefined); }
                let input = parent.input.clone();
                let units = parent.unit_spans;
                let bytes = parent.groups.keys().map(|key| 128 + key.len()).sum();
                let work = input.len() * parent.groups.len();
                let mut state = state;
                self.charge_steps(&mut state, 0, 0, work as u64 / 16 + 1)?;
                self.admit(&mut state, bytes)?;
                let groups = state.regex.matches[&parent_id].groups.clone();
                drop(state);
                return self.object(groups.into_iter().map(|(key, span)| Ok((key, offset_pair(&input, units, span)?))).collect::<R<_>>()?);
            }
            return match key {
                "index" => Ok(V::Num(data.index as f64)),
                "input" => Ok(V::Str(data.input.clone())),
                "indices" if data.indices.is_some() => {
                    let input = data.input.clone();
                    let indices = data.indices.clone().unwrap();
                    let named = !data.groups.is_empty();
                    let units = data.unit_spans;
                    drop(state);
                    self.charge_steps(&mut self.state.lock().unwrap(), 0, 0, (input.len() * indices.len()) as u64 / 16 + 1)?;
                    let result = self.array(indices.into_iter().map(|span| offset_pair(&input, units, span)).collect::<R<_>>()?)?;
                    if named {
                        self.reserve(INDEX_VIEW_BYTES)?;
                        let V::Array(view) = result else { unreachable!() };
                        self.state.lock().unwrap().regex.matches.insert(view, MatchData {
                            index: 0, input: Arc::default(), unit_spans: false, groups: BTreeMap::new(), indices: None, index_view: Some(id),
                        });
                    }
                    Ok(result)
                }
                "groups" if !data.groups.is_empty() => {
                    if data.unit_spans {
                        let input = data.input.clone();
                        let groups = data.groups.clone();
                        drop(state);
                        self.charge_steps(&mut self.state.lock().unwrap(), 0, 0, (input.len()*groups.len()) as u64 / 16 + 1)?;
                        return self.object(groups.into_iter().map(|(k,s)| Ok((k, match s { Some((a,b)) => self.unit_string(input.encode_utf16().skip(a).take(b-a), b-a)?, None => V::Undefined }))).collect::<R<_>>()?);
                    }
                    let bytes = data.groups.iter().map(|(key, span)| 128 + key.len() + span.map_or(0, |(start, end)| end - start)).sum();
                    let mut state = state;
                    self.admit(&mut state, bytes)?;
                    let data = &state.regex.matches[&id];
                    let fields = data.groups.iter().map(|(key, span)| {
                        (key.clone(), span.map_or(V::Undefined, |(start, end)| V::Str(Arc::new(data.input[start..end].to_owned()))))
                    }).collect();
                    drop(state);
                    self.object(fields)
                }
                _ => Ok(V::Undefined),
            };
        }
        Err(fault("unsupported", format!("Unsupported member operation: {key}"), usize::MAX, false))
    }
}