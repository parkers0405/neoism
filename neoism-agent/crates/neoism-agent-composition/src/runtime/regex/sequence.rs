//! Deterministic sequences for constructs PikeVM cannot represent. No choice
//! stack and no retry within an attempt: each node is visited at most once.
use super::*;
use regex_automata::{Match, PatternID, Span};
use super::scan::{Cache, Meter};

pub(super) enum Matcher {
    Regular(PikeVM),
    Sequence(Sequence),
}
type Slots = Vec<Option<Span>>;
pub(super) struct Groups(Slots);
impl Groups {
    pub(super) fn get_group(&self, i: usize) -> Option<Span> { self.0.get(i).copied().flatten() }
}
impl Matcher {
    pub(super) fn scratch_bytes(&self) -> usize {
        match self {
            Self::Regular(re) => {
                let nfa = re.get_nfa();
                nfa.states().len().saturating_mul(128 + 16 * nfa.group_info().slot_len())
            }
            Self::Sequence(s) => (s.count + 1) * size_of::<Option<Span>>() * (s.looks + 1),
        }
    }
    pub(super) fn create_cache(&self) -> Cache { Cache::default() }
    pub(super) fn create_captures(&self) -> Groups {
        let count = match self {
            Self::Regular(re) => re.get_nfa().group_info().slot_len() / 2,
            Self::Sequence(s) => s.count + 1,
        };
        Groups(vec![None; count.max(1)])
    }
    pub(super) fn captures(&self, engine: &Engine, cache: &mut Cache, input: Input<'_>, groups: &mut Groups) -> R<()> {
        match self {
            Self::Regular(re) => cache.search(engine, re, input, &mut groups.0),
            Self::Sequence(s) => s.search(engine, input, &mut groups.0),
        }
    }
    pub(super) fn find(&self, engine: &Engine, cache: &mut Cache, input: Input<'_>) -> R<Option<Match>> {
        let mut groups = self.create_captures();
        self.captures(engine, cache, input, &mut groups)?;
        Ok(groups.get_group(0).map(|span| Match::new(PatternID::ZERO, span)))
    }
}


pub(super) fn needed(body: &ast::Disjunction<'_>) -> bool {
    fn term(t: &ast::Term<'_>) -> bool {
        use ast::Term::*;
        match t {
            LookAroundAssertion(_) | IndexedReference(_) | NamedReference(_) => true,
            Character(c) => char::from_u32(c.value).is_none(),
            Quantifier(q) => term(&q.body),
            CapturingGroup(g) => needed(&g.body),
            IgnoreGroup(g) => needed(&g.body),
            _ => false,
        }
    }
    body.body.iter().any(|a| a.body.iter().any(term))
}

enum Op {
    Char(u32),
    Dot,
    Short(ast::CharacterClassEscapeKind),
    Set(Set),
    Group(usize, Vec<Op>),
    Look {
        reverse: bool,
        positive: bool,
        body: Vec<Op>,
    },
    Ref(usize),
}
enum Set {
    Range(u32, u32),
    Short(ast::CharacterClassEscapeKind),
    List(ast::CharacterClassContentsKind, bool, Vec<Set>),
}
impl Set {
    fn contains(&self, point: u32, insensitive: bool, meter: &mut Meter<'_>) -> R<bool> {
        meter.visit(1)?;
        Ok(match self {
            Self::Range(a, b) => {
                let within = |p| *a <= p && p <= *b;
                within(point)
                    || insensitive
                        && point < 128
                        && (within((point as u8).to_ascii_lowercase().into())
                            || within((point as u8).to_ascii_uppercase().into()))
            }
            Self::Short(k) => shorthand(*k, point),
            Self::List(kind, neg, list) => {
                use ast::CharacterClassContentsKind::*;
                let mut matched = matches!(kind, Intersection);
                for (i, member) in list.iter().enumerate() {
                    let hit = member.contains(point, insensitive, meter)?;
                    matched = match kind {
                        Union | Intersection => hit,
                        Subtraction => (i == 0) == hit,
                    };
                    if matched == matches!(kind, Union) { break; }
                }
                *neg != matched
            }
        })
    }
}
fn shorthand(k: ast::CharacterClassEscapeKind, point: u32) -> bool {
    use ast::CharacterClassEscapeKind::*;
    let c = char::from_u32(point).unwrap_or('\u{fffd}');
    match k {
        D | NegativeD => c.is_ascii_digit() == (k == D),
        W | NegativeW => (c.is_ascii_alphanumeric() || c == '_') == (k == W),
        S | NegativeS => {
            matches!(c, '\t'..='\r'|' '|'\u{a0}'|'\u{1680}'|'\u{2000}'..='\u{200a}'|'\u{2028}'|'\u{2029}'|'\u{202f}'|'\u{205f}'|'\u{3000}'|'\u{feff}')
                == (k == S)
        }
    }
}
pub(super) struct Sequence {
    ops: Vec<Op>,
    count: usize,
    looks: usize,
    flags: ast::Modifier,
}
struct Builder {
    count: usize,
    names: BTreeMap<String, usize>,
    looks: usize,
    nesting: usize,
    ascii_fold: bool,
}
impl Builder {
    fn literal(&self, v: u32) -> R<u32> {
        if self.ascii_fold && v > 127 {
            return Err(unsupported());
        }
        Ok(v)
    }
    fn class(&mut self, c: &ast::CharacterClass<'_>) -> R<Set> {
        use ast::CharacterClassContents::*;
        let mut list = Vec::new();
        for e in &c.body {
            list.push(match e {
                Character(x) => Set::Range(self.literal(x.value)?, x.value),
                CharacterClassRange(r) => {
                    Set::Range(self.literal(r.min.value)?, self.literal(r.max.value)?)
                }
                CharacterClassEscape(x) => Set::Short(x.kind),
                NestedCharacterClass(n) => self.class(n)?,
                _ => return Err(unsupported()),
            });
        }
        Ok(Set::List(c.kind, c.negative, list))
    }
    fn body(&mut self, d: &ast::Disjunction<'_>, in_capture: bool) -> R<Vec<Op>> {
        use ast::{LookAroundAssertionKind::*, Term::*};
        let [alt] = d.body.as_slice() else {
            return Err(unsupported());
        };
        let mut ops = Vec::new();
        for t in &alt.body {
            ops.push(match t {
                Character(c) => Op::Char(self.literal(c.value)?),
                Dot(_) => Op::Dot,
                CharacterClassEscape(c) => Op::Short(c.kind),
                CharacterClass(c) => Op::Set(self.class(c)?),
                CapturingGroup(g) => {
                    self.count += 1;
                    let id = self.count;
                    if let Some(name) = &g.name {
                        if blocked(name)
                            || self.names.insert(name.to_string(), id).is_some()
                        {
                            return Err(unsupported());
                        }
                    }
                    Op::Group(id, self.body(&g.body, true)?)
                }
                IgnoreGroup(g) if g.modifiers.is_none() => {
                    ops.extend(self.body(&g.body, in_capture)?);
                    continue;
                }
                LookAroundAssertion(a) => {
                    self.nesting += 1;
                    self.looks = self.looks.max(self.nesting);
                    let body = self.body(&a.body, in_capture)?;
                    self.nesting -= 1;
                    Op::Look {
                        reverse: matches!(a.kind, Lookbehind | NegativeLookbehind),
                        positive: matches!(a.kind, Lookahead | Lookbehind),
                        body,
                    }
                }
                // Captures cannot consume references; hence their byte lengths
                // are bounded by four times the number of nodes in the tree.
                IndexedReference(r) if !in_capture => {
                    Op::Ref(r.index as usize)
                }
                NamedReference(r) if !in_capture => {
                    Op::Ref(*self.names.get(r.name.as_str()).ok_or_else(unsupported)?)
                }
                _ => return Err(unsupported()),
            });
        }
        Ok(ops)
    }
}
pub(super) fn compile(
    d: &ast::Disjunction<'_>,
    flags: ast::Modifier,
) -> R<(Sequence, usize, BTreeMap<String, usize>)> {
    let mut b = Builder {
        count: 0,
        names: BTreeMap::new(),
        looks: 0,
        nesting: 0,
        ascii_fold: flags.contains(ast::Modifier::I),
    };
    let ops = b.body(d, false)?;
    Ok((Sequence { ops, count: b.count, looks: b.looks, flags }, b.count, b.names))
}

// The caller supplies valid UTF-8 and scalar boundaries. Decode only the
// adjacent scalar (never validate the remaining haystack at every attempt).
fn adjacent(text: &[u8], pos: usize, reverse: bool) -> Option<(char, usize)> {
    let (mut a, mut b) = (pos, pos);
    if reverse {
        a = a.checked_sub(1)?;
        while text[a] & 0xc0 == 0x80 {
            a -= 1;
        }
    } else {
        b += match *text.get(pos)? {
            0..=127 => 1,
            0xc0..=0xdf => 2,
            0xe0..=0xef => 3,
            _ => 4,
        };
    }
    Some((
        std::str::from_utf8(&text[a..b]).ok()?.chars().next()?,
        if reverse { a } else { b },
    ))
}
impl Sequence {
    fn search(&self, engine: &Engine, input: Input<'_>, slots: &mut Slots) -> R<()> {
        self.scan(
            engine,
            Text::Bytes(input.haystack()),
            input.start(),
            input.end(),
            input.get_anchored() != Anchored::No,
            slots,
        )
    }
    pub(super) fn units(
        &self,
        engine: &Engine,
        text: &[u16],
        pos: usize,
        unicode: bool,
        sticky: bool,
    ) -> R<Slots> {
        let mut slots = vec![None; self.count + 1];
        if pos <= text.len() {
            self.scan(
                engine,
                Text::Units(text, unicode),
                pos,
                text.len(),
                sticky,
                &mut slots,
            )?;
        }
        Ok(slots)
    }
    fn scan(
        &self,
        engine: &Engine,
        text: Text<'_>,
        mut pos: usize,
        limit: usize,
        sticky: bool,
        slots: &mut Slots,
    ) -> R<()> {
        let mut meter = Meter::new(engine);
        loop {
            meter.visit(slots.len())?;
            slots.fill(None);
            if let Some(end) = self.run(&self.ops, text, pos, false, slots, &mut meter)? {
                slots[0] = Some(Span { start: pos, end });
                return meter.flush();
            }
            if sticky || pos == limit {
                slots.fill(None);
                return meter.flush();
            }
            pos = text.adjacent(pos, false).unwrap().1;
        }
    }
    fn run(
        &self,
        ops: &[Op],
        text: Text<'_>,
        mut pos: usize,
        reverse: bool,
        slots: &mut Slots,
        meter: &mut Meter<'_>,
    ) -> R<Option<usize>> {
        let insensitive = self.flags.contains(ast::Modifier::I);
        for i in 0..ops.len() {
            meter.visit(1)?;
            match &ops[if reverse { ops.len() - 1 - i } else { i }] {
                Op::Group(id, body) => {
                    let Some(end) = self.run(body, text, pos, reverse, slots, meter)? else { return Ok(None); };
                    slots[*id] = Some(Span {
                        start: pos.min(end),
                        end: pos.max(end),
                    });
                    pos = end;
                }
                Op::Look {
                    reverse,
                    positive,
                    body,
                } => {
                    meter.visit(slots.len())?;
                    let mut tmp = slots.clone();
                    if self.run(body, text, pos, *reverse, &mut tmp, meter)?.is_some()
                        != *positive
                    {
                        return Ok(None);
                    }
                    if *positive {
                        *slots = tmp;
                    }
                }
                Op::Ref(id) => {
                    let Some(span) = slots.get(*id).copied().flatten() else {
                        continue;
                    };
                    let a = if reverse {
                        let Some(start) = pos.checked_sub(span.len()) else { return Ok(None); };
                        start
                    } else {
                        pos
                    };
                    meter.visit(span.len())?;
                    if !text.equal(span, a, insensitive) {
                        return Ok(None);
                    }
                    pos = if reverse { a } else { a + span.len() };
                }
                op => {
                    let Some((point, next)) = text.adjacent(pos, reverse) else { return Ok(None); };
                    let c = char::from_u32(point).unwrap_or('\u{fffd}'); // shorthands and line breaks exclude surrogates
                    let ok = match op {
                        Op::Char(x) => {
                            point == *x
                                || insensitive
                                    && point < 128
                                    && *x < 128
                                    && (point as u8).eq_ignore_ascii_case(&(*x as u8))
                        }
                        Op::Dot => {
                            self.flags.contains(ast::Modifier::S)
                                || !matches!(c, '\r' | '\n' | '\u{2028}' | '\u{2029}')
                        }
                        Op::Short(k) => shorthand(*k, point),
                        Op::Set(s) => s.contains(point, insensitive, meter)?,
                        _ => unreachable!(),
                    };
                    if !ok {
                        return Ok(None);
                    }
                    pos = next;
                }
            }
        }
        Ok(Some(pos))
    }
}

#[derive(Clone, Copy)]
enum Text<'a> {
    Bytes(&'a [u8]),
    Units(&'a [u16], bool),
}
impl Text<'_> {
    fn adjacent(self, p: usize, rev: bool) -> Option<(u32, usize)> {
        match self {
            Self::Bytes(b) => adjacent(b, p, rev).map(|(c, n)| (c as u32, n)),
            Self::Units(u, unicode) => {
                let i = if rev { p.checked_sub(1)? } else { p };
                let c = *u.get(i)?;
                let pair = if rev {
                    i.checked_sub(1).map(|k| (u[k], c))
                } else {
                    u.get(i + 1).map(|&d| (c, d))
                };
                if let (true, Some((h @ 0xd800..=0xdbff, l @ 0xdc00..=0xdfff))) =
                    (unicode, pair)
                {
                    return Some((
                        0x10000 + ((u32::from(h) - 0xd800) << 10) + u32::from(l) - 0xdc00,
                        if rev { p - 2 } else { p + 2 },
                    ));
                }
                Some((c.into(), if rev { i } else { i + 1 }))
            }
        }
    }
    fn equal(self, span: Span, start: usize, insensitive: bool) -> bool {
        let range = start..start + span.len();
        match self {
            Self::Bytes(b) => b.get(range).is_some_and(|s| {
                s == &b[span.start..span.end]
                    || insensitive && s.eq_ignore_ascii_case(&b[span.start..span.end])
            }),
            Self::Units(u, _) => u.get(range).is_some_and(|s| {
                s.iter().zip(&u[span.start..span.end]).all(|(&x, &y)| {
                    x == y
                        || insensitive
                            && x < 128
                            && y < 128
                            && (x as u8).eq_ignore_ascii_case(&(y as u8))
                })
            }),
        }
    }
}