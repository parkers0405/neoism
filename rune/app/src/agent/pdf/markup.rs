//! Flatten the reader's marks into an incremental PDF revision. The original
//! streams (including text, fonts and images) stay intact and searchable.
use std::{collections::BTreeMap, sync::Arc};

use hayro::{hayro_syntax::{Pdf, page::Page}, kurbo::Affine};
use lopdf::{
    Dictionary, Document, Encoding, IncrementalDocument, Object, ObjectId, Stream, StringFormat,
    content::{Content, Operation}, dictionary,
};

use super::Mark;

const READ_ERROR: &str = "Could not read the source PDF for export";
const WRITE_ERROR: &str = "Could not create the annotated PDF";
const MARK_ERROR: &str = "A PDF mark has an invalid page or rectangle";
const NOTE_COLUMNS: usize = 86;
const NOTE_ROWS: usize = 48;

pub(super) fn annotated_copy(bytes: Vec<u8>, marks: &[Mark]) -> Result<Vec<u8>, &'static str> {
    if marks.is_empty() {
        return Ok(bytes);
    }
    let original = Document::load_mem(&bytes).map_err(|_| READ_ERROR)?;
    if original.xref_start == 0 || original.is_encrypted() {
        return Err(READ_ERROR);
    }
    let bytes = Arc::new(bytes);
    let preview = Pdf::new(bytes.clone()).map_err(|_| READ_ERROR)?;

    let mut by_page = BTreeMap::<usize, Vec<(&Mark, Option<usize>)>>::new();
    let mut notes = Vec::new();
    for mark in marks {
        let number = if mark.comment.trim().is_empty() {
            None
        } else {
            notes.push(mark);
            Some(notes.len())
        };
        if mark.color.is_some() || number.is_some() {
            by_page.entry(mark.page).or_default().push((mark, number));
        }
    }
    let mut update = Document::new_from_prev(&original);
    // This offset describes only the previous hybrid xref section, not ours.
    update.trailer.remove(b"XRefStm");
    let font = if notes.is_empty() { None } else {
        Some(update.try_add_object(dictionary! {
            "Type" => Object::Name(b"Font".to_vec()), "Subtype" => Object::Name(b"Type1".to_vec()),
            "BaseFont" => Object::Name(b"Courier".to_vec()), "Encoding" => Object::Name(b"WinAnsiEncoding".to_vec()),
        }).map_err(|_| WRITE_ERROR)?)
    };
    let state = if marks.iter().any(|mark| mark.color.is_some()) {
        enable_transparency(&original, &mut update).map_err(|_| WRITE_ERROR)?;
        Some(update.try_add_object(dictionary! {
            "Type" => Object::Name(b"ExtGState".to_vec()), "ca" => 0.4, "BM" => Object::Name(b"Multiply".to_vec()),
        }).map_err(|_| WRITE_ERROR)?)
    } else { None };

    for (index, marks) in by_page {
        let page = preview.pages().get(index).ok_or(MARK_ERROR)?;
        // Match the actual preview page, even if the parsers walk a repaired page tree differently.
        let id = page.raw().obj_id().ok_or(READ_ERROR)?;
        let id = (id.obj_number, u16::try_from(id.gen_number).map_err(|_| READ_ERROR)?);
        overlay(&original, &mut update, id, page, &marks, font, state)?;
    }
    if let Some(font) = font {
        append_notes(&original, &mut update, font, &notes, preview.pages().len())
            .map_err(|_| WRITE_ERROR)?;
    }
    drop(preview);
    let bytes = Arc::unwrap_or_clone(bytes);
    if update.objects.is_empty() {
        return Ok(bytes);
    }
    let mut output = Vec::with_capacity(bytes.len());
    let mut incremental = IncrementalDocument::create_from(bytes, original);
    incremental.new_document = update;
    incremental.save_to(&mut output).map_err(|_| WRITE_ERROR)?;
    Ok(output)
}

fn enable_transparency(original: &Document, update: &mut Document) -> lopdf::Result<()> {
    // Transparency is a PDF 1.4 feature. An incremental revision can only raise
    // the version through the catalog, not by editing the existing file header.
    let version = |s: &str| -> Option<(u32, u32)> {
        let (major, minor) = s.split_once('.')?;
        Some((major.parse().ok()?, minor.parse().ok()?))
    };
    if version(&original.version) >= Some((1, 4)) {
        return Ok(());
    }
    let mut catalog = original.catalog()?.clone();
    let declared = catalog.get_deref(b"Version", original).and_then(Object::as_name).ok()
        .and_then(|name| std::str::from_utf8(name).ok()).and_then(version);
    if declared < Some((1, 4)) {
        catalog.set("Version", Object::Name(b"1.4".to_vec()));
        update.set_object(original.trailer.get(b"Root")?.as_reference()?, catalog);
    }
    Ok(())
}

fn overlay(
    original: &Document, update: &mut Document, id: ObjectId, page: &Page<'_>,
    marks: &[(&Mark, Option<usize>)], font: Option<ObjectId>, state: Option<ObjectId>,
) -> Result<(), &'static str> {
    let (w, h) = page.render_dimensions();
    let (w, h) = (f64::from(w), f64::from(h));
    // Draw in preview-sized, y-up coordinates (so text is upright), then map
    // back to PDF user space using the inverse of Hayro's actual raster transform.
    let transform = Affine::new(page.initial_transform(true).as_coeffs()).inverse()
        * Affine::new([1.0, 0.0, 0.0, -1.0, 0.0, h]);
    let matrix = transform.as_coeffs();
    if !matrix.iter().chain([&w, &h]).all(|v| v.is_finite()) || w <= 0.0 || h <= 0.0 {
        return Err(MARK_ERROR);
    }

    let mut dict = original.get_dictionary(id).map_err(|_| READ_ERROR)?.clone();
    let (direct, indirect) = original.get_page_resources(id).map_err(|_| READ_ERROR)?;
    let mut resources = match (direct, indirect.first()) {
        (Some(resources), _) => resources.clone(),
        (None, Some(id)) => original.get_dictionary(*id).map_err(|_| READ_ERROR)?.clone(),
        _ => Dictionary::new(),
    };
    let font_name = match font.filter(|_| marks.iter().any(|(_, n)| n.is_some())) {
        Some(font) => Some(add_resource(original, &mut resources, b"Font", "NeoNote", font).map_err(|_| READ_ERROR)?),
        None => None,
    };
    let state_name = match state.filter(|_| marks.iter().any(|(mark, _)| mark.color.is_some())) {
        Some(state) => Some(add_resource(original, &mut resources, b"ExtGState", "NeoHighlight", state).map_err(|_| READ_ERROR)?),
        None => None,
    };

    let mut ops = vec![op("Q"), op("n"), op("q"), Operation::new("cm", numbers(matrix))];
    let mut badges = Vec::new();
    for &(mark, number) in marks {
        let mut anchor = None;
        if let (Some([r, g, b]), Some(state)) = (mark.color, &state_name) {
            ops.extend([op("q"), Operation::new("gs", vec![Object::Name(state.clone())]),
                Operation::new("rg", numbers([r, g, b].map(|v| f64::from(v) / 255.0)))]);
        }
        for &rect in &mark.rects {
            let [l, t, r, b] = rect.map(f64::from);
            if !rect.iter().all(|v| (0.0..=1.0).contains(v)) || l >= r || t >= b {
                return Err(MARK_ERROR);
            }
            anchor.get_or_insert((l * w, (1.0 - t) * h));
            if mark.color.is_some() {
                ops.push(Operation::new("re", numbers([l * w, (1.0 - b) * h, (r - l) * w, (b - t) * h])));
            }
        }
        if mark.color.is_some() {
            ops.extend([op("f"), op("Q")]);
        }
        if let Some(number) = number {
            let (x, top) = anchor.ok_or(MARK_ERROR)?;
            badges.push((number, x, top));
        } else if anchor.is_none() {
            return Err(MARK_ERROR);
        }
    }
    if let Some(font) = &font_name {
        // Draw badges last, so a highlight cannot tint another mark's number.
        let mut placed = Vec::<[f64; 4]>::new();
        for (number, x, top) in badges {
            let label = format!("[{number}]");
            let unit_width = label.len() as f64 * 0.6 + 0.4;
            let size = 9.0_f64.min(w / unit_width).min(h / 1.25);
            let (bw, bh) = (size * unit_width, size * 1.25);
            let x = x.min(w - bw).max(0.0);
            let preferred = if top + bh <= h { top } else { (top - bh).max(0.0) };
            let y = std::iter::once(preferred).chain((1..=placed.len()).flat_map(|step| {
                let offset = step as f64 * (bh + 1.0);
                [preferred + offset, preferred - offset]
            })).find(|&y| {
                y >= 0.0 && y + bh <= h && placed.iter().all(|&[l, b, r, t]| {
                    x + bw <= l || x >= r || y + bh <= b || y >= t
                })
            }).unwrap_or(preferred);
            placed.push([x, y, x + bw, y + bh]);
            ops.extend([Operation::new("rg", numbers([0.10, 0.20, 0.36])),
                Operation::new("re", numbers([x, y, bw, bh])), op("f"),
                Operation::new("g", numbers([1.0]))]);
            text(&mut ops, font, size, x + size * 0.2, y + size * 0.31, label.into_bytes(), None);
        }
    }
    ops.push(op("Q"));

    // Isolate the original streams as one unit: they can share state across
    // stream boundaries. The overlay must not inherit their CTM or clipping.
    let contents = (|| -> lopdf::Result<Vec<Object>> {
        let mut contents = match dict.get(b"Contents") {
            Ok(contents) => match original.dereference(contents)? {
                (_, Object::Array(streams)) => streams.clone(),
                (_, Object::Null) => Vec::new(),
                _ => vec![contents.clone()],
            },
            Err(_) => Vec::new(),
        };
        let start = update.try_add_object(Stream::new(Dictionary::new(), b"q\n".to_vec()))?;
        contents.insert(0, Object::Reference(start));
        contents.push(Object::Reference(add_stream(update, ops)?));
        Ok(contents)
    })().map_err(|_| WRITE_ERROR)?;
    dict.set("Contents", contents);
    dict.set("Resources", resources);
    update.set_object(id, dict);
    Ok(())
}

fn add_resource(
    original: &Document, resources: &mut Dictionary, kind: &[u8], prefix: &str, id: ObjectId,
) -> lopdf::Result<Vec<u8>> {
    // Local copies avoid altering resources shared with other pages.
    let mut group = if resources.has(kind) {
        match resources.get_deref(kind, original)? {
            Object::Null => Dictionary::new(),
            object => object.as_dict()?.clone(),
        }
    } else { Dictionary::new() };
    let mut name = prefix.as_bytes().to_vec();
    for suffix in 1.. {
        if !group.has(&name) { break; }
        name = format!("{prefix}{suffix}").into_bytes();
    }
    group.set(name.clone(), Object::Reference(id));
    resources.set(kind, group);
    Ok(name)
}

fn append_notes(
    original: &Document, update: &mut Document, font: ObjectId, notes: &[&Mark], page_count: usize,
) -> lopdf::Result<()> {
    let root = original.catalog()?.get(b"Pages")?.as_reference()?;
    let mut tree = original.get_dictionary(root)?.clone();
    let mut kids = tree.get_deref(b"Kids", original)?.as_array()?.clone();
    let mut rows = Vec::new();
    for (i, mark) in notes.iter().enumerate() {
        let title = format!("[{}] Page {}", i + 1, mark.page + 1);
        rows.push((title.into_bytes(), None));
        for line in mark.comment.trim().lines() {
            wrap_note(line, &mut rows);
        }
        rows.push((Vec::new(), None));
    }
    for (i, rows) in rows.chunks(NOTE_ROWS).enumerate() {
        let heading = if i == 0 { "PDF notes".to_string() } else { format!("PDF notes (continued {})", i + 1) };
        let mut ops = Vec::new();
        text(&mut ops, b"Note", 19.0, 48.0, 744.0, heading.into_bytes(), None);
        for (row, (visible, actual)) in rows.iter().enumerate() {
            if !visible.is_empty() {
                text(&mut ops, b"Note", 10.0, 48.0, 716.0 - row as f64 * 14.0, visible.clone(), actual.as_deref());
            }
        }
        let content = add_stream(update, ops)?;
        let bounds: Vec<Object> = [0, 0, 612, 792].into_iter().map(Object::from).collect();
        let page = update.try_add_object(dictionary! {
            "Type" => Object::Name(b"Page".to_vec()), "Parent" => Object::Reference(root),
            "MediaBox" => bounds.clone(), "CropBox" => bounds, "Rotate" => 0,
            "Resources" => dictionary! { "Font" => dictionary! { "Note" => Object::Reference(font) } },
            "Contents" => Object::Reference(content),
        })?;
        kids.push(Object::Reference(page));
    }
    tree.set("Kids", kids);
    tree.set("Count", (page_count + rows.len().div_ceil(NOTE_ROWS)) as i64);
    update.set_object(root, tree);
    Ok(())
}

fn wrap_note(line: &str, rows: &mut Vec<(Vec<u8>, Option<String>)>) {
    // Courier is a PDF standard font, available even without system fonts.
    // Use visible escapes for unsupported glyphs and preserve the original
    // characters with ActualText for readers that support text replacement.
    let mut visible = Vec::new();
    let mut actual = String::new();
    let mut escaped = false;
    let mut flush = |visible: &mut Vec<u8>, actual: &mut String, escaped: &mut bool| {
        rows.push((std::mem::take(visible), escaped.then(|| std::mem::take(actual))));
        actual.clear();
        *escaped = false;
    };
    let encoding = Encoding::SimpleEncoding(b"WinAnsiEncoding");
    for word in line.split_inclusive(char::is_whitespace) {
        let glyphs: Vec<_> = word.chars().map(|ch| {
            let mut utf8 = [0; 4];
            let bytes = if ch.is_whitespace() { vec![b' '] } else if ch.is_control() { Vec::new() }
                else { encoding.string_to_bytes(ch.encode_utf8(&mut utf8)) };
            let missing = bytes.is_empty();
            (ch, if missing { format!("\\u{{{:X}}}", ch as u32).into_bytes() } else { bytes }, missing)
        }).collect();
        if !visible.is_empty() && visible.len() + glyphs.iter().map(|(_, bytes, _)| bytes.len()).sum::<usize>() > NOTE_COLUMNS {
            flush(&mut visible, &mut actual, &mut escaped);
        }
        for (ch, bytes, missing) in glyphs {
            if visible.len() + bytes.len() > NOTE_COLUMNS {
                flush(&mut visible, &mut actual, &mut escaped);
            }
            visible.extend(bytes);
            actual.push(ch);
            escaped |= missing;
        }
    }
    flush(&mut visible, &mut actual, &mut escaped);
}

fn op(name: &str) -> Operation { Operation::new(name, Vec::new()) }

fn numbers<const N: usize>(values: [f64; N]) -> Vec<Object> {
    values.into_iter().map(Object::from).collect()
}

fn text(ops: &mut Vec<Operation>, font: &[u8], size: f64, x: f64, y: f64, visible: Vec<u8>, actual: Option<&str>) {
    if let Some(actual) = actual {
        ops.push(Operation::new("BDC", vec![Object::Name(b"Span".to_vec()),
            dictionary! { "ActualText" => lopdf::text_string(actual) }.into()]));
    }
    ops.extend([op("BT"), Operation::new("Tf", vec![Object::Name(font.to_vec()), size.into()]),
        Operation::new("Td", numbers([x, y])),
        Operation::new("Tj", vec![Object::String(visible, StringFormat::Hexadecimal)]), op("ET")]);
    if actual.is_some() { ops.push(op("EMC")); }
}

fn add_stream(update: &mut Document, operations: Vec<Operation>) -> lopdf::Result<ObjectId> {
    // A leading newline terminates even an original stream ending in a comment.
    let mut bytes = vec![b'\n'];
    bytes.extend(Content { operations }.encode()?);
    bytes.push(b'\n');
    update.try_add_object(Stream::new(Dictionary::new(), bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_keeps_text_and_flattens_marks_on_a_rotated_crop() {
        let mut source = Document::with_version("1.4");
        let root = source.new_object_id();
        let resources = dictionary! { "Font" => dictionary! {
            "F" => dictionary! { "Type" => Object::Name(b"Font".to_vec()),
                "Subtype" => Object::Name(b"Type1".to_vec()), "BaseFont" => Object::Name(b"Courier".to_vec()) },
        } };
        let content = source.add_object(Stream::new(Dictionary::new(), b"BT /F 10 Tf 33 66 Td (Original text) Tj ET".to_vec()));
        let page = source.add_object(dictionary! {
            "Type" => Object::Name(b"Page".to_vec()), "Parent" => Object::Reference(root),
            "Contents" => Object::Reference(content),
        });
        source.set_object(root, dictionary! {
            "Type" => Object::Name(b"Pages".to_vec()), "Kids" => vec![Object::Reference(page)], "Count" => 1,
            "MediaBox" => numbers([0.0, 0.0, 300.0, 200.0]),
            "CropBox" => numbers([20.0, 30.0, 220.0, 130.0]), "Rotate" => 90,
            "Resources" => resources,
        });
        let catalog = source.add_object(dictionary! { "Type" => Object::Name(b"Catalog".to_vec()), "Pages" => Object::Reference(root) });
        source.trailer.set("Root", Object::Reference(catalog));
        let mut bytes = Vec::new();
        source.save_to(&mut bytes).unwrap();
        let marks = [Mark { page: 0, rects: vec![[0.25, 0.25, 0.5, 0.5]],
            color: Some([255, 209, 36]), comment: "Check this value.".into() }];
        let marked = annotated_copy(bytes.clone(), &marks).unwrap();
        assert!(marked.starts_with(&bytes));
        let output = Document::load_mem(&marked).unwrap();
        let pages = output.get_pages();
        assert_eq!(pages.len(), 2);
        assert!(output.extract_text(&[1]).unwrap().contains("Original text"));
        assert!(output.extract_text(&[2]).unwrap().contains("Check this value."));
        assert!(!output.get_dictionary(page).unwrap().has(b"Annots"));

        let ops = output.get_and_decode_page_content(page).unwrap().operations;
        assert!(ops.iter().any(|op| op.operator == "Tj" && op.operands[0].as_str().unwrap() == b"[1]"));
        let numeric = |name| ops.iter().find(|op| op.operator == name).unwrap().operands.iter()
            .map(|v| v.as_float_f64().unwrap()).collect::<Vec<_>>();
        assert_eq!(numeric("cm"), vec![0.0, 1.0, -1.0, 0.0, 220.0, 30.0]);
        assert_eq!(numeric("re"), vec![25.0, 100.0, 25.0, 50.0]);
        assert!(ops.iter().any(|op| op.operator == "gs"));
        assert!(ops.iter().any(|op| op.operator == "f"));
    }
}