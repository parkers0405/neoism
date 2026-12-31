//! A single bounded edit between authoritative document snapshots.
use std::ops::Range;

pub(super) fn changed_ranges(before: &str, after: &str) -> (Range<usize>, Range<usize>) {
    let mut start = before
        .bytes()
        .zip(after.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    while !before.is_char_boundary(start)
        || !after.is_char_boundary(start)
        || splits_crlf(before, start)
        || splits_crlf(after, start)
    {
        start -= 1;
    }
    let mut suffix = before.as_bytes()[start..]
        .iter()
        .rev()
        .zip(after.as_bytes()[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    while !before.is_char_boundary(before.len() - suffix)
        || !after.is_char_boundary(after.len() - suffix)
        || splits_crlf(before, before.len() - suffix)
        || splits_crlf(after, after.len() - suffix)
    {
        suffix -= 1;
    }
    (start..before.len() - suffix, start..after.len() - suffix)
}

fn splits_crlf(text: &str, offset: usize) -> bool {
    offset > 0
        && text.as_bytes().get(offset - 1) == Some(&b'\r')
        && text.as_bytes().get(offset) == Some(&b'\n')
}
