//! Deterministic sequences for constructs PikeVM cannot represent. No choice
//! stack and no retry within an attempt: each node is visited at most once.
use super::*;
use regex_automata::{
    nfa::thompson::pikevm::Cache, util::captures::Captures, Match, PatternID, Span,
};

pub(super) enum Matcher {
    Regular(PikeVM),
    Sequence(Sequence),
}
pub(super) enum Groups {
    Regular(Captures),
    Sequence(Slots),
}
type Slots = [Option<Span>; MAX_CAPTURES + 1];
impl Groups {
    pub(super) fn get_group(&self, i: usize) -> Option<Span> {
        match self {
            Self::Regular(c) => c.get_group(i),
            Self::Sequence(s) => s[i],
        }
    }
}
impl Matcher {
    pub(super) fn factor(&self) -> usize {
        match self {
            Self::Regular(re) => {
                (1 + re.get_nfa().states().len())
                    * re.get_nfa().group_info().slot_len().max(1)
            }
            Self::Sequence(s) => s.factor,
        }
    }
    pub(super) fn scratch_bytes(&self) -> usize {
        match self {
            Self::Regular(re) => {
                (1 + re.get_nfa().states().len())
                    * (128 + 16 * re.get_nfa().group_info().slot_len())
                    + 512
            }
            Self::Sequence(_) => (MAX_GROUP_OPENS + 3) * std::mem::size_of::<Slots>(),
        }
    }
    pub(super) fn create_cache(&self) -> Option<Cache> {
        match self {
            Self::Regular(re) => Some(re.create_cache()),
            Self::Sequence(_) => None,
        }
    }
    pub(super) fn create_captures(&self) -> Groups {
        match self {
            Self::Regular(re) => Groups::Regular(re.create_captures()),
            Self::Sequence(_) => Groups::Sequence([None; MAX_CAPTURES + 1]),
        }
    }
    pub(super) fn captures(
        &self,
        cache: &mut Option<Cache>,
        input: Input<'_>,
        groups: &mut Groups,
    ) {
        match (self, groups) {
            (Self::Regular(re), Groups::Regular(c)) => {
                re.captures(cache.as_mut().unwrap(), input, c)
            }
            (Self::Sequence(s), Groups::Sequence(c)) => s.search(input, c),
            _ => unreachable!("captures must belong to matcher"),
        }
    }
    pub(super) fn find(
        &self,
        cache: &mut Option<Cache>,
        input: Input<'_>,
    ) -> Option<Match> {
        match self {
            Self::Regular(re) => re.find(cache.as_mut().unwrap(), input),
            Self::Sequence(s) => {
                let mut c = [None; MAX_CAPTURES + 1];
                s.search(input, &mut c);
                c[0].map(|span| Match::new(PatternID::ZERO, span))
            }
        }
    }
    pub(super) fn is_match(&self, cache: &mut Option<Cache>, text: &str) -> bool {
        self.find(cache, Input::new(text)).is_some()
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
    fn contains(&self, point: u32, insensitive: bool) -> bool {
        match self {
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
                let mut matches = list.iter().map(|s| s.contains(point, insensitive));
                *neg != match kind {
                    Union => matches.any(|x| x),
                    Intersection => matches.all(|x| x),
                    Subtraction => matches.next() == Some(true) && !matches.any(|x| x),
                }
            }
        }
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
    factor: usize,
    flags: ast::Modifier,
}
struct Builder {
    count: usize,
    names: BTreeMap<String, usize>,
    nodes: usize,
    refs: usize,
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
            self.nodes += 1;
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
            self.nodes += 1;
            ops.push(match t {
                Character(c) => Op::Char(self.literal(c.value)?),
                Dot(_) => Op::Dot,
                CharacterClassEscape(c) => Op::Short(c.kind),
                CharacterClass(c) => Op::Set(self.class(c)?),
                CapturingGroup(g) => {
                    self.count += 1;
                    if self.count > MAX_CAPTURES {
                        return Err(error(
                            "limit",
                            "RegExp capture count limit exceeded",
                        ));
                    }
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
                LookAroundAssertion(a) => Op::Look {
                    reverse: matches!(a.kind, Lookbehind | NegativeLookbehind),
                    positive: matches!(a.kind, Lookahead | Lookbehind),
                    body: self.body(&a.body, in_capture)?,
                },
                // Captures cannot consume references; hence their byte lengths
                // are bounded by four times the number of nodes in the tree.
                IndexedReference(r) if !in_capture => {
                    self.refs += 1;
                    Op::Ref(r.index as usize)
                }
                NamedReference(r) if !in_capture => {
                    self.refs += 1;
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
        nodes: 0,
        refs: 0,
        ascii_fold: flags.contains(ast::Modifier::I),
    };
    let ops = b.body(d, false)?;
    let factor = (1 + b.nodes) * (MAX_CAPTURES + 4 + 4 * b.refs);
    Ok((Sequence { ops, factor, flags }, b.count, b.names))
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
    fn search(&self, input: Input<'_>, slots: &mut Slots) {
        self.scan(
            Text::Bytes(input.haystack()),
            input.start(),
            input.end(),
            input.get_anchored() != Anchored::No,
            slots,
        );
    }
    pub(super) fn units(
        &self,
        text: &[u16],
        pos: usize,
        unicode: bool,
        sticky: bool,
    ) -> Slots {
        let mut slots = [None; MAX_CAPTURES + 1];
        if pos <= text.len() {
            self.scan(
                Text::Units(text, unicode),
                pos,
                text.len(),
                sticky,
                &mut slots,
            );
        }
        slots
    }
    fn scan(
        &self,
        text: Text<'_>,
        mut pos: usize,
        limit: usize,
        sticky: bool,
        slots: &mut Slots,
    ) {
        loop {
            slots.fill(None);
            if let Some(end) = self.run(&self.ops, text, pos, false, slots) {
                slots[0] = Some(Span { start: pos, end });
                return;
            }
            if sticky || pos == limit {
                slots.fill(None);
                return;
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
    ) -> Option<usize> {
        let insensitive = self.flags.contains(ast::Modifier::I);
        for i in 0..ops.len() {
            match &ops[if reverse { ops.len() - 1 - i } else { i }] {
                Op::Group(id, body) => {
                    let end = self.run(body, text, pos, reverse, slots)?;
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
                    let mut tmp = *slots;
                    if self.run(body, text, pos, *reverse, &mut tmp).is_some()
                        != *positive
                    {
                        return None;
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
                        pos.checked_sub(span.len())?
                    } else {
                        pos
                    };
                    if !text.equal(span, a, insensitive) {
                        return None;
                    }
                    pos = if reverse { a } else { a + span.len() };
                }
                op => {
                    let (point, next) = text.adjacent(pos, reverse)?;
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
                        Op::Set(s) => s.contains(point, insensitive),
                        _ => unreachable!(),
                    };
                    if !ok {
                        return None;
                    }
                    pos = next;
                }
            }
        }
        Some(pos)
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