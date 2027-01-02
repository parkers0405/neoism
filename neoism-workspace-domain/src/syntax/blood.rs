//! Anomaly Blood, shared by the daemon and Rune's independent workspace.
//! Reference: anomalyco/blood editors/textmate/blood.tmLanguage.json (eae4a3d5).
use std::ops::Range;

pub const LANGUAGE: &str = "blood";
pub const LINE_COMMENT: &str = "//";

#[derive(Clone, Copy)]
pub enum Kind {
    Keyword, Type, Function, Property, Attribute, Number, String, Comment, Operator, Punctuation,
}

pub fn matches_path(path: &str) -> bool {
    path.rsplit(['/', '\\']).next().and_then(|name| name.rsplit_once('.'))
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case(LANGUAGE))
}

fn ident(b: u8) -> bool { b.is_ascii_alphabetic() || b == b'_' }

fn word_len(s: &str) -> usize {
    s.bytes().take_while(|&b| ident(b) || b.is_ascii_digit()).count()
}

fn word(name: &str, rest: &str, member: bool, condition: bool) -> Option<Kind> {
    use Kind::*;
    let next = rest.trim_start();
    let call = next.starts_with('(');
    let block = next.starts_with('{') && !condition;
    Some(match name {
        _ if member && name.as_bytes()[0].is_ascii_uppercase() => Type,
        _ if member && !call && !next.starts_with('<') => Property,
        "fn" | "struct" | "enum" | "trait" | "impl" | "service" | "layer" | "bundle"
        | "type" | "test" | "prop" | "namespace" | "pub" | "priv" | "mut" | "move"
        | "view" | "linear" | "shareable" | "extern" | "default" | "dyn" | "if" | "else"
        | "match" | "loop" | "while" | "for" | "in" | "continue" | "return" | "break"
        | "try" | "catch" | "defer" | "errdefer" | "provide" | "let" | "const"
        | "requires" | "ensures" | "needs" | "fails" | "where" | "from" | "is" | "assert"
        | "fail" | "quote" | "true" | "false" | "self" if !member => Keyword,
        "fork" | "all" | "race_ok" | "race" if block && !member => Keyword,
        "scope" if !member && (block || next.strip_prefix('(').is_some_and(|args| {
            args.trim_start().strip_prefix("max_concurrency").is_some_and(|s| s.trim_start().starts_with('='))
        })) => Keyword,
        "with_timeout" if call && !member => Keyword,
        "bool" | "str" | "u8" | "u16" | "u32" | "u64" | "i8" | "i16" | "i32" | "i64"
        | "f16" | "f32" | "f64" if !member => Type,
        "simd" | "buf" if next.starts_with('<') => Type,
        _ if name.as_bytes()[0].is_ascii_uppercase() => Type,
        _ if call => Function,
        // Bound lookahead on incomplete generic calls in an actively edited line.
        _ if rest.starts_with('<') && rest.bytes().take(256).take_while(|&b| !matches!(b, b'\n' | b';' | b'{' | b'('))
            .enumerate().any(|(i, b)| b == b'>' && rest.as_bytes().get(i + 1) == Some(&b'(')) => Function,
        _ => return None,
    })
}

fn number_len(s: &str) -> usize {
    let b = s.as_bytes();
    let radix = match b {
        [b'0', b'x' | b'X', ..] => 16,
        [b'0', b'o' | b'O', ..] => 8,
        [b'0', b'b' | b'B', ..] => 2,
        _ => 10,
    };
    let digits = |mut i: usize| {
        while b.get(i).is_some_and(|&c| c == b'_' || (c as char).is_digit(radix)) { i += 1; }
        i
    };
    let mut end = digits(if radix == 10 { 0 } else { 2 });
    if radix == 10 {
        if b.get(end) == Some(&b'.') && b.get(end + 1).is_some_and(u8::is_ascii_digit) {
            end = digits(end + 1);
        }
        if matches!(b.get(end), Some(b'e' | b'E')) {
            let start = end + 1 + usize::from(matches!(b.get(end + 1), Some(b'+' | b'-')));
            if b.get(start).is_some_and(u8::is_ascii_digit) { end = digits(start); }
        }
    }
    let suffix = &s[end..end + word_len(&s[end..])];
    if matches!(suffix, "u8" | "u16" | "u32" | "u64" | "i8" | "i16" | "i32" | "i64")
        || (radix == 10 && matches!(suffix, "f32" | "f64")) {
        end += suffix.len();
    }
    end
}

/// Emit disjoint UTF-8 ranges, leaving ordinary identifiers and whitespace unpainted.
pub fn scan(source: &str, mut emit: impl FnMut(Range<usize>, Kind)) {
    use Kind::*;
    let b = source.as_bytes();
    let mut i = 0;
    let mut condition = false;
    // Interpolations switch back to code until their matching brace, even across lines.
    let mut string = None;
    let mut braces = 0usize;
    let mut resume = Vec::new();
    while i < b.len() {
        let start = i;
        if let Some(block) = string {
            while i < b.len() {
                match b[i] {
                    b'\\' => i = (i + 2).min(b.len()),
                    b'$' if b.get(i + 1) == Some(&b'$') => i += 2,
                    b'$' if b.get(i + 1).is_some_and(|&c| ident(c) || c == b'{') => break,
                    b'"' if block && b[i..].starts_with(b"\"\"\"")
                        && source[..i].trim_end_matches([' ', '\t']).ends_with('\n') => {
                        i += 3;
                        string = None;
                        break;
                    }
                    b'"' | b'\n' if !block => {
                        i += 1;
                        string = None;
                        break;
                    }
                    _ => i += 1,
                }
            }
            if i > start { emit(start..i, String); }
            if string.is_none() || i == b.len() { continue; }
            if b[i + 1] == b'{' {
                resume.push((braces, block));
                string = None;
                emit(i..i + 1, Operator);
                i += 1;
            } else {
                let end = i + 1 + word_len(&source[i + 1..]);
                emit(i..end, Property);
                i = end;
            }
            continue;
        }
        let s = &source[i..];
        let kind = match b[i] {
            _ if s.starts_with(LINE_COMMENT) || (i == 0 && s.starts_with("#!")) => {
                i += s.find('\n').unwrap_or(s.len());
                Comment
            }
            b'r' if s.starts_with("r#") || s.starts_with("r\"") => {
                let hashes = s[1..].bytes().take_while(|&c| c == b'#').count();
                i += 1 + hashes;
                if b.get(i) != Some(&b'"') {
                    i += word_len(&source[i..]); // r#fn is an identifier.
                    continue;
                }
                i += 1;
                let close = format!("\"{}", "#".repeat(hashes));
                i = source[i..].find(&close).map_or(b.len(), |n| i + n + close.len());
                String
            }
            b'"' => {
                let block = s.strip_prefix("\"\"\"").is_some_and(|after| {
                    let rest = after.trim_start_matches([' ', '\t', '\r']);
                    rest.is_empty() || rest.starts_with('\n')
                });
                string = Some(block);
                i += if block { 3 } else { 1 };
                String
            }
            b'\'' | b'b' | b'c' if b[i] == b'\'' || b.get(i + 1) == Some(&b'"') => {
                if b[i] != b'\'' { i += 1; }
                let quote = b[i];
                i += 1;
                while i < b.len() && b[i] != b'\n' {
                    let c = b[i];
                    i += 1;
                    if c == quote { break; }
                    if c == b'\\' && i < b.len() { i += 1; }
                }
                String
            }
            b'@' => {
                i += 1 + usize::from(b.get(i + 1) == Some(&b'#'));
                i += word_len(&source[i..]);
                while b.get(i) == Some(&b'.') && b.get(i + 1).is_some_and(|&c| ident(c)) {
                    i += 1 + word_len(&source[i + 1..]);
                }
                Attribute
            }
            b'0'..=b'9' => { i += number_len(s); Number }
            c if ident(c) => {
                i += word_len(s);
                let name = &source[start..i];
                let member = start > 0 && b[start - 1] == b'.' && (start < 2 || b[start - 2] != b'.');
                let Some(kind) = word(name, &source[i..], member, condition) else { continue };
                if !member && matches!(name, "if" | "while" | "match" | "for" | "requires" | "ensures") {
                    condition = true;
                }
                kind
            }
            b'{' | b'}' | b'(' | b')' | b'[' | b']' | b',' | b':' | b';' => {
                match b[i] {
                    b'{' => { braces += 1; condition = false; }
                    b'}' => {
                        braces = braces.saturating_sub(1);
                        if resume.last().is_some_and(|&(level, _)| level == braces) {
                            string = resume.pop().map(|(_, block)| block);
                        }
                    }
                    b';' => condition = false,
                    _ => {}
                }
                i += 1;
                Punctuation
            }
            c if b"+-*/%&|^!~=<>.?$".contains(&c) => { i += 1; Operator }
            _ => { i += s.chars().next().unwrap().len_utf8(); continue; }
        };
        emit(start..i, kind);
    }
}