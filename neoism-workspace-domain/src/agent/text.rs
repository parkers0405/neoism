pub(crate) fn strip_ansi_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            match chars.next() {
                Some('[') => skip_csi_escape(&mut chars),
                Some(']') | Some('P') | Some('^') | Some('_') | Some('X') => {
                    skip_string_escape(&mut chars)
                }
                Some(_) | None => {}
            }
            continue;
        }
        if ch == '\u{9b}' {
            skip_csi_escape(&mut chars);
            continue;
        }
        out.push(ch);
    }
    out
}

pub(crate) fn skip_csi_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    for ch in chars.by_ref() {
        if ('\u{40}'..='\u{7e}').contains(&ch) {
            break;
        }
    }
}

pub(crate) fn skip_string_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    let mut saw_escape = false;
    for ch in chars.by_ref() {
        if saw_escape {
            if ch == '\\' {
                break;
            }
            saw_escape = false;
            continue;
        }
        if ch == '\u{7}' {
            break;
        }
        if ch == '\u{1b}' {
            saw_escape = true;
        }
    }
}

pub(crate) fn normalize_notebook_carriage_returns(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut line = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' if chars.peek() == Some(&'\n') => {
                chars.next();
                out.push_str(&line);
                out.push('\n');
                line.clear();
            }
            '\r' => line.clear(),
            '\n' => {
                out.push_str(&line);
                out.push('\n');
                line.clear();
            }
            '\u{8}' => {
                line.pop();
            }
            _ => line.push(ch),
        }
    }
    out.push_str(&line);
    out
}