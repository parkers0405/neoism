//! Inline media shares the asynchronous agent image cache. Each image is a virtual
//! row belonging to its source line; surrounding prose retains its source stops.
use super::*;

pub(super) struct Row {
    pub source: usize,
    pub width: f32,
    pub height: f32,
    image: Option<rune::Image>,
    label: String,
}

#[derive(Debug)]
struct Source { offset: usize, end: usize, src: String, width: Option<f32> }

fn sources(raw: &str) -> Vec<Source> {
    if !raw.contains("![") { return Vec::new(); }
    use pulldown_cmark::{Event, Parser, Tag};
    let mut out = Vec::new();
    let mut excluded = Vec::new();
    for (event, range) in Parser::new(raw).into_offset_iter() {
        match event {
            Event::Start(Tag::Image { dest_url, .. }) => {
                excluded.push(range.clone());
                out.push(Source { offset: range.start, end: range.end, src: dest_url.into_string(), width: None });
            }
            Event::Code(_) | Event::InlineHtml(_) | Event::Html(_) | Event::Start(Tag::CodeBlock(_)) => excluded.push(range),
            _ => {}
        }
    }
    // Obsidian embeds are line-local. A numeric suffix is a requested width, not
    // part of the filename. Code/standard-image ranges are never interpreted twice.
    for (offset, _) in raw.match_indices("![[") {
        if excluded.iter().any(|r| r.contains(&offset)) || raw.as_bytes()[..offset].iter().rev().take_while(|&&b| b == b'\\').count() % 2 == 1 { continue; }
        let Some(end) = raw[offset + 3..].find("]]") else { continue };
        let inner = &raw[offset + 3..offset + 3 + end];
        let (src, width) = inner.rsplit_once('|').map_or((inner, None), |(src, size)| (src, size.parse::<f32>().ok().filter(|n| n.is_finite() && *n > 0.0)));
        out.push(Source { offset, end: offset + 3 + end + 2, src: src.to_owned(), width });
    }
    out.sort_by_key(|s| s.offset);
    out
}

/// Projection and rendering agree on exactly which source spans own image rows.
/// In particular, code, escapes and malformed Markdown never disappear merely
/// because they resemble an embed. No image loading is needed for projection.
pub(super) fn spans(raw: &str) -> Vec<Range<usize>> {
    sources(raw).into_iter().map(|source| source.offset..source.end).collect()
}

pub(super) fn rows(app: &App, buffer: &Buffer, raw: &str, width: f32) -> Vec<Row> {
    let note = std::path::Path::new(&buffer.path);
    let note = if note.is_absolute() { note.to_path_buf() } else { std::path::Path::new(&app.cwd).join(note) };
    let base = note.parent().and_then(|p| p.to_str()).unwrap_or("");
    sources(raw).into_iter().map(|source| {
        let image = app.markdown_image_at(&source.src, base);
        let size = image.as_ref().and_then(|i| i.size());
        let max = source.width.unwrap_or(width).min(width).max(1.0);
        let (w, h) = size.map_or((max, 48.0 * app.ty.scale()), |[w, h]| {
            let fit = max.min(w as f32);
            (fit, fit * h as f32 / (w as f32).max(1.0))
        });
        let label = if source.src.starts_with("data:") { "Embedded image".to_owned() } else { source.src.chars().take(160).collect() };
        Row { source: source.offset, width: w, height: h, image, label }
    }).collect()
}

pub(super) fn view(app: &App, row: &Row) -> El {
    let frame = el().w(row.width).h(row.height);
    if let Some(image) = &row.image && image.size().is_some() {
        frame.pixels_fit(image.pixels(), rune::SurfaceFit::Fit)
    } else {
        let loading = row.image.as_ref().is_some_and(|i| !i.is_ready());
        frame.fill(rgb(app.pal.surface)).padding(8.0 * app.ty.scale())
            .child(rune::text(format!("{}: {}", if loading { "Loading image" } else { "Image unavailable" }, row.label))
                .font(app.ty.body()).color(rgb(app.pal.muted)).wrap())
    }
}