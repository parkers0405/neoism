//! Assistant pipe tables share one inset, rounded viewport across header and body.
//! Columns grow to fill spare room but never shrink to fit a narrow message.
//!
//! A table wider than the message keeps its columns and scrolls sideways (a trackpad swipe,
//! or Shift with a wheel). While the pointer is over it, a scroll bar shows along its bottom
//! edge, and when the table runs on under the composer the bar stays just above the composer
//! instead (`render_markdown_horizontal_scrollbar`: it sticks to the bottom of the block's
//! visible part), so a long table can always be dragged sideways.

use crate::app::App;
use crate::ui::theme::rgb;
use rune::{El, Tx, WheelEvent, col, el, row};
use rune_kit::markdown::{Markdown, MarkdownStyle};

const ROW_PAD_Y: f32 = 6.0;
const CELL_PAD_X: f32 = 9.0;
const BLOCK_PAD_Y: f32 = 4.0;
/// The scroll bar's grab strip and its rail (`MARKDOWN_HORIZONTAL_SCROLLBAR_H`, `rail_h`).
const BAR_H: f32 = 16.0;
const RAIL_H: f32 = 5.0;
/// The shortest draggable thumb.
const THUMB_MIN: f32 = 30.0;

/// Keep diagonal noise from changing axes halfway through a trackpad gesture or its coast.
#[derive(Default)]
pub struct ScrollGesture {
    key: String,
    horizontal: Option<bool>,
    pending: [f32; 2],
    last: Option<std::time::Instant>,
}

impl ScrollGesture {
    pub(crate) fn wheel(&mut self, key: &str, mut e: WheelEvent, now: std::time::Instant) -> Option<(bool, WheelEvent)> {
        if !e.precise { return Some((e.mods.shift, e)); }
        let fresh = e.phase == rune::GesturePhase::Began || self.key != key
            || (!e.momentum && self.last.is_some_and(|last| now.duration_since(last).as_millis() > 180));
        if fresh {
            self.key = key.to_owned();
            self.horizontal = None;
            self.pending = [0.0; 2];
        }
        self.last = Some(now);
        if self.horizontal.is_none() {
            self.pending[0] += e.dx;
            self.pending[1] += e.dy;
            // Gather a few points before choosing an axis; initial contact can be noisy.
            if self.pending[0].abs().max(self.pending[1].abs()) < 3.0 { return None; }
            self.horizontal = Some(self.pending[0].abs() > self.pending[1].abs());
            [e.dx, e.dy] = std::mem::take(&mut self.pending);
        }
        let horizontal = self.horizontal.unwrap();
        if horizontal { e.dy = 0.0; } else { e.dx = 0.0; }
        Some((horizontal, e))
    }
}

/// The thumb for a `viewport` wide view of `content`: (its width, how far it travels along a
/// `track` wide rail), as `markdown_horizontal_scrollbar_geometry` sizes it.
pub(crate) fn thumb(track: f32, viewport: f32, content: f32, s: f32) -> (f32, f32) {
    let w = (track * (viewport / content)).clamp((THUMB_MIN * s).min(track), track);
    (w, (track - w).max(0.0))
}

// The Markdown editor still uses fixed-pitch column budgets.
pub(crate) fn column_widths(rows: &[Vec<String>], width: f32, s: f32, advance: f32) -> Vec<f32> {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let mut widths: Vec<f32> = (0..columns).map(|c| {
        let longest = rows.iter().filter_map(|r| r.get(c)).map(|t| t.chars().count()).max().unwrap_or(0);
        (longest as f32 * advance + 28.0 * s).clamp(320.0 * s, 520.0 * s)
    }).collect();
    let total: f32 = widths.iter().sum();
    if total < width {
        let extra = (width - total) / columns as f32;
        for w in &mut widths { *w += extra; }
    }
    widths
}

#[derive(Debug, PartialEq)]
pub struct Table {
    rows: Vec<Vec<String>>,
    align: Vec<rune::Align>,
}

/// A run of assistant markdown: prose (rendered as markdown) or a pipe table.
#[derive(Debug, PartialEq)]
pub enum Segment<'a> {
    Text(&'a str),
    Table(Table),
}

fn cells(line: &str) -> Vec<String> {
    let line = line.trim();
    let line = line.strip_prefix('|').unwrap_or(line);
    let line = line.strip_suffix('|').unwrap_or(line);
    line.split('|').map(|c| c.trim().to_owned()).collect()
}

fn is_delimiter(line: &str) -> bool {
    let row = cells(line);
    !row.is_empty() && row.iter().all(|c| !c.is_empty() && c.chars().all(|ch| matches!(ch, '-' | ':' | ' ')) && c.contains('-'))
}

/// Split `source` into prose and GFM pipe tables (header, delimiter, body rows), outside fences.
pub fn segments(source: &str) -> Vec<Segment<'_>> {
    let lines: Vec<(usize, &str)> = source.split_inclusive('\n').scan(0, |at, l| { let start = *at; *at += l.len(); Some((start, l)) }).collect();
    let mut out = Vec::new();
    let (mut text_start, mut i, mut fence) = (0, 0, false);
    while i < lines.len() {
        let (start, line) = lines[i];
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") { fence = !fence; }
        let header = !fence && line.contains('|') && i + 1 < lines.len() && is_delimiter(lines[i + 1].1);
        if !header { i += 1; continue; }
        if start > text_start { out.push(Segment::Text(&source[text_start..start])); }
        let mut rows = vec![cells(line)];
        let mut j = i + 2;
        while j < lines.len() && lines[j].1.contains('|') && !lines[j].1.trim().is_empty() {
            rows.push(cells(lines[j].1));
            j += 1;
        }
        let align = cells(lines[i + 1].1).iter().map(|c| match (c.starts_with(':'), c.ends_with(':')) {
            (true, true) => rune::Align::Center,
            (false, true) => rune::Align::End,
            _ => rune::Align::Start,
        }).collect();
        out.push(Segment::Table(Table { rows, align }));
        text_start = lines.get(j).map_or(source.len(), |l| l.0);
        i = j;
    }
    if text_start < source.len() { out.push(Segment::Text(&source[text_start..])); }
    out
}

fn looks_like_file_ref(cell: &str) -> bool {
    let cell = cell.trim_matches('`');
    !cell.contains(' ') && (cell.contains('/') || cell.rsplit_once('.').is_some_and(|(_, e)| e.chars().any(|c| c.is_ascii_alphabetic()) && e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric())))
}

/// The table grid for `rows` in a `width` point column of `session`'s transcript.
/// `scroll_key` names its sideways scroll; `foot` is how far above the transcript viewport's
/// bottom the composer's top sits (the scroll bar holds there while the table runs on
/// underneath).
pub fn view(app: &App, table: &Table, width: f32, style: &MarkdownStyle, scroll_key: String, _foot: f32, session: &str, message: &str) -> El {
    let p = app.pal;
    let s = app.ty.scale();
    let rows = &table.rows;
    let font = |r: usize| app.ty.sans(13.0, if r == 0 { 600.0 } else { 400.0 }).lh(18.0 * s);
    let mut widths = vec![48.0 * s; rows.iter().map(Vec::len).max().unwrap_or(1)];
    let image_width = (width / widths.len() as f32 - 2.0 * CELL_PAD_X * s).clamp(152.0 * s, 320.0 * s);
    let mut pictures = std::collections::HashMap::new();
    for (r, cells) in rows.iter().enumerate() {
        for (c, text) in cells.iter().enumerate() {
            let w = if text.contains("![") && pulldown_cmark::Parser::new(text).any(|e| matches!(e,
                pulldown_cmark::Event::Start(pulldown_cmark::Tag::Image { .. }))) {
                pictures.insert((r,c), app.session_images(session, message, text));
                image_width
            } else { rune::text::measure(text, &[], font(r), None).0.ceil() + 1.0 };
            widths[c] = widths[c].max(w + 2.0 * CELL_PAD_X * s);
        }
    }
    let natural: f32 = widths.iter().sum();
    let extra = (width - natural).max(0.0) / widths.len() as f32;
    let content = natural.max(width);
    let radius = 10.0 * s;
    let dark = crate::ui::theme::is_dark(p.bg);
    let (base, ink) = if app.is_neo() {
        (if dark { 0x1c1c1e } else { 0xfafafa }, super::timeline::incoming(p).ink)
    } else { (p.surface, p.fg) };
    let mut grid = col().key(format!("{scroll_key}:grid")).w(content).fill(rgb(base));
    for (r, cells) in rows.iter().enumerate() {
        let tint = if r == 0 { 0.16 } else if r % 2 == 0 { 0.03 } else { 0.0 };
        let mut line = row().w(content).fill(rgb(ink).alpha(tint));
        for (c, w) in widths.iter().enumerate() {
            let text = cells.get(c).cloned().unwrap_or_default();
            let color = if r > 0 && looks_like_file_ref(&text) { p.blue } else { ink };
            let cell_style = style.clone().text(rgb(color)).body_font(font(r));
            let cell = col().w(*w + extra).px(CELL_PAD_X * s).py(ROW_PAD_Y * s).min_h(30.0 * s);
            let cell = match table.align.get(c) {
                Some(rune::Align::End) => cell.items_end(),
                Some(rune::Align::Center) => cell.items_center(),
                _ => cell.items_start(),
            };
            let md = Markdown::new(text.clone()).highlights(super::prose::highlights(&text, p)).selectable(true)
                    // A link in a cell opens like one in prose: the browser, or the file.
                    .on_link_tx(|a: &mut App, url: &str, _: &mut Tx| a.open_link(url));
            let mut wrapper = col();
            let md = if let Some(images) = pictures.remove(&(r,c)) {
                let (sid, mid) = (session.to_owned(), message.to_owned());
                let key = format!("{scroll_key}:image:{r}:{c}");
                let max_w = *w + extra - 2.0 * CELL_PAD_X * s;
                wrapper = wrapper.w(max_w);
                md.images(move |src| images.get(src).cloned()).image_frame(move |image, frame| {
                    let (session, message) = (sid.clone(), mid.clone());
                    let src = frame.src.to_owned();
                    let name = if frame.alt.is_empty() { "Image preview" } else { frame.alt }.to_owned();
                    let width = frame.image.size().map_or(max_w, |[w,h]| {
                        (w as f32).min(max_w).min(254.0 * s * w as f32 / h.max(1) as f32)
                    });
                    col().w(width).child(image.key(key.clone()).on_press(move |a: &mut App| {
                        a.preview_session_image(&session, &message, &src, &name);
                    }))
                })
            } else { md };
            let body = md.render(&cell_style).selection_group(false);
            // Markdown fills its parent. Align an intrinsic-width wrapper so invisible
            // markup never offsets the shaped text within the shared column.
            line = line.child(cell.child(wrapper.child(body)));
        }
        grid = grid.child(line);
    }
    if natural <= width {
        return col().w_full().py(BLOCK_PAD_Y * s).child(col().w_full().clip_rounded(radius).child(grid));
    }
    // Wider than the message: the grid keeps its columns and scrolls sideways.
    let max_scroll = content - width;
    let track = (width - 2.0 * s).max(1.0);
    let (thumb_w, travel) = thumb(track, width, content, s);
    // The thumb follows the scroll as a live offset: no view re-runs for it.
    let thumb_x = app.table_offsets.borrow_mut().entry(format!("{scroll_key}:thumb")).or_insert_with(|| rune::Live::new([0.0, 0.0])).clone();
    let follow = thumb_x.clone();
    // Where the table is scrolled to, for the shared scroller (`ui/scroll.rs`).
    let place = std::rc::Rc::new(std::cell::Cell::new((0.0_f32, 0.0_f32)));
    let (mirror, source) = (place.clone(), place);
    let (wheel_key, session, line_h) = (scroll_key.clone(), session.to_owned(), crate::editor::view::line_height(app));
    let wheeled = app.table_active.as_ref().is_some_and(|(key, _)| *key == scroll_key);
    let viewport = el().key(scroll_key.clone()).w_full().scroll_x().clip_rounded(radius)
        .on_scroll_offset(move |at| {
            mirror.set((at.offset[0], at.max[0]));
            follow.set([travel * (at.offset[0] / at.max[0].max(1.0)).clamp(0.0, 1.0), 0.0]);
        })
        // Over a table the pointer scrolls as it does over the rest of the transcript: a
        // vertical delta is the transcript's own, and a sideways one (a trackpad swipe, or
        // Shift with a wheel) gets the same reading gain, glide and momentum. Left to Rune's
        // built-in viewport scrolling, both moved at half the speed with none of it.
        .on_wheel(move |a: &mut App, e: WheelEvent, tx: &mut Tx| {
            // The wheel is turning over this table: its bar shows, whatever hover says.
            a.table_active = Some((wheel_key.clone(), std::time::Instant::now()));
            // Stop the previous glide even before there's enough motion to pick an axis.
            if e.precise && !e.momentum && e.phase == rune::GesturePhase::Began { a.scrollers.stop(&wheel_key); }
            let Some((sideways, e)) = a.table_gesture.wheel(&wheel_key, e, std::time::Instant::now()) else {
                tx.live_only();
                return true;
            };
            if !sideways { return a.timeline_wheel(&session, e, line_h, tx); }
            a.scrollers.stop(&format!("conversation:{session}"));
            let delta = if e.dx.abs() > e.dy.abs() { e.dx } else { e.dy };
            let source = source.clone();
            let delta = if e.precise && !cfg!(target_os = "macos") { delta * 2.0 } else { delta };
            a.scrollers.sideways(&wheel_key, &e, delta, 3.0 * line_h, std::rc::Rc::new(move || source.get()), tx);
            tx.live_only();
            true
        })
        .child(grid);
    let rail_y = (BAR_H - RAIL_H) * s / 2.0;
    let pill = |w: f32, color: rune::Color| el().w(w).h(RAIL_H * s).radius(RAIL_H * s / 2.0).fill(color);
    let grabbed = thumb_x.clone();
    let hover_key = format!("{scroll_key}:hover");
    let bar_offset = app.table_offsets.borrow_mut().entry(scroll_key.clone()).or_insert_with(|| rune::Live::new([0.0, 0.0])).clone();
    let hover_id = hover_key.clone();
    let hovered = app.table_hover.as_deref() == Some(hover_id.as_str());
    // The table and floating strip share hover, including after releasing a drag.
    let strip = el().key(format!("{scroll_key}:bar")).w(track).h(BAR_H * s).ml(1.0 * s).hover_group_shared(hover_key.clone())
        .child(el().w_full().h((BAR_H - 4.0) * s).absolute(0.0, 2.0 * s).radius(4.0 * s).fill(rgb(p.surface).alpha(0.94)).group_opacity(0.0, 1.0))
        .child(pill(track, rgb(p.border).alpha(0.72)).absolute(0.0, rail_y).group_opacity(0.0, 1.0))
        .child(pill(thumb_w, rgb(p.fg).alpha(0.78)).absolute(0.0, rail_y).live_offset(&thumb_x)
            .child(pill(thumb_w, rgb(p.accent).alpha(0.96)).group_opacity(0.0, 1.0)))
        // A press on the thumb drags it from where it was taken; anywhere else on the strip
        // brings the thumb's middle there first.
        .on_drag_any(move |drag: &mut rune::Drag, tx: &mut Tx| {
            tx.live_only();
            if drag.phase == rune::Phase::Down {
                let at = grabbed.get()[0];
                drag.data = if drag.x >= at && drag.x <= at + thumb_w { drag.x - at } else { thumb_w / 2.0 };
            }
            if travel > 0.0 { tx.scroll_to_x(scroll_key.clone(), ((drag.x - drag.data) / travel).clamp(0.0, 1.0) * max_scroll); }
        });
    // Reserve a strip below the last row. Only float it over rows when the composer overlaps.
    // Shown while the pointer is over the table, and while the wheel turns over it: a scroll
    // holds hover on what was under the pointer when it began, so a table that slides under
    // the pointer mid-scroll would otherwise keep its bar hidden until the scroll stops.
    let bar = el().w_full().h(BAR_H * s).live_offset(&bar_offset);
    let bar = bar.opacity(if wheeled || hovered { 1.0 } else { 0.0 }).child(strip);
    let tab = app.active_tab().id;
    col().key(hover_key.clone()).w_full().py(BLOCK_PAD_Y * s).hover_group_shared(hover_key).child(viewport).child(bar)
        .on_hover_change(move |a: &mut App, inside: bool, _: &mut Tx| {
            if inside { a.table_hover = Some(hover_id.clone()); }
            else if a.table_hover.as_deref() == Some(hover_id.as_str()) { a.table_hover = None; }
        })
        .on_layout_tx(move |a: &mut App, r: [f32; 4], tx: &mut Tx| {
            tx.live_only();
            let natural_bottom = r[1] + r[3] - BLOCK_PAD_Y * s;
            let visible_bottom = a.rects.get(&format!("composer-card:{tab}"))
                .map(|card| card[1] - 8.0 * s)
                .or_else(|| a.rects.get(&format!("timeline-view:{tab}")).map(|view| view[1] + view[3]))
                .unwrap_or(natural_bottom);
            let bottom = visible_bottom.min(natural_bottom).max(r[1] + (BLOCK_PAD_Y + BAR_H) * s);
            bar_offset.set([0.0, bottom - natural_bottom]);
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn horizontal_gesture_swallows_vertical_noise_through_momentum() {
        let mut gesture = ScrollGesture::default();
        let now = std::time::Instant::now();
        let start = WheelEvent::new(12.0, 2.0).precise(true).phase(rune::GesturePhase::Began);
        let (horizontal, e) = gesture.wheel("table", start, now).unwrap();
        assert!(horizontal);
        assert_eq!(e.dy, 0.0);
        let mut coast = WheelEvent::new(1.0, 8.0).precise(true);
        coast.momentum = true;
        let (horizontal, e) = gesture.wheel("table", coast, now + std::time::Duration::from_millis(200)).unwrap();
        assert!(horizontal);
        assert_eq!((e.dx, e.dy), (1.0, 0.0));
        let vertical = WheelEvent::new(1.0, 10.0).precise(true).phase(rune::GesturePhase::Began);
        let (horizontal, e) = gesture.wheel("table", vertical, now + std::time::Duration::from_millis(210)).unwrap();
        assert!(!horizontal);
        assert_eq!((e.dx, e.dy), (0.0, 10.0));
    }

    #[test]
    fn small_deltas_accumulate_and_unphased_gestures_reset_after_idle() {
        let mut gesture = ScrollGesture::default();
        let now = std::time::Instant::now();
        assert!(gesture.wheel("table", WheelEvent::new(1.0, 0.5).precise(true), now).is_none());
        let (horizontal, e) = gesture.wheel("table", WheelEvent::new(3.0, 0.5).precise(true), now).unwrap();
        assert!(horizontal);
        assert_eq!((e.dx, e.dy), (4.0, 0.0));
        let (horizontal, e) = gesture.wheel("table", WheelEvent::new(0.5, 5.0).precise(true), now + std::time::Duration::from_millis(200)).unwrap();
        assert!(!horizontal);
        assert_eq!((e.dx, e.dy), (0.0, 5.0));
    }

    #[test]
    fn tables_split_out_of_prose() {
        let src = "Intro\n\n| a | b |\n|---|:-:|\n| `x` | y |\n| z | w |\n\nAfter\n```\n| not | table |\n|---|---|\n```\n";
        let parts = segments(src);
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0], Segment::Text("Intro\n\n"));
        assert_eq!(parts[1], Segment::Table(Table {
            rows: vec![vec!["a".into(), "b".into()], vec!["`x`".into(), "y".into()], vec!["z".into(), "w".into()]],
            align: vec![rune::Align::Start, rune::Align::Center],
        }));
        assert!(matches!(parts[2], Segment::Text(t) if t.starts_with("\nAfter") && t.contains("| not |")));
    }

    #[test]
    fn the_thumb_is_the_viewports_share_of_the_rail_and_never_too_small_to_grab() {
        assert_eq!(thumb(800.0, 800.0, 1600.0, 1.0), (400.0, 400.0));
        // A very wide table: the thumb stops shrinking at 30 pt.
        assert_eq!(thumb(800.0, 800.0, 80_000.0, 1.0), (30.0, 770.0));
        // A rail shorter than the smallest thumb is all thumb.
        assert_eq!(thumb(20.0, 20.0, 400.0, 1.0), (20.0, 0.0));
    }

    #[test]
    fn plain_text_is_one_segment() {
        assert_eq!(segments("no tables | here\n"), vec![Segment::Text("no tables | here\n")]);
    }
}
