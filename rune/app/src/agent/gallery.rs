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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neo_separates_single_and_inline_photos_but_preserves_examples() {
        let (text, photos) = separate_photos("![A](a)\n\nSee ![B](b) and `![C](c)`");
        assert_eq!(text.trim(), "See  and `![C](c)`");
        assert_eq!(photos.len(), 2);
        assert_eq!(photos[1].caption, "B");
        assert!(separate_photos("![A](a)").0.is_empty());
        assert_eq!(separate_photos("![Town](town.png \"Sunset\")").1[0].caption, "Town — Sunset");
    }

    #[test]
    fn neo_stack_swipes_or_scrolls_and_opens_the_selected_member() {
        use crate::app::App;
        use rune::TouchPhase::{Cancelled, Ended, Moved, Started};
        let mut app = App::new_surface(String::new());
        app.images = Some(rune::ImageCache::new(std::sync::Arc::new(|| {})));
        scene(&mut app);
        app.sessions.get_mut("assistant-gallery").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into();
        let mut rt = rune::Runtime::new(app, |a: &App, _| {
            let source = &a.sessions["assistant-gallery"].messages[0].text;
            let (_, photos) = separate_photos(source);
            rune::col().w_full().h_full().scroll(rune::ScrollSpec { stick_bottom: false })
                .child(view(a, "test", &photos, &a.markdown_images(source), 300.0))
                .child(rune::el().key("after").size(300.0, 2.0))
                .child(rune::el().size(300.0, 900.0))
        }, (390.0, 620.0), rune::Env::default());
        rt.frame(1.0 / 60.0);
        let (x, y) = rt.find("photo-stack:test").unwrap();
        assert!(!rt.elements().iter().any(|e| e.text.as_deref() == Some("1 / 3")));
        assert!((rt.find("after").unwrap().1 - 2.0 * y - 1.0).abs() < 1.0, "no counter row");
        for (time, dx, dy, end) in [(1., -84., 8., Ended), (2., -90., 0., Cancelled), (3., 30., 0., Ended), (4., 9., -68., Ended)] {
            rt.touch(1, Started, x, y, time);
            rt.touch(1, Moved, x + dx, y + dy, time + 0.1);
            rt.touch(1, end, x + dx, y + dy, time + 0.4);
            rt.frame(1.0 / 60.0);
            assert!(rt.state.attach.preview.is_none());
            let shifted = y - rt.find("photo-stack:test").unwrap().1;
            if dy < 0.0 { assert!(shifted > 40.0); } else { assert!(shifted.abs() < 1.0); }
        }
        let (x, y) = rt.find("photo-stack:test").unwrap();
        rt.touch(1, Started, x, y, 5.0);
        rt.touch(1, Ended, x, y, 5.05);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.attach.preview.as_ref().unwrap().name, "Woodland");
    }

    #[test]
    fn neo_photo_keeps_its_preview_name_but_only_draws_it_on_failure() {
        use crate::app::App;
        for neo in [false, true] {
            let mut app = App::new_surface(String::new());
            app.images = Some(rune::ImageCache::new(std::sync::Arc::new(|| {})));
            scene(&mut app);
            if neo { app.sessions.get_mut("assistant-gallery").unwrap().selection.get_or_insert_with(Default::default).agent = "neo".into(); }
            let mut rt = rune::Runtime::new(app, |a: &App, _: &mut rune::Cx<App>| {
                let source = &a.sessions["assistant-gallery"].messages[0].text;
                let (_, photos) = separate_photos(source);
                let images = a.markdown_images(source);
                rune::col().child(view(a, "loaded", &photos[..1], &images, 300.0))
                    .child(view(a, "missing", &photos[1..2], &Default::default(), 300.0))
            }, (390.0, 844.0), rune::Env::default());
            for _ in 0..30 { rt.frame(1.0 / 60.0); }
            let visible = |s: &str| rt.elements().iter().any(|e| e.text.as_deref() == Some(s));
            assert_eq!(visible("Town"), !neo);
            assert!(visible("Image unavailable") && visible("Woodland"));
            let (x, y) = rt.find("photo-stack:loaded").unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.state.attach.preview.as_ref().unwrap().name, "Town");
        }
    }

    #[test]
    fn consecutive_images_group_without_swallowing_prose_or_captions() {
        let source = "## Screenshots\n\n![Town](town.png)\n\n![Woods](woods.png)\n\nCaption stays here.\n\n### Inventory\n\n![Bag](bag.png)\n\nDone.";
        let parts = parts(source);
        assert_eq!(parts.len(), 3);
        assert!(matches!(parts[0], Part::Text("## Screenshots\n\n")));
        let Part::Photos { photos, .. } = &parts[1] else { panic!("gallery") };
        assert_eq!(photos.iter().map(|p| p.caption.as_str()).collect::<Vec<_>>(), ["Town", "Woods"]);
        assert!(matches!(parts[2], Part::Text(text) if text.contains("Caption stays here.") && text.contains("### Inventory") && text.contains("![Bag](bag.png)")));
    }

    #[test]
    fn reference_urls_alt_formatting_and_titles_are_preserved() {
        let source = "![Town **view**][town]\n\n![Inventory](bag.png \"Bag contents\")\n\n[town]: evidence/latest-walkthrough/town.png\n";
        let grouped = parts(source);
        let Part::Photos { photos, .. } = &grouped[0] else { panic!("gallery") };
        assert_eq!(photos[0].source, "evidence/latest-walkthrough/town.png");
        assert_eq!(photos[0].caption, "Town view");
        assert_eq!(photos[1].caption, "Inventory — Bag contents");
    }

    #[test]
    fn code_inline_images_lists_and_headings_do_not_become_a_stack() {
        for source in ["Text ![a](a.png) ![b](b.png)", "`![a](a.png) ![b](b.png)`", "```md\n![a](a.png)\n![b](b.png)\n```", "- ![a](a.png)\n- ![b](b.png)", "![a](a.png)\n\n## Next\n\n![b](b.png)", "> ![a](a.png)\n> ![b](b.png)"] {
            assert!(parts(source).iter().all(|p| matches!(p, Part::Text(_))), "{source}");
        }
        assert!(matches!(&parts("![a](a.png) ![b](b.png)")[0], Part::Photos { photos, .. } if photos.len() == 2));
    }
}