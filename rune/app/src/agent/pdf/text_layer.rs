//! Text hit-testing in the same top-left coordinates as the page raster.
use hayro::hayro_interpret::{self as hi, TransformExt, font::{Glyph, GlyphRun}};
use hayro::hayro_syntax::page::Page;
use hayro::kurbo::{BezPath, Rect};

#[derive(Default)]
pub(super) struct TextLayer {
    lines: Vec<Line>,
    bounds: Rect,
    count: usize,
}

struct Line {
    glyphs: Vec<Rect>,
    text: String,
    offsets: Vec<usize>,
    bounds: Rect,
    last: Rect,
    axis: usize,
    forward: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Caret(usize, usize);

impl TextLayer {
    pub(super) fn extract<'a>(page: &'a Page<'a>, w: f32, h: f32) -> Self {
        let bounds = Rect::new(0.0, 0.0, w.into(), h.into());
        let cache = hi::InterpreterCache::new();
        let settings = hi::InterpreterSettings { render_content: hi::RenderContent::PAGE, ..Default::default() };
        let mut context = hi::Context::new(page.initial_transform(true).to_kurbo(), bounds, &cache, page.xref(), settings);
        let mut layer = Self { bounds, ..Self::default() };
        hi::interpret_page(page, &mut context, &mut layer);
        layer
    }

    pub(super) fn is_empty(&self) -> bool { self.lines.is_empty() }

    pub(super) fn hit(&self, point: [f32; 2], strict: bool) -> Option<Caret> {
        let [x, y] = [f64::from(point[0]) * self.bounds.width(), f64::from(point[1]) * self.bounds.height()];
        let distance = |r: Rect| {
            let dx = (r.x0 - x).max(x - r.x1).max(0.0);
            let dy = (r.y0 - y).max(y - r.y1).max(0.0);
            dx.hypot(dy)
        };
        let (index, line) = self.lines.iter().enumerate()
            .min_by(|(_, a), (_, b)| distance(a.bounds).total_cmp(&distance(b.bounds)))?;
        if strict && distance(line.bounds) > 2.5 { return None; }
        let pos = [x, y][line.axis];
        let mut best = (f64::INFINITY, 0);
        for (i, glyph) in line.glyphs.iter().enumerate() {
            let (low, high) = interval(*glyph, line.axis);
            let center = (low + high) * 0.5;
            let offset = i + usize::from((pos >= center) == line.forward);
            let d = (low - pos).max(pos - high).max(0.0);
            if d < best.0 { best = (d, offset); }
        }
        Some(Caret(index, best.1))
    }

    pub(super) fn selection(&self, a: Caret, b: Caret, mut copy: Option<&mut String>) -> Vec<[f32; 4]> {
        let (start, end) = (a.min(b), a.max(b));
        self.lines[start.0..=end.0].iter().enumerate().filter_map(|(i, line)| {
            let i = i + start.0;
            let from = if i == start.0 { start.1 } else { 0 };
            let to = if i == end.0 { end.1 } else { line.glyphs.len() };
            let bounds = line.glyphs[from..to].iter().copied().reduce(|a, b| a.union(b))?;
            if let Some(out) = copy.as_deref_mut() {
                let part = &line.text[line.offsets[from]..line.offsets[to]];
                if !out.is_empty() && !part.is_empty() { out.push('\n'); }
                out.push_str(part);
            }
            let (w, h) = (self.bounds.width(), self.bounds.height());
            Some([bounds.x0 / w, bounds.y0 / h, bounds.x1 / w, bounds.y1 / h].map(|v| v as f32))
        }).collect()
    }
}

fn interval(r: Rect, axis: usize) -> (f64, f64) {
    if axis == 0 { (r.x0, r.x1) } else { (r.y0, r.y1) }
}

impl<'a> hi::Device<'a> for TextLayer {
    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: hi::DrawProps<'a>, _: &hi::DrawMode) {
        let vertical = matches!(run.writing_mode(), hi::hayro_cmap::WritingMode::Vertical);
        for glyph in run.glyphs() {
            if self.count >= 50_000 { break; }
            let transform = props.transform * glyph.transform();
            let advance = match &**glyph {
                Glyph::Outline(g) => g.advance_width(),
                Glyph::Type3(g) => g.advance_width(),
            }.filter(|n| n.is_finite() && *n > 0.0).unwrap_or(500.0) as f64;
            let rect = if vertical { Rect::new(-500.0, -850.0, 500.0, 150.0) }
                else { Rect::new(0.0, -200.0, advance, 820.0) };
            let [a, b, c, d, _, _] = transform.as_coeffs();
            let (dx, dy) = if vertical { (-c, -d) } else { (a, b) };
            let axis = usize::from(dy.abs() > dx.abs());
            let forward = [dx, dy][axis] >= 0.0;
            let rect = transform.transform_rect_bbox(rect);
            if !rect.is_finite() || !rect.overlaps(self.bounds) { continue; }
            let rect = rect.intersect(self.bounds);
            if rect.is_zero_area() { continue; }
            let connected = self.lines.last().is_some_and(|line| {
                if line.axis != axis || line.forward != forward { return false; }
                let (p, q) = interval(line.last, axis);
                let (r, s) = interval(rect, axis);
                let (p0, q0) = interval(line.last, 1 - axis);
                let (r0, s0) = interval(rect, 1 - axis);
                let height = (q0 - p0).max(s0 - r0);
                let along = if forward { r - q } else { p - s };
                ((p0 + q0) - (r0 + s0)).abs() <= height * 0.8
                    && along >= -height * 0.45 && along <= height * 1.75
            });
            if connected {
                let line = self.lines.last_mut().unwrap();
                line.glyphs.push(rect);
                line.bounds = line.bounds.union(rect);
                line.last = rect;
            } else {
                self.lines.push(Line { glyphs: vec![rect], text: String::new(), offsets: vec![0], bounds: rect, last: rect, axis, forward });
            }
            // A glyph can map to multiple Unicode characters, e.g. a ligature.
            let line = self.lines.last_mut().unwrap();
            match glyph.as_unicode() {
                Some(hi::hayro_cmap::BfString::Char(c)) => line.text.push(c),
                Some(hi::hayro_cmap::BfString::String(s)) => line.text.push_str(&s),
                None => {}
            }
            line.offsets.push(line.text.len());
            self.count += 1;
        }
    }

    fn draw_path(&mut self, _: &BezPath, _: hi::DrawProps<'a>, _: &hi::DrawMode) {}
    fn push_clip_path(&mut self, _: &hi::ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<hi::SoftMask<'a>>, _: hi::BlendMode) {}
    fn draw_image(&mut self, _: hi::Image<'a, '_>, _: hi::ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}