//! Chat PDF cards and a paged, scrollable reader. Files are rasterized, not executed.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, mpsc};

use base64::Engine as _;
use neoism_protocol::agent::HistoryAttachment;
use rune::{El, Key, KeyEvent, col, el, row, text};

use crate::app::App;
use crate::ui::theme::rgb;
use super::attach::MAX_BYTES;

#[derive(Clone, PartialEq)]
enum Source {
    Inline(Arc<str>),
    Local(Arc<str>),
    Unavailable,
}

impl Source {
    fn read(&self) -> Result<Vec<u8>, &'static str> {
        let bytes = match self {
            Self::Inline(url) => {
                let (_, data) = url.split_once(";base64,").ok_or("Invalid PDF attachment")?;
                if data.len() > MAX_BYTES.div_ceil(3) * 4 { return Err("PDF exceeds the 20 MiB preview limit"); }
                base64::engine::general_purpose::STANDARD.decode(data).map_err(|_| "Invalid PDF attachment")?
            }
            Self::Local(path) => {
                let path = Path::new(path.as_ref());
                let meta = path.metadata().map_err(|_| "PDF file is unavailable")?;
                if !meta.is_file() { return Err("PDF file is unavailable"); }
                if meta.len() > MAX_BYTES as u64 { return Err("PDF exceeds the 20 MiB preview limit"); }
                let mut bytes = Vec::new();
                std::fs::File::open(path).and_then(|f| f.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes))
                    .map_err(|_| "PDF file is unavailable")?;
                bytes
            }
            Self::Unavailable => return Err("PDF file is not available on this device"),
        };
        if bytes.len() > MAX_BYTES { return Err("PDF exceeds the 20 MiB preview limit"); }
        Ok(bytes)
    }
}

struct Page { image: rune::Pixels, width: u32, height: u32, pages: usize, bytes: usize }
type Rendered = Result<Page, &'static str>;

fn rasterize(source: &Source, index: usize, pixels: f32) -> Rendered {
    let bytes = source.read()?;
    let len = bytes.len();
    let pdf = hayro::hayro_syntax::Pdf::new(bytes).map_err(|_| "Unreadable or password-protected PDF")?;
    let pages = pdf.pages().len();
    let page = pdf.pages().get(index).ok_or("PDF page is unavailable")?;
    let (w, h) = page.render_dimensions();
    let scale = pixels / w.max(h);
    if !scale.is_finite() || scale <= 0.0 || (w * scale).min(h * scale) < 1.0 { return Err("Invalid PDF page size"); }
    let pixmap = hayro::render(page, &hayro::RenderCache::new(), &Default::default(), &Default::default(),
        &hayro::PixmapSettings { x_scale: scale, y_scale: scale, bg_color: hayro::vello_cpu::color::palette::css::WHITE });
    let (width, height) = (pixmap.width().into(), pixmap.height().into());
    let image = rune::Pixels::new();
    image.set(width, height, pixmap.data_as_u8_slice().to_vec());
    Ok(Page { image, width, height, pages, bytes: len })
}

struct Job { source: Source, index: usize, pixels: f32, reply: mpsc::Sender<Rendered> }

enum Load {
    Waiting,
    Pending(mpsc::Receiver<Rendered>),
    Ready(Page),
    Failed(&'static str),
}

impl Load {
    fn start(&mut self, worker: &mpsc::SyncSender<Job>, source: &Source, index: usize, pixels: f32) {
        if !matches!(self, Self::Waiting) { return; }
        if *source == Source::Unavailable { *self = Self::Failed("PDF file is not available on this device"); return; }
        let (reply, rx) = mpsc::channel();
        match worker.try_send(Job { source: source.clone(), index, pixels, reply }) {
            Ok(()) => *self = Self::Pending(rx),
            Err(mpsc::TrySendError::Full(_)) => {},
            Err(mpsc::TrySendError::Disconnected(_)) => *self = Self::Failed("PDF renderer unavailable"),
        }
    }

    fn poll(&mut self) -> bool {
        let Self::Pending(rx) = self else { return false };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => Err("PDF renderer unavailable"),
        };
        *self = match result {
            Ok(page) => Self::Ready(page),
            Err(error) => Self::Failed(error),
        };
        true
    }
}

struct Thumb { key: String, source: Source, load: Load }
struct Reader { name: String, source: Source, index: usize, pages: usize, load: Load, sheet_offset: f32 }

#[derive(Default)]
pub struct State {
    worker: RefCell<Option<mpsc::SyncSender<Job>>>,
    thumbs: RefCell<VecDeque<Thumb>>,
    reader: Option<Reader>,
    pub version: usize,
}

impl State {
    fn worker(&self, wake: Option<rune::Waker>) -> Option<mpsc::SyncSender<Job>> {
        let mut worker = self.worker.borrow_mut();
        if worker.is_none() {
            let (tx, rx) = mpsc::sync_channel::<Job>(8);
            if std::thread::Builder::new().name("neoism-pdf".into()).spawn(move || {
                while let Ok(job) = rx.recv() {
                    let result = std::panic::catch_unwind(|| rasterize(&job.source, job.index, job.pixels))
                        .unwrap_or(Err("Could not render PDF page"));
                    let _ = job.reply.send(result);
                    if let Some(wake) = &wake { wake(); }
                }
            }).is_ok() { *worker = Some(tx); }
        }
        worker.clone()
    }

    pub fn poll(&mut self, wake: Option<rune::Waker>) -> bool {
        let mut reader_changed = false;
        if let Some(reader) = self.reader.as_mut() {
            reader_changed = reader.load.poll();
            if let Load::Ready(page) = &reader.load { reader.pages = page.pages; }
        }
        let mut thumbs_changed = false;
        for thumb in self.thumbs.get_mut() { thumbs_changed |= thumb.load.poll(); }
        if self.reader.as_ref().is_some_and(|r| matches!(r.load, Load::Waiting))
            || self.thumbs.borrow().iter().any(|t| matches!(t.load, Load::Waiting)) {
            if let Some(worker) = self.worker(wake) {
                if let Some(reader) = &mut self.reader { reader.load.start(&worker, &reader.source, reader.index, 2200.0); }
                for thumb in self.thumbs.get_mut().iter_mut().rev() { thumb.load.start(&worker, &thumb.source, 0, 520.0); }
            }
        }
        if thumbs_changed { self.version = self.version.wrapping_add(1); }
        reader_changed || thumbs_changed
    }

    pub fn is_open(&self) -> bool { self.reader.is_some() }

    pub fn key(&mut self, event: &KeyEvent) -> bool {
        if self.reader.is_none() { return false; }
        match event.key {
            Key::Escape => self.reader = None,
            Key::Left => self.step(-1),
            Key::Right => self.step(1),
            _ => {},
        }
        true
    }

    fn step(&mut self, step: isize) {
        let Some(reader) = &mut self.reader else { return };
        let index = reader.index.saturating_add_signed(step).min(reader.pages.saturating_sub(1));
        if index != reader.index { reader.index = index; reader.load = Load::Waiting; }
    }
}

pub fn is_pdf(a: &HistoryAttachment) -> bool {
    a.mime.eq_ignore_ascii_case("application/pdf") || ((a.mime.is_empty() || a.mime.eq_ignore_ascii_case("application/octet-stream"))
        && super::attach::mime_for(&a.filename) == "application/pdf")
}

/// The phone: its files are not this machine's, and the reader is a bottom sheet. The
/// chat-first desktop reads local PDFs in the full-window reader, as the workspace does.
fn phone(app: &App) -> bool { app.chat_first && cfg!(target_os = "ios") }

fn local_path(app: &App, url: &str) -> Option<String> {
    if phone(app) || app.server.link.current.as_ref().is_some_and(|s| !s.is_local()) { return None; }
    let url = url.strip_prefix("sandbox:").unwrap_or(url);
    if url.starts_with("//") || url.starts_with(r"\\") { return None; }
    let path = super::attach::inline_path(url, &app.cwd)?;
    (!path.starts_with("//") && !path.starts_with(r"\\")).then_some(path)
}

pub fn attachment_card(app: &App, id: &str, index: usize, a: &HistoryAttachment, max_w: f32) -> El {
    card(app, format!("pdf:{id}:{index}"), &a.filename, max_w, || {
        if a.url.starts_with("data:") { Source::Inline(Arc::from(a.url.as_str())) }
        else { local_path(app, &a.url).map_or(Source::Unavailable, |path| Source::Local(path.into())) }
    })
}

fn link_path(app: &App, src: &str) -> Option<String> {
    let path = local_path(app, src.split('#').next()?)?;
    (super::attach::mime_for(&path) == "application/pdf").then_some(path)
}

pub fn link_cards(app: &App, id: &str, markdown: &str, width: f32) -> Vec<El> {
    use pulldown_cmark::{Event, Parser, Tag};
    let mut paths = Vec::new();
    Parser::new(markdown).filter_map(|event| {
        let Event::Start(Tag::Link { dest_url, .. }) = event else { return None };
        let path = link_path(app, &dest_url)?;
        if paths.contains(&path) { return None; }
        paths.push(path.clone());
        let name = filename(&path).to_owned();
        Some(card(app, format!("pdf-link:{id}:{path}"), &name, width, || Source::Local(path.into())))
    }).take(8).collect()
}

pub fn may_have_link(markdown: &str) -> bool {
    markdown.as_bytes().windows(4).any(|part| part.eq_ignore_ascii_case(b".pdf"))
}

pub fn open_link(app: &mut App, src: &str) -> bool {
    let Some(path) = link_path(app, src) else { return false };
    let name = filename(&path).to_owned();
    open(app, name, Source::Local(path.into()), 0);
    true
}

fn filename(path: &str) -> &str { Path::new(path).file_name().and_then(|n| n.to_str()).unwrap_or("Document.pdf") }

fn open(app: &mut App, name: String, source: Source, pages: usize) {
    app.attach.preview = None;
    if phone(app) { app.tabs[app.active].draft.focused = false; }
    app.attach.pdf.reader = Some(Reader { name, source, index: 0, pages, load: Load::Waiting, sheet_offset: 0.0 });
    start_reader(app);
}

pub fn start_reader(app: &mut App) {
    let state = &mut app.attach.pdf;
    let worker = state.worker(app.waker.clone());
    if let Some(reader) = state.reader.as_mut() {
        if let Some(worker) = worker { reader.load.start(&worker, &reader.source, reader.index, 2200.0); }
        else { reader.load = Load::Failed("PDF renderer unavailable"); }
    }
}

fn card(app: &App, key: String, name: &str, max_w: f32, source: impl FnOnce() -> Source) -> El {
    let state = &app.attach.pdf;
    let mut thumbs = state.thumbs.borrow_mut();
    let mut thumb = thumbs.iter().position(|t| t.key == key).and_then(|i| thumbs.remove(i))
        .unwrap_or_else(|| Thumb { key: key.clone(), source: source(), load: Load::Waiting });
    if matches!(thumb.load, Load::Waiting) {
        if let Some(worker) = state.worker(app.waker.clone()) { thumb.load.start(&worker, &thumb.source, 0, 520.0); }
        else { thumb.load = Load::Failed("PDF renderer unavailable"); }
    }
    let p = app.pal;
    let s = app.ty.scale();
    let w = (310.0 * s).min(max_w.max(1.0));
    let h = w * 0.65;
    let panel = el().w(w).h(h).radius(10.0 * s).clip_rounded(10.0 * s);
    let (preview, details, pages) = match &thumb.load {
        Load::Ready(page) => {
            let page_h = w * page.height as f32 / page.width as f32;
            (panel.fill(rune::Color::WHITE).child(el().w(w).h(page_h).absolute(0.0, 0.0).pixels_fit(&page.image, rune::SurfaceFit::Fit)),
                format!("PDF · {} KB", page.bytes.div_ceil(1024)), page.pages)
        }
        Load::Failed(error) => (panel.fill(rgb(p.bg)).center().child(text(*error).font(app.ty.chat_sized(12.0)).color(rgb(p.muted)).wrap()), "PDF".into(), 0),
        _ => (panel.fill(rgb(p.bg)).center().child(text("Loading preview…").font(app.ty.chat_sized(12.0)).color(rgb(p.muted))), "PDF".into(), 0),
    };
    let source = thumb.source.clone();
    thumbs.push_back(thumb);
    if thumbs.len() > 64 { thumbs.pop_front(); }
    let name = if name.is_empty() { "Document.pdf" } else { name }.to_owned();
    col().key(key).label(format!("Open PDF: {name}")).w(w).radius(12.0 * s).clip_rounded(12.0 * s)
        .fill(rgb(p.surface)).border(s, rgb(p.border)).hover(rgb(p.fg).alpha(0.08)).cursor(rune::Cursor::Pointer)
        .child(preview)
        .child(row().w_full().padding(10.0 * s).center_y().gap(10.0 * s)
            .child(el().w(36.0 * s).h(38.0 * s).radius(6.0 * s).fill(rgb(0xce2846)).center()
                .child(text("PDF").font(app.ty.chat_sized(11.0)).color(rune::Color::WHITE)))
            .child(col().grow(1.0).min_w(0.0).gap(2.0 * s)
                .child(text(name.clone()).font(app.ty.chat_sized(14.0)).color(rgb(p.fg)).truncate())
                .child(text(details).font(app.ty.chat_sized(11.0)).color(rgb(p.dim)))))
        .on_press(move |app: &mut App| open(app, name.clone(), source.clone(), pages))
}

pub fn preview(app: &App, [top, right, bottom, left]: [f32; 4]) -> El {
    let layer = || el().key("pdf-mobile-layer").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).transition(rune::Transition::none());
    let Some(reader) = &app.attach.pdf.reader else { return if phone(app) { layer() } else { el() } };
    let p = app.pal;
    let [w, h] = app.window;
    let width = (w - left - right).max(1.0);
    let sheet_top = (top + 12.0).max(h * 0.10);
    let button = |key, label, enabled| {
        let base = el().key(key).label(label).w(44.0).h(44.0).radius(8.0).center().fill(rgb(p.surface));
        if enabled { base.hover(rgb(p.fg).alpha(0.1)).cursor(rune::Cursor::Pointer) } else { base }
    };
    let page_button = |key, label, symbol, enabled, step| {
        let item = button(key, label, enabled).child(text(symbol).font(app.ty.chat_sized(22.0)).color(rgb(if enabled { p.fg } else { p.muted })));
        if enabled { item.on_press(move |a: &mut App| { a.attach.pdf.step(step); start_reader(a); }) } else { item }
    };
    let message = |label| text(label).font(app.ty.chat_sized(14.0)).color(rgb(p.fg)).wrap();
    let body = match &reader.load {
        Load::Ready(page) => {
            let width = (width - 24.0).clamp(1.0, 960.0);
            let height = (width * page.height as f32 / page.width as f32).min(4800.0);
            el().w(width).h(height).fill(rune::Color::WHITE).pixels_fit(&page.image, rune::SurfaceFit::Fit)
        }
        Load::Failed(error) => message(*error),
        _ => message("Loading PDF page…"),
    };
    let content = col()
            .child(row().w_full().h(54.0).px(12.0).gap(8.0).center_y().fill(rgb(p.surface))
                .child(col().grow(1.0).min_w(0.0).child(text(reader.name.clone()).font(app.ty.chat_sized(15.0)).color(rgb(p.fg)).truncate()))
                .child(button("pdf-close", "Close PDF reader", true).child(text("×").font(app.ty.chat_sized(24.0)).color(rgb(p.fg)))
                    .on_press(|a: &mut App| a.attach.pdf.reader = None)))
            .child(col().key(format!("pdf-page:{}", reader.index)).grow(1.0).shrink().min_h(0.0).w_full().padding(12.0)
                .scroll(rune::ScrollSpec { stick_bottom: false }).items_center().child(body))
            .child(row().w_full().h(54.0).fill(rgb(p.surface)).center().gap(12.0)
                .child(page_button("pdf-previous", "Previous page", "‹", reader.index > 0, -1))
                .child(text(if reader.pages == 0 { "PDF".into() } else { format!("Page {} / {}", reader.index + 1, reader.pages) })
                    .font(app.ty.chat_sized(13.0)).color(rgb(p.fg)))
                .child(page_button("pdf-next", "Next page", "›", reader.index + 1 < reader.pages, 1)));
    if !phone(app) {
        return col().key("pdf-reader").absolute(0.0, 0.0).w(w).h(h).fill(rgb(p.bg)).on_press(|_: &mut App| {})
            .child(content.absolute(left, top).w(width).h((h - top - bottom).max(1.0)));
    }

    let dismiss = |a: &mut App| a.attach.pdf.reader = None;
    let grabber = el().key("pdf-sheet-grabber").label("Swipe down to dismiss PDF preview").w_full().h(26.0).center().fill(rgb(p.surface))
        .child(el().w(36.0).h(5.0).radius(2.5).fill(rgb(p.muted).alpha(0.75)))
        .on_drag(|a: &mut App, drag: &mut rune::Drag, tx: &mut rune::Tx| {
            let Some(reader) = a.attach.pdf.reader.as_mut() else { return };
            match drag.phase {
                rune::Phase::Down => tx.live_only(),
                rune::Phase::Up if !drag.cancelled() && drag.dy > 72.0 => { a.attach.pdf.reader = None; tx.animated(); }
                rune::Phase::Up => { reader.sheet_offset = 0.0; tx.animated(); }
                _ => { reader.sheet_offset = drag.dy.max(0.0); tx.instant(); }
            }
        });
    // Keep the backdrop and sheet as separate transitions so the sheet slides without fading.
    layer()
        .child(el().key("pdf-backdrop").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(rune::Color::BLACK.alpha(0.48)).transition(rune::Transition::opacity()).on_press(dismiss))
        .child(col().key("pdf-sheet").pin(Some(0.0), Some(sheet_top), Some(0.0), Some(0.0))
            .transition(rune::Transition::offset(0.0, (h - sheet_top).max(1.0)))
            .offset(0.0, reader.sheet_offset).radius(22.0).clip_rounded(22.0).fill(rgb(p.surface))
            .on_press(|_: &mut App| {})
            .child(grabber)
            .child(content.w_full().grow(1.0).shrink().min_h(0.0).pl(left).pr(right).pb(bottom).fill(rgb(p.bg))))
}

fn sample_url() -> String {
    let mut pdf = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();
    let first = "0.1 0.2 0.3 rg 24 400 312 48 re f\nBT /F1 22 Tf 1 1 1 rg 38 417 Td (Neoism PDF Reader) Tj ET\nBT /F1 14 Tf 0 0 0 rg 24 364 Td (A document preview in chat.) Tj ET";
    let second = "BT /F1 20 Tf 24 295 Td (Page two) Tj ET";
    for object in [
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Count 2 /Kids [3 0 R 4 0 R] >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 360 480] /Resources << /Font << /F1 7 0 R >> >> /Contents 5 0 R >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 480 360] /Resources << /Font << /F1 7 0 R >> >> /Contents 6 0 R >>".into(),
        format!("<< /Length {} >>\nstream\n{first}\nendstream", first.len()),
        format!("<< /Length {} >>\nstream\n{second}\nendstream", second.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
    ] {
        offsets.push(pdf.len());
        pdf.push_str(&format!("{} 0 obj\n{object}\nendobj\n", offsets.len()));
    }
    let xref = pdf.len();
    pdf.push_str("xref\n0 8\n0000000000 65535 f \n");
    for offset in offsets { pdf.push_str(&format!("{offset:010} 00000 n \n")); }
    pdf.push_str(&format!("trailer\n<< /Size 8 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"));
    format!("data:application/pdf;base64,{}", base64::engine::general_purpose::STANDARD.encode(pdf))
}

pub fn scene(app: &mut App) {
    let attachment = |filename| serde_json::json!({"filename": filename, "mime": "application/pdf", "url": sample_url()});
    let messages = serde_json::json!([
        {"id": "pdf-user", "role": "User", "kind": "User", "text": "[pdf1]", "attachments": [attachment("Interview brief.pdf")]},
        {"id": "pdf-assistant", "role": "Assistant", "kind": "Assistant", "text": "Here is the reviewed document.", "attachments": [attachment("Reviewed interview brief.pdf")]},
    ]);
    app.load_fixture("chat-pdf", "PDF previews", &messages.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_pages_render_with_their_own_orientation() {
        let source = Source::Inline(sample_url().into());
        let first = rasterize(&source, 0, 400.0).unwrap();
        let second = rasterize(&source, 1, 400.0).unwrap();
        assert_eq!(first.pages, 2);
        assert_eq!(first.image.size(), (300, 400));
        assert_eq!(second.image.size(), (400, 300));
        assert!(rasterize(&source, 2, 400.0).is_err());
        assert!(rasterize(&Source::Inline("data:application/pdf;base64,bm90IGEgcGRm".into()), 0, 400.0).is_err());
    }

    #[test]
    fn pdf_card_opens_reader_pages_and_closes_on_escape() {
        let mut app = App::new();
        app.window = [390.0, 620.0];
        let mut rt = rune::Runtime::new(app, |app, _| {
            col().w_full().h_full().child(card(app, "sample".into(), "Brief.pdf", 320.0, || Source::Inline(sample_url().into())))
                .child(preview(app, [0.0; 4]))
        }, (390.0, 620.0), rune::Env::default());
        rt.on_key = Some(|app, key, _| app.image_preview_key(key));
        for _ in 0..120 { rt.frame(1.0 / 120.0); }
        let [x, y, w, h] = rt.elements().iter().find(|element| element.key.as_deref() == Some("sample")).unwrap().rect;
        rt.pointer_down(x + w / 2.0, y + h / 2.0);
        rt.pointer_up(x + w / 2.0, y + h / 2.0);
        rt.frame(1.0 / 120.0);
        assert!(rt.state.attach.pdf.is_open());
        fn wait_for_page(rt: &mut rune::Runtime<App>) {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                rt.state.attach.pdf.poll(None);
                if matches!(rt.state.attach.pdf.reader.as_ref().unwrap().load, Load::Ready(_)) { return; }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("reader did not render a page");
        }
        wait_for_page(&mut rt);
        rt.key(KeyEvent { key: Key::Right, mods: Default::default() });
        rt.frame(1.0 / 120.0);
        wait_for_page(&mut rt);
        let reader = rt.state.attach.pdf.reader.as_ref().unwrap();
        assert_eq!(reader.index, 1);
        assert!(matches!(&reader.load, Load::Ready(page) if page.width > page.height));
        rt.key(KeyEvent { key: Key::Escape, mods: Default::default() });
        rt.frame(1.0 / 120.0);
        assert!(!rt.state.attach.pdf.is_open());
    }
}