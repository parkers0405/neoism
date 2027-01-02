//! One cached highlighter for editor buffers, Markdown fences, and file previews.
use rune_kit::syntax::{self, Highlight, Highlighter, Paint, Syntax};
use std::rc::Rc;

use neoism_workspace_domain::syntax::blood;

pub fn lang_for_path(path: &str) -> Option<&'static str> {
    if blood::matches_path(path) { Some(blood::LANGUAGE) } else { syntax::lang_for_path(path) }
}

pub fn highlighter() -> Highlighter {
    Highlighter::new(|lang, code| {
        if !lang.is_some_and(|name| name.eq_ignore_ascii_case(blood::LANGUAGE)) {
            return syntax::builtin(lang, code);
        }
        use blood::Kind;
        let mut out = Vec::new();
        blood::scan(code, |range, token| {
            let kind = match token {
                Kind::Keyword => Syntax::Keyword,
                Kind::Type => Syntax::Type,
                Kind::Function => Syntax::Function,
                Kind::Property => Syntax::Property,
                Kind::Attribute => Syntax::Attribute,
                Kind::String => Syntax::String,
                Kind::Number => Syntax::Number,
                Kind::Comment => Syntax::Comment,
                Kind::Operator => Syntax::Operator,
                Kind::Punctuation => Syntax::Punctuation,
            };
            out.push((range, Paint::Kind(kind)));
        });
        out
    })
}

pub fn highlight(lang: Option<&str>, code: &str) -> Rc<[Highlight]> {
    highlighter().highlight(lang, code)
}