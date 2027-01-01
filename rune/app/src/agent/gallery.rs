//! Only adjacent, top-level image-only paragraphs form a gallery. Text is never moved.
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use std::ops::Range;

#[derive(Debug)]
pub(super) struct Photo {
    pub source: String,
    pub caption: String,
}

pub(super) fn separate_photos(source: &str) -> (std::borrow::Cow<'_, str>, Vec<Photo>) {
    let mut photos = Vec::new();
    let mut text = String::new();
    let mut cursor = 0;
    let mut alt = String::new();
    let mut image = None;
    let mut in_table = false;
    for (event, range) in Parser::new_ext(source, pulldown_cmark::Options::ENABLE_TABLES).into_offset_iter() {
        match event {
            Event::Start(Tag::Table(_)) => in_table = true,
            Event::End(TagEnd::Table) => in_table = false,
            _ if in_table => continue,
            Event::Start(Tag::Image { dest_url, title, .. }) if image.is_none() => {
                image = Some((range, dest_url, title));
                alt.clear();
            }
            Event::Text(s) | Event::Code(s) if image.is_some() => alt.push_str(&s),
            Event::End(TagEnd::Image) => {
                if let Some((span, url, title)) = image.take() {
                    text.push_str(&source[cursor..span.start]);
                    cursor = span.end;
                    let caption = if alt.is_empty() { title.into_string() }
                        else if title.is_empty() || title.as_ref() == alt { std::mem::take(&mut alt) }
                        else { format!("{alt} — {title}") };
                    photos.push(Photo { source: url.into_string(), caption });
                }
            }
            _ => (),
        }
    }
    if photos.is_empty() { return (source.into(), photos); }
    text.push_str(&source[cursor..]);
    (text.into(), photos)
}

#[derive(Debug)]
pub(super) enum Part<'a> {
    Text(&'a str),
    Photos { range: Range<usize>, photos: Vec<Photo> },
}

pub(super) fn parts(source: &str) -> Vec<Part<'_>> {
    let mut paragraphs: Vec<(Range<usize>, Vec<Photo>)> = Vec::new();
    let mut depth = 0usize;
    let mut candidate: Option<(Range<usize>, Vec<Photo>, bool)> = None;
    let mut image = false;
    let mut alt = String::new();
    for (event, range) in Parser::new(source).into_offset_iter() {
        match event {
            Event::Start(Tag::Paragraph) if depth == 0 => {
                candidate = Some((range, Vec::new(), true));
                depth += 1;
            }
            Event::Start(tag) => {
                if let Some((_, photos, valid)) = &mut candidate {
                    if let Tag::Image { dest_url, title, .. } = tag {
                        if depth != 1 { *valid = false; }
                        photos.push(Photo { source: dest_url.into_string(), caption: title.into_string() });
                        alt.clear();
                        image = true;
                    } else if !image { *valid = false; }
                }
                depth += 1;
            }
            Event::End(end) => {
                depth = depth.saturating_sub(1);
                if end == TagEnd::Image {
                    image = false;
                    if let Some((_, photos, _)) = &mut candidate && let Some(photo) = photos.last_mut() && !alt.is_empty() {
                        photo.caption = if photo.caption.is_empty() || photo.caption == alt { alt.clone() }
                            else { format!("{alt} — {}", photo.caption) };
                    }
                }
                if end == TagEnd::Paragraph && depth == 0 {
                    if let Some((mut span, photos, true)) = candidate.take() {
                        span.end = range.end;
                        if !photos.is_empty() { paragraphs.push((span, photos)); }
                    }
                }
            }
            Event::Text(text) | Event::Code(text) => {
                if let Some((_, _, valid)) = &mut candidate {
                    if image {
                        alt.push_str(&text);
                    } else if !text.trim().is_empty() { *valid = false; }
                }
            }
            Event::SoftBreak | Event::HardBreak => if image { alt.push(' '); },
            _ => if let Some((_, _, valid)) = &mut candidate { *valid = false; },
        }
    }
    let mut groups: Vec<(Range<usize>, Vec<Photo>)> = Vec::new();
    for (range, photos) in paragraphs {
        if let Some((previous, members)) = groups.last_mut()
            && source[previous.end..range.start].trim().is_empty() {
            previous.end = range.end;
            members.extend(photos);
        } else { groups.push((range, photos)); }
    }
    let mut result = Vec::new();
    let mut start = 0;
    for (range, photos) in groups.into_iter().filter(|(_, photos)| photos.len() > 1) {
        if start < range.start { result.push(Part::Text(&source[start..range.start])); }
        start = range.end;
        result.push(Part::Photos { range, photos });
    }
    if start < source.len() { result.push(Part::Text(&source[start..])); }
    result
}

pub(super) fn view(app: &crate::app::App, key: &str, photos: &[Photo], images: &std::collections::HashMap<String, rune::Image>, width: f32) -> rune::El {
    // Member identity, not URL identity: repeated sources may have distinct captions.
    let gallery = photos.iter().enumerate().map(|(index, photo)| app.gallery_preview(
        format!("{key}:member:{index}"), photo.caption.clone(), images.get(&photo.source).cloned())).collect();
    let decoded = photos.iter().map(|photo| images.get(&photo.source).cloned()).collect();
    super::attach::photo_stack(app, key, gallery, decoded, width, true)
}

pub(crate) fn scene(app: &mut crate::app::App) {
    use base64::Engine as _;
    use image::ImageEncoder as _;
    let mut urls = Vec::new();
    for color in [[57, 106, 130, 255], [65, 110, 76, 255], [145, 105, 60, 255]] {
        let pixels = image::RgbaImage::from_pixel(320, 200, image::Rgba(color));
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png).write_image(pixels.as_raw(), 320, 200, image::ExtendedColorType::Rgba8).unwrap();
        urls.push(format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png)));
    }
    let source = format!("## Screenshots\n\n![Town]({})\n\n![Woodland]({})\n\n![Inventory]({})\n\nAll three captures are available above.\n\n### Notes\n\nThe surrounding prose stays in place.", urls[0], urls[1], urls[2]);
    for image in app.markdown_images(&source).values() { let _ = image.wait(); }
    app.load_fixture("assistant-gallery", "Screenshots", &serde_json::json!([{
        "id":"assistant-gallery", "role":"Assistant", "kind":"Assistant", "text":source,
    }]).to_string());
}