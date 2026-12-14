//! Chat PDF cards and a continuous reader. Files are rasterized, not executed.
mod storage;
mod markup;
mod text_layer;

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::io::Read;
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, mpsc};

use base64::Engine as _;
use neoism_protocol::agent::HistoryAttachment;
use rune::{El, Key, KeyEvent, col, el, row, text};

use crate::app::App;
use crate::ui::ChildIf;
use crate::ui::feather::{self, Icon};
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

struct Page { image: rune::Pixels, width: u32, height: u32, bytes: usize, text: text_layer::TextLayer }
struct Render { page: Page, ratios: Vec<f32>, annotations: Option<Result<(std::path::PathBuf, Vec<Mark>), &'static str>>, snapshot: Option<Arc<Vec<u8>>>, fingerprint: Option<String>, embedded: bool }
type Destination = (std::path::PathBuf, String);
type Rendered = Result<Render, &'static str>;
type Pdf = hayro::hayro_syntax::Pdf;

fn parse(source: &Source) -> Result<(Pdf, Arc<Vec<u8>>), &'static str> {
    let bytes = Arc::new(source.read()?);
    let pdf = Pdf::new(bytes.clone()).map_err(|_| "Unreadable or password-protected PDF")?;
    Ok((pdf, bytes))
}

fn rasterize(pdf: &Pdf, bytes: &Arc<Vec<u8>>, index: usize, pixels: f32, measure: bool) -> Rendered {
    let page = pdf.pages().get(index).ok_or("PDF page is unavailable")?;
    let (w, h) = page.render_dimensions();
    let scale = pixels / w.max(h);
    if !scale.is_finite() || scale <= 0.0 || (w * scale).min(h * scale) < 1.0 { return Err("Invalid PDF page size"); }
    let pixmap = hayro::render(page, &hayro::RenderCache::new(), &Default::default(), &Default::default(),
        &hayro::PixmapSettings { x_scale: scale, y_scale: scale, bg_color: hayro::vello_cpu::color::palette::css::WHITE });
    let (width, height) = (pixmap.width().into(), pixmap.height().into());
    let image = rune::Pixels::new();
    image.set(width, height, pixmap.data_as_u8_slice().to_vec());
    let ratios = if measure { pdf.pages().iter().map(|page| {
        let (w, h) = page.render_dimensions();
        let ratio = h / w;
        if ratio.is_finite() && ratio > 0.0 { ratio } else { 1.3 }
    }).collect() } else { Vec::new() };
    let text = if pixels > 520.0 {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| text_layer::TextLayer::extract(page, w, h))).unwrap_or_default()
    } else { Default::default() };
    Ok(Render { page: Page { image, width, height, bytes: bytes.len(), text }, ratios, annotations: None, snapshot: measure.then(|| bytes.clone()), fingerprint: None, embedded: false })
}

enum Job {
    Render { source: Source, reader: Option<usize>, index: usize, pixels: f32, measure: bool, reply: mpsc::Sender<Rendered> },
    Save { path: std::path::PathBuf, expected: Option<String>, snapshot: Arc<Vec<u8>>, marks: Vec<Mark>, inline_notes: Option<std::path::PathBuf>, reply: mpsc::Sender<Result<Destination, &'static str>> },
}

enum Load {
    Waiting,
    Pending(mpsc::Receiver<Rendered>),
    Ready(Render),
    Failed(&'static str),
}

impl Load {
    fn start(&mut self, worker: &mpsc::SyncSender<Job>, source: &Source, reader: Option<usize>, index: usize, measure: bool) {
        if !matches!(self, Self::Waiting) { return; }
        if *source == Source::Unavailable { *self = Self::Failed("PDF file is not available on this device"); return; }
        let (reply, rx) = mpsc::channel();
        let pixels = if reader.is_some() { 1800.0 } else { 520.0 };
        match worker.try_send(Job::Render { source: source.clone(), reader, index, pixels, measure, reply }) {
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

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Mark { page: usize, rects: Vec<[f32; 4]>, comment: String, color: Option<[u8; 3]> }

struct PendingMark {
    selected_text: String,
    mark: Mark,
    anchor: [f32; 2],
    above: bool,
    comment: Option<rune::TextEdit>,
    palette: bool,
}

struct OpenNote { index: usize, anchor: [f32; 4], edit: Option<rune::TextEdit> }

enum AnnotationUndo { Added, Edited(usize, String), Recolored(usize, [u8; 3]), Deleted(usize, Mark) }

struct Reader {
    id: usize,
    tab_id: u64,
    name: String,
    source: Source,
    annotation_path: Option<std::path::PathBuf>,
    snapshot: Option<Arc<Vec<u8>>>,
    ratios: Vec<f32>,
    visible: Range<usize>,
    loads: BTreeMap<usize, Load>,
    sheet_offset: f32,
    drag: Option<Mark>,
    pending: Option<PendingMark>,
    marks: Vec<Mark>,
    open_note: Option<OpenNote>,
    undo: VecDeque<AnnotationUndo>,
    saving: Option<mpsc::Receiver<Result<Destination, &'static str>>>,
    destination: Option<Destination>,
    dirty: bool,
    saved: bool,
    error: Option<&'static str>,
}

impl Reader {
    fn changed(&mut self, undo: AnnotationUndo) {
        if self.undo.len() == MARK_LIMIT { self.undo.pop_front(); }
        self.undo.push_back(undo);
        self.dirty = true;
        self.saved = false;
        self.error = None;
    }

    fn start(&mut self, worker: &mpsc::SyncSender<Job>) {
        let measure = self.ratios.is_empty();
        for i in self.visible.clone().chain(self.visible.end..(self.visible.end + 1).min(self.ratios.len()))
            .chain(self.visible.start.saturating_sub(1)..self.visible.start) {
            self.loads.entry(i).or_insert(Load::Waiting).start(worker, &self.source, Some(self.id), i, measure);
        }
    }

    fn visible(&mut self, range: Range<usize>) -> bool {
        if range.is_empty() || range == self.visible { return false; }
        self.visible = range;
        let keep = self.visible.start.saturating_sub(2)..self.visible.end.saturating_add(2);
        self.loads.retain(|i, _| keep.contains(i));
        true
    }
}

#[derive(Default)]
pub struct State {
    worker: RefCell<Option<mpsc::SyncSender<Job>>>,
    thumbs: RefCell<VecDeque<Thumb>>,
    reader: Option<Reader>,
    reader_id: usize,
    pub version: usize,
    #[cfg(test)]
    storage_dir: Option<std::path::PathBuf>,
}

impl State {
    fn worker(&self, wake: Option<rune::Waker>) -> Option<mpsc::SyncSender<Job>> {
        let mut worker = self.worker.borrow_mut();
        if worker.is_none() {
            let dir = storage::directory();
            #[cfg(test)]
            let dir = self.storage_dir.clone().or(dir);
            let (tx, rx) = mpsc::sync_channel::<Job>(8);
            if std::thread::Builder::new().name("neoism-pdf".into()).spawn(move || {
                let mut cached: Option<(usize, Pdf, Arc<Vec<u8>>, Arc<Vec<u8>>)> = None;
                while let Ok(job) = rx.recv() {
                    match job {
                        Job::Render { source, reader, index, pixels, measure, reply } => {
                            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                let Some(reader) = reader else {
                                    let (pdf, bytes) = parse(&source)?;
                                    return rasterize(&pdf, &bytes, index, pixels, false);
                                };
                                if cached.as_ref().is_none_or(|(old, ..)| *old != reader) {
                                    let file = Arc::new(source.read()?);
                                    let bytes = storage::base_pdf(dir.as_deref(), &file)?.map(|base| Arc::new(base.to_vec())).unwrap_or_else(|| file.clone());
                                    let pdf = Pdf::new(bytes.clone()).map_err(|_| "Unreadable or password-protected PDF")?;
                                    cached = Some((reader, pdf, bytes, file));
                                }
                                let (_, pdf, bytes, file) = cached.as_ref().unwrap();
                                let mut render = rasterize(pdf, bytes, index, pixels, measure)?;
                                if measure {
                                    render.annotations = Some(storage::load(dir.as_deref(), file, render.ratios.len()));
                                    render.fingerprint = Some(storage::fingerprint(file));
                                    render.embedded = bytes.len() < file.len();
                                }
                                Ok(render)
                            })).unwrap_or(Err("Could not render PDF page"));
                            let _ = reply.send(result);
                        }
                        Job::Save { path, expected, snapshot, marks, inline_notes, reply } => {
                            let result = std::panic::catch_unwind(|| {
                                let dir = dir.as_deref().ok_or("Local PDF annotation storage is unavailable")?;
                                let key = storage::write_pdf(&path, expected.as_deref(), dir, &snapshot, &marks)?;
                                if let Some(notes) = inline_notes && let Err(error) = storage::save(&notes, &marks, None) {
                                    eprintln!("Could not update the attachment's local PDF preview: {error}");
                                }
                                Ok((path, key))
                            }).unwrap_or(Err("Could not save the annotated PDF"));
                            let _ = reply.send(result);
                        }
                    }
                    if let Some(wake) = &wake { wake(); }
                }
            }).is_ok() { *worker = Some(tx); }
        }
        worker.clone()
    }

    pub fn poll(&mut self, wake: Option<rune::Waker>) -> bool {
        let mut reader_changed = false;
        if let Some(reader) = self.reader.as_mut() {
            for load in reader.loads.values_mut() { reader_changed |= load.poll(); }
            if let Some(Load::Ready(render)) = reader.loads.get_mut(&0) {
                if !render.ratios.is_empty() {
                    reader.ratios = std::mem::take(&mut render.ratios);
                    reader.snapshot = render.snapshot.take();
                    if let (Source::Local(path), Some(key)) = (&reader.source, render.fingerprint.take()) {
                        reader.destination = Some((Path::new(path.as_ref()).into(), key));
                    }
                    match render.annotations.take() {
                        Some(Ok((path, marks))) => {
                            reader.dirty = !marks.is_empty() && (reader.destination.is_none() || !render.embedded);
                            reader.annotation_path = Some(path);
                            reader.marks = marks;
                        }
                        Some(Err(error)) => reader.error = Some(error),
                        None => {}
                    }
                }
            }
            let result = reader.saving.as_ref().and_then(|rx| match rx.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(Err("Could not save PDF annotations")),
            });
            if let Some(result) = result {
                reader.saving = None;
                match result {
                    Ok(destination) => { reader.destination = Some(destination); reader.dirty = false; reader.saved = true; }
                    Err(reason) => reader.error = Some(reason),
                }
                reader_changed = true;
            }
        }
        let mut thumbs_changed = false;
        for thumb in self.thumbs.get_mut() { thumbs_changed |= thumb.load.poll(); }
        if self.reader.is_some()
            || self.thumbs.borrow().iter().any(|t| matches!(t.load, Load::Waiting)) {
            if let Some(worker) = self.worker(wake) {
                if let Some(reader) = &mut self.reader { reader.start(&worker); }
                for thumb in self.thumbs.get_mut().iter_mut().rev() { thumb.load.start(&worker, &thumb.source, None, 0, false); }
            }
        }
        if thumbs_changed { self.version = self.version.wrapping_add(1); }
        reader_changed || thumbs_changed
    }

    pub fn is_open(&self) -> bool { self.reader.is_some() }

    pub fn key(&mut self, event: &KeyEvent, tx: &mut rune::Tx) -> bool {
        let Some(reader) = &mut self.reader else { return false };
        let m = event.mods;
        let copy = match &event.key {
            Key::Command('c' | 'C') => true,
            Key::Text(t) => (m.cmd || m.logo || m.ctrl) && t.eq_ignore_ascii_case("c"),
            Key::Insert => m.ctrl,
            _ => false,
        };
        if copy && !m.alt && !m.shift {
            if let Some(p) = &reader.pending && p.comment.is_none() && !p.selected_text.is_empty() {
                tx.copy(p.selected_text.clone());
            }
        }
        if event.key == Key::Escape {
            if reader.pending.take().is_none() && reader.open_note.take().is_none() { self.reader = None; }
        }
        true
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
    open(app, name, Source::Local(path.into()));
    true
}

fn filename(path: &str) -> &str { Path::new(path).file_name().and_then(|n| n.to_str()).unwrap_or("Document.pdf") }

fn open(app: &mut App, name: String, source: Source) {
    app.attach.preview = None;
    let tab = &mut app.tabs[app.active];
    tab.draft.focused = false;
    let state = &mut app.attach.pdf;
    state.reader_id = state.reader_id.wrapping_add(1);
    state.reader = Some(Reader {
        id: state.reader_id, tab_id: tab.id, name, source, annotation_path: None, snapshot: None, ratios: Vec::new(), visible: 0..1, loads: BTreeMap::new(),
        sheet_offset: 0.0, drag: None, pending: None, marks: Vec::new(), open_note: None, undo: VecDeque::new(), saving: None, destination: None, dirty: false, saved: false, error: None,
    });
    start_reader(app);
}

fn reply(app: &mut App, tx: &mut rune::Tx) {
    let Some(reader) = &app.attach.pdf.reader else { return };
    let tab = app.active_tab();
    if tab.id != reader.tab_id { return; }
    let crate::tabs::TabKind::Agent { session: Some(session) } = &tab.kind else { return };
    let session = session.clone();
    let reference = match &reader.destination {
        Some((path, _)) => format!("PDF: {}", path.display()),
        None => format!("PDF attachment: {}", reader.name),
    };
    app.attach.pdf.reader = None;
    app.reply_to_message(&session, &reference);
    tx.focus(format!("composer:{}", app.active_tab().id), false);
}

fn start_reader(app: &mut App) {
    let state = &mut app.attach.pdf;
    let worker = state.worker(app.waker.clone());
    if let Some(reader) = state.reader.as_mut() {
        if let Some(worker) = worker { reader.start(&worker); }
        else { reader.loads.insert(0, Load::Failed("PDF renderer unavailable")); }
    }
}

fn queue_save(app: &mut App, path: std::path::PathBuf, expected: Option<String>) {
    let state = &mut app.attach.pdf;
    let worker = state.worker(app.waker.clone());
    let Some(reader) = &mut state.reader else { return };
    if !reader.dirty || reader.saving.is_some() || reader.pending.is_some() || reader.open_note.as_ref().is_some_and(|n| n.edit.is_some()) { return; }
    let Some(snapshot) = reader.snapshot.clone() else { return };
    let (reply, rx) = mpsc::channel();
    let inline_notes = matches!(reader.source, Source::Inline(_)).then(|| reader.annotation_path.clone()).flatten();
    let job = Job::Save { path, expected, snapshot, marks: reader.marks.clone(), inline_notes, reply };
    match worker.map(|worker| worker.try_send(job)) {
        Some(Ok(())) => { reader.saving = Some(rx); reader.error = None; }
        Some(Err(mpsc::TrySendError::Full(_))) => reader.error = Some("PDF renderer is busy. Try again in a moment."),
        _ => reader.error = Some("PDF renderer unavailable"),
    }
}

pub fn poll(app: &mut App) -> bool {
    app.attach.pdf.poll(app.waker.clone())
}

fn save(app: &mut App, tx: &mut rune::Tx) {
    let Some(reader) = &app.attach.pdf.reader else { return };
    if let Some((path, key)) = reader.destination.clone() {
        queue_save(app, path, Some(key));
        return;
    }
    let id = reader.id;
    let stem = Path::new(&reader.name).file_stem().and_then(|n| n.to_str()).unwrap_or("Document");
    let options = rune::FileDialogOptions {
        title: "Save annotated PDF".into(), file_name: Some(format!("{stem}-annotated.pdf")), ..Default::default()
    }.filter("PDF", &["pdf"]);
    tx.save_file(options, move |app: &mut App, result, _| {
        let Some(reader) = &mut app.attach.pdf.reader else { return };
        if reader.id != id || reader.destination.is_some() { return; }
        let mut path = match result {
            Ok(Some(path)) => path,
            Ok(None) => return,
            Err(_) => { reader.error = Some("Could not open the PDF save dialog"); return; }
        };
        if !path.extension().and_then(|s| s.to_str()).is_some_and(|s| s.eq_ignore_ascii_case("pdf")) { path.set_extension("pdf"); }
        queue_save(app, path, None);
    });
}

fn card(app: &App, key: String, name: &str, max_w: f32, source: impl FnOnce() -> Source) -> El {
    let state = &app.attach.pdf;
    let mut thumbs = state.thumbs.borrow_mut();
    let mut thumb = thumbs.iter().position(|t| t.key == key).and_then(|i| thumbs.remove(i))
        .unwrap_or_else(|| Thumb { key: key.clone(), source: source(), load: Load::Waiting });
    if matches!(thumb.load, Load::Waiting) {
        if let Some(worker) = state.worker(app.waker.clone()) { thumb.load.start(&worker, &thumb.source, None, 0, false); }
        else { thumb.load = Load::Failed("PDF renderer unavailable"); }
    }
    let p = app.pal;
    let s = app.ty.scale();
    let w = (310.0 * s).min(max_w.max(1.0));
    let h = w * 0.65;
    let panel = el().w(w).h(h).radius(10.0 * s).clip_rounded(10.0 * s);
    let (preview, details) = match &thumb.load {
        Load::Ready(Render { page, .. }) => {
            let page_h = w * page.height as f32 / page.width as f32;
            (panel.fill(rune::Color::WHITE).child(el().w(w).h(page_h).absolute(0.0, 0.0).pixels_fit(&page.image, rune::SurfaceFit::Fit)),
                format!("PDF · {} KB", page.bytes.div_ceil(1024)))
        }
        Load::Failed(error) => (panel.fill(rgb(p.bg)).center().child(text(*error).font(app.ty.chat_sized(12.0)).color(rgb(p.muted)).wrap()), "PDF".into()),
        _ => (panel.fill(rgb(p.bg)).center().child(text("Loading preview…").font(app.ty.chat_sized(12.0)).color(rgb(p.muted))), "PDF".into()),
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
        .on_press(move |app: &mut App| open(app, name.clone(), source.clone()))
}

const MARK_LIMIT: usize = 100;

fn save_mark(app: &mut App, color: Option<[u8; 3]>) {
    let Some(reader) = &mut app.attach.pdf.reader else { return };
    if color.is_none() && reader.pending.as_ref().and_then(|p| p.comment.as_ref()).is_none_or(|input| input.text.trim().is_empty()) { return; }
    if let Some(pending) = reader.pending.take() {
        let mut mark = pending.mark;
        mark.color = color;
        if let Some(input) = pending.comment { mark.comment = input.text.trim().chars().take(2000).collect(); }
        reader.marks.push(mark);
        reader.changed(AnnotationUndo::Added);
    }
}

fn color_rgb([r, g, b]: [u8; 3]) -> rune::Color { rgb((u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)) }

const HIGHLIGHT_COLORS: [(&str, [u8; 3]); 4] = [("Yellow", [255, 209, 36]), ("Green", [94, 219, 123]), ("Blue", [79, 173, 255]), ("Pink", [255, 117, 181])];

fn icon_button(app: &App, key: &'static str, label: &'static str, icon: Icon, enabled: bool) -> El {
    let p = app.pal;
    let button = el().key(key).label(label).help(label).help_above().w(30.0).h(30.0).center().radius(6.0)
        .child(feather::view(app, icon, 16.0, if enabled { p.fg } else { p.muted }));
    if enabled { button.hover(rgb(p.hover)).cursor(rune::Cursor::Pointer) } else { button }
}

fn save_note_edit(app: &mut App) {
    let Some(reader) = &mut app.attach.pdf.reader else { return };
    let Some(note) = &mut reader.open_note else { return };
    let Some(input) = &note.edit else { return };
    let comment: String = input.text.trim().chars().take(2000).collect();
    if comment.is_empty() { return; }
    note.edit = None;
    let i = note.index;
    if reader.marks[i].comment != comment {
        let old = std::mem::replace(&mut reader.marks[i].comment, comment);
        reader.changed(AnnotationUndo::Edited(i, old));
    }
}

fn note_popup(app: &App, reader: &Reader, note: &OpenNote, [left, top, width, height]: [f32; 4]) -> El {
    let p = app.pal;
    let mark = &reader.marks[note.index];
    let is_highlight = mark.color.is_some();
    let kind = if is_highlight { "Highlight" } else { "Comment" };
    let enabled = reader.saving.is_none();
    let width_px = (width - 16.0).clamp(1.0, 280.0);
    let height_px = if is_highlight { 85.0 } else { 118.0 };
    let max_y = (height - height_px - 48.0).max(54.0);
    let [x, y, w, h] = note.anchor;
    let x = (x + w - left - width_px).clamp(8.0, (width - width_px - 8.0).max(8.0));
    let y = y - top;
    let below = y + h + 7.0;
    let y = (if below <= max_y { below } else { y - height_px - 7.0 }).clamp(54.0, max_y);
    let close = icon_button(app, "pdf-note-close", "Close annotation", Icon::Close, true)
        .on_press(|a: &mut App| if let Some(r) = &mut a.attach.pdf.reader { r.open_note = None; });
    let mut header = row().w_full().center_y().gap(2.0)
        .child(text(format!("{kind} · Page {}", mark.page + 1)).font(app.ty.chat_sized(13.0)).color(rgb(p.dim)).grow(1.0).truncate());
    let delete = || {
        let button = icon_button(app, "pdf-note-delete", if is_highlight { "Delete highlight" } else { "Delete comment" }, Icon::Trash, enabled);
        if enabled { button.on_press(|a: &mut App| {
            if let Some(r) = &mut a.attach.pdf.reader && let Some(note) = r.open_note.take() {
                let mark = r.marks.remove(note.index);
                r.changed(AnnotationUndo::Deleted(note.index, mark));
            }
        }) } else { button }
    };
    let body = if let Some(current) = mark.color {
        header = header.child(delete());
        row().gap(7.0).children(HIGHLIGHT_COLORS.into_iter().map(|(name, color)| {
            let swatch = el().key(format!("pdf-recolor-{name}")).label(format!("Change highlight to {name}"))
                .w(32.0).h(30.0).radius(6.0).center().fill(if current == color { rgb(p.hover) } else { rune::Color::TRANSPARENT })
                .child(el().w(18.0).h(18.0).radius(9.0).fill(color_rgb(color)));
            if enabled && current != color { swatch.hover(rgb(p.hover)).cursor(rune::Cursor::Pointer).on_press(move |a: &mut App| {
                if let Some(r) = &mut a.attach.pdf.reader && let Some(note) = &r.open_note {
                    let i = note.index;
                    if let Some(old) = r.marks[i].color.replace(color) { r.changed(AnnotationUndo::Recolored(i, old)); }
                }
            }) } else { swatch }
        }))
    } else if let Some(edit) = &note.edit {
        let input = rune::text_input(edit, app.ty.chat_sized(14.0)).key("pdf-note-input").w_full().single_line().color(rgb(p.fg))
            .on_edit(|a: &mut App| a.attach.pdf.reader.as_mut().unwrap().open_note.as_mut().unwrap().edit.as_mut().unwrap())
            .on_submit(|a: &mut App, _: &mut rune::Tx| save_note_edit(a));
        col().gap(4.0).child(el().role("textbox").w_full().h(30.0).px(8.0).center_y().radius(6.0).fill(rgb(p.bg)).child(input))
            .child(row().justify_end().child(el().key("pdf-note-apply").label("Apply comment edit").h(26.0).px(8.0).center().radius(6.0)
                .hover(rgb(p.hover)).cursor(rune::Cursor::Pointer).child(text("Apply").font(app.ty.chat_sized(13.0)).color(rgb(p.fg)))
                .on_press(save_note_edit)))
    } else {
        let edit = icon_button(app, "pdf-note-edit", "Edit comment", Icon::Edit, enabled);
        header = header.child(if enabled { edit.on_press_tx(|a: &mut App, tx: &mut rune::Tx| {
            if let Some(r) = &mut a.attach.pdf.reader && let Some(note) = &mut r.open_note {
                note.edit = Some(rune::TextEdit::new(&r.marks[note.index].comment));
                tx.focus("pdf-note-input", false);
            }
        }) } else { edit }).child(delete());
        col().w_full().max_h(64.0).scroll(rune::ScrollSpec { stick_bottom: false })
            .child(text(mark.comment.clone()).font(app.ty.chat_sized(14.0)).color(rgb(p.fg)).wrap())
    };
    col().key("pdf-open-note").absolute(x, y).w(width_px).h(height_px).padding(8.0).gap(5.0).radius(9.0)
        .fill(rgb(p.surface)).shadow(4.0, 16.0, rune::Color::BLACK.alpha(0.3)).border(1.0, rgb(p.fg).alpha(0.15))
        .on_press(|_: &mut App| {}).child(header.child(close)).child(body)
}

fn mark_popup(app: &App, pending: &PendingMark, width: f32) -> El {
    let p = app.pal;
    let action = |key, label, primary| el().key(key).label(label).h(30.0).px(10.0).center().radius(6.0)
        .fill(if primary { rgb(p.hover) } else { rune::Color::TRANSPARENT }).hover(rgb(p.fg).alpha(0.12))
        .cursor(rune::Cursor::Pointer).child(text(label).font(app.ty.chat_sized(13.0)).color(rgb(p.fg)));
    let editing = pending.comment.is_some();
    let size = if editing { [260.0_f32.min(width), 82.0] } else { [216.0_f32.min(width), 42.0] };
    let [x, y] = pending.anchor;
    let popup = col().key("pdf-mark-popup").absolute(x, if pending.above { y - size[1] } else { y })
        .w(size[0]).h(size[1]).padding(6.0).gap(6.0).radius(9.0).fill(rgb(p.surface))
        .border(1.0, rgb(p.fg).alpha(0.15)).shadow(4.0, 16.0, rune::Color::BLACK.alpha(0.3))
        .on_press(|_: &mut App| {});
    if let Some(edit) = &pending.comment {
        let input = rune::text_input(edit, app.ty.chat_sized(13.0)).key("pdf-comment")
            .placeholder("Write a comment…", rgb(p.muted)).color(rgb(p.fg)).w_full().single_line()
            .caret(rgb(p.fg), crate::ui::cursor::selection(app))
            .on_edit(|a: &mut App| a.attach.pdf.reader.as_mut().unwrap().pending.as_mut().unwrap().comment.as_mut().unwrap())
            .on_input_key(|a: &mut App, e: &KeyEvent, tx: &mut rune::Tx| e.key == Key::Escape && a.attach.pdf.key(e, tx))
            .on_submit(|a: &mut App, _: &mut rune::Tx| save_mark(a, None));
        popup.child(el().role("textbox").w_full().h(34.0).px(8.0).center_y().radius(6.0).fill(rgb(p.bg)).child(input))
            .child(row().w_full().justify_end().gap(4.0)
                .child(action("pdf-mark-cancel", "Cancel", false).on_press(|a: &mut App| { if let Some(r) = &mut a.attach.pdf.reader { r.pending = None; } }))
                .child(action("pdf-mark-add", "Save comment", true).on_press(|a: &mut App| save_mark(a, None))))
    } else if pending.palette {
        popup.child(row().w_full().center_y().gap(7.0)
            .child(action("pdf-mark-back", "‹", false).on_press(|a: &mut App| {
                if let Some(p) = a.attach.pdf.reader.as_mut().and_then(|r| r.pending.as_mut()) { p.palette = false; }
            }))
            .children(HIGHLIGHT_COLORS.into_iter().map(|(name, color)| el().key(format!("pdf-color-{name}")).label(format!("Highlight {name}"))
                .w(32.0).h(30.0).radius(6.0).center().cursor(rune::Cursor::Pointer).hover(rgb(p.fg).alpha(0.15))
                .child(el().w(18.0).h(18.0).radius(9.0).fill(color_rgb(color)))
                .on_press(move |a: &mut App| save_mark(a, Some(color))))))
    } else {
        popup.child(row().w_full().gap(4.0)
            .child(action("pdf-mark-comment", "Comment", false).grow(1.0).on_press_tx(|a: &mut App, tx: &mut rune::Tx| {
                if let Some(pending) = a.attach.pdf.reader.as_mut().and_then(|r| r.pending.as_mut()) {
                    let mut input = rune::TextEdit::new("");
                    input.focused = true;
                    pending.comment = Some(input);
                    tx.focus("pdf-comment", false);
                }
            }))
            .child(action("pdf-mark-highlight", "Highlight", true).grow(1.0).on_press(|a: &mut App| {
                if let Some(p) = a.attach.pdf.reader.as_mut().and_then(|r| r.pending.as_mut()) { p.palette = true; }
            })))
    }
}

fn page_row(app: &App, index: usize, width: f32, can_mark: bool, [left, top, right, bottom]: [f32; 4]) -> El {
    let Some(reader) = &app.attach.pdf.reader else { return el() };
    let ratio = reader.ratios[index];
    let height = (width * ratio).clamp(1.0, 4800.0);
    let width = width.min(height / ratio).max(1.0);
    let p = app.pal;
    let mut sheet = el().key(format!("pdf-page:{index}")).label(format!("PDF page {}", index + 1))
        .w(width).h(height);
    match reader.loads.get(&index) {
        Some(Load::Ready(render)) => {
            let page = &render.page;
            sheet = sheet.fill(rune::Color::WHITE)
                .child(el().w_full().h_full().pixels_fit(&page.image, rune::SurfaceFit::Fit));
            // Fit against the same raster dimensions as the image so marks don't spill into
            // the small letterbox caused by pixel rounding.
            let scale = (width / page.width as f32).min(height / page.height as f32);
            let [iw, ih] = [page.width as f32 * scale, page.height as f32 * scale];
            let [gx, gy] = [(width - iw) / 2.0, (height - ih) / 2.0];
            let mut glass = el().absolute(gx, gy).w(iw).h(ih);
            for (mark, saved) in reader.marks.iter().map(|m| (m, true)).chain(reader.drag.iter().map(|m| (m, false)))
                .chain(reader.pending.iter().map(|p| (&p.mark, false))).filter(|(mark, saved)| mark.page == index && (!saved || mark.color.is_some())) {
                let fill = mark.color.map_or(rgb(0x639df4), color_rgb).alpha(if saved { 0.4 } else { 0.34 });
                for &[l, t, r, b] in &mark.rects {
                    glass = glass.child(el().absolute(iw * l, ih * t).w(iw * (r - l)).h(ih * (b - t)).fill(fill));
                }
            }
            if can_mark && reader.annotation_path.is_some() && !page.text.is_empty() && reader.saving.is_none() && reader.marks.len() < MARK_LIMIT {
                glass = glass.cursor(rune::Cursor::Text).on_drag(move |a: &mut App, drag: &mut rune::Drag, tx: &mut rune::Tx| {
                    let Some(reader) = &mut a.attach.pdf.reader else { return };
                    let mark = |copy: Option<&mut String>| {
                        let Some(Load::Ready(render)) = reader.loads.get(&index) else { return None };
                        let text = &render.page.text;
                        let start = text.hit([drag.start_x / drag.w, drag.start_y / drag.h], true)?;
                        let end = text.hit([drag.x / drag.w, drag.y / drag.h], false)?;
                        let rects = text.selection(start, end, copy);
                        (!rects.is_empty()).then_some(Mark { page: index, rects, comment: String::new(), color: None })
                    };
                    match drag.phase {
                        rune::Phase::Down => if reader.pending.take().is_some() { tx.instant(); } else { tx.live_only(); },
                        rune::Phase::Move => { reader.drag = mark(None); tx.instant(); }
                        rune::Phase::Up => {
                            reader.drag = None;
                            let mut selected_text = String::new();
                            if !drag.cancelled() && let Some(mark) = mark(Some(&mut selected_text)) {
                                let [wx, wy] = drag.window_point();
                                let x = wx.clamp(left, (right - 260.0).max(left));
                                let above = wy + 90.0 > bottom && wy - top >= 90.0;
                                let y = if above { wy - 8.0 } else { (wy + 8.0).clamp(top, (bottom - 82.0).max(top)) };
                                // Store page-local coordinates so the popup follows the selection while scrolling.
                                reader.pending = Some(PendingMark { mark, selected_text, anchor: [gx + drag.x + x - wx, gy + drag.y + y - wy], above, comment: None, palette: false });
                            }
                            tx.instant();
                        }
                    }
                });
            }
            sheet = sheet.child(glass);
            let mut notes: Vec<_> = reader.marks.iter().enumerate().filter_map(|(i, mark)| {
                if mark.page != index { return None; }
                let [_, t, _, b] = mark.rects[0];
                Some((i, gy + ih * (t + b) / 2.0, mark.color))
            }).collect();
            notes.sort_by(|a, b| a.1.total_cmp(&b.1));
            let last_y = (height - 22.0).max(0.0);
            let step = (last_y / notes.len().saturating_sub(1).max(1) as f32).min(24.0);
            let mut next_y = 0.0;
            let count = notes.len();
            for (slot, (i, line_y, color)) in notes.into_iter().enumerate() {
                let ceiling = last_y - step * (count - slot - 1) as f32;
                let y = (line_y - 11.0).max(next_y).min(ceiling);
                next_y = y + step;
                let anchor = rune::Live::new([0.0; 4]);
                sheet = sheet.child(el().key(format!("pdf-note:{i}")).label(if color.is_some() { "Open highlight" } else { "Open comment" })
                    .absolute(width + 4.0, y).w(22.0).h(22.0).center().radius(6.0)
                    .drawn_rect_into(&anchor)
                    .fill(rgb(p.surface)).hover(rgb(p.hover)).cursor(rune::Cursor::Pointer)
                    .child(if let Some(color) = color { el().w(11.0).h(11.0).radius(5.5).fill(color_rgb(color)) }
                        else { feather::view(app, Icon::Comment, 14.0, p.fg) })
                    .on_press(move |a: &mut App| if let Some(r) = &mut a.attach.pdf.reader {
                        r.pending = None;
                        r.open_note = (!r.open_note.as_ref().is_some_and(|note| note.index == i))
                            .then(|| OpenNote { index: i, anchor: anchor.get(), edit: None });
                    }));
            }
            if let Some(pending) = reader.pending.as_ref().filter(|p| p.mark.page == index) {
                sheet = sheet.child(mark_popup(app, pending, (right - left).max(1.0)));
            }
        }
        load => {
            let label = match load { Some(Load::Failed(error)) => *error, _ => "Loading page…" };
            sheet = sheet.fill(rgb(p.surface)).center().child(text(label).font(app.ty.chat_sized(13.0)).color(rgb(p.dim)).wrap());
        }
    }
    col().w_full().items_center().pt(12.0).child(sheet)
}

pub fn preview(app: &App, [top, right, bottom, left]: [f32; 4], chrome_height: f32) -> El {
    let layer = || el().key("pdf-mobile-layer").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).transition(rune::Transition::none());
    let Some(reader) = &app.attach.pdf.reader else { return if phone(app) { layer() } else { el() } };
    let p = app.pal;
    let [w, h] = app.window;
    let width = (w - left - right).max(1.0);
    let can_mark = !phone(app) && !app.paired_chat_device() && !reader.ratios.is_empty()
        && matches!(app.tabs[app.active].kind, crate::tabs::TabKind::Agent { .. });
    let sheet_top = (top + 12.0).max(h * 0.10);
    let button = |key, label: &'static str, enabled: bool| {
        let base = el().key(key).label(label).h(34.0).px(9.0).radius(6.0).center().fill(rgb(p.surface));
        if enabled { base.hover(rgb(p.fg).alpha(0.1)).cursor(rune::Cursor::Pointer) } else { base }
    };
    let message = |label: &'static str| text(label).font(app.ty.chat_sized(14.0)).color(rgb(p.dim)).wrap();
    let view = if reader.ratios.is_empty() {
        el().grow(1.0).center().padding(12.0).child(message(match reader.loads.get(&0) {
            Some(Load::Failed(error)) => *error,
            _ => "Loading PDF…",
        }))
    } else {
        // Leave a gutter on both sides so comment buttons never sit on the page.
        let inset = if can_mark || !reader.marks.is_empty() { 56.0 } else { 24.0 };
        let page_width = (width - inset).clamp(1.0, 960.0);
        let bounds = [left + 8.0, top + chrome_height + 56.0, w - right - 8.0, h - bottom - 48.0];
        let id = reader.id;
        let rows = col().w_full().pb(12.0).growth(rune::GrowthSpec::default()).instant_changes()
            .virtual_rows(reader.ratios.len(), (page_width * reader.ratios[0]).clamp(1.0, 4800.0) + 12.0,
                |_: &App, index| format!("pdf-row:{index}").into(), move |a: &App, index| page_row(a, index, page_width, can_mark, bounds))
            .virtual_rows_version(id)
            .on_visible_rows(move |a: &mut App, range| {
                let Some(r) = &mut a.attach.pdf.reader else { return false };
                if r.id != id || !r.visible(range) { return false; }
                start_reader(a);
                true
            });
        col().key(format!("pdf-scroll:{id}")).grow(1.0).shrink().min_h(0.0).w_full()
            .scroll(rune::ScrollSpec { stick_bottom: false }).child(rows)
    };
    let mut content = col()
        .child(row().key("pdf-header").w_full().h(52.0).px(12.0).gap(10.0).center_y().fill(rgb(p.surface))
            .child(col().grow(1.0).min_w(0.0).child(text(reader.name.clone()).font(app.ty.chat_sized(15.0)).color(rgb(p.fg)).truncate()))
            .child_if(!reader.ratios.is_empty(), || text(format!("{} / {}", reader.visible.start + 1, reader.ratios.len()))
                .key("pdf-page-count").font(app.ty.chat_sized(12.0)).color(rgb(p.dim)))
            .child(button("pdf-close", "Close PDF reader", true).w(44.0).h(44.0)
                .child(text("×").font(app.ty.chat_sized(24.0)).color(rgb(p.fg)))
                .on_press(|a: &mut App| a.attach.pdf.reader = None)))
        .child(view);
    let tab = app.active_tab();
    let can_reply = tab.id == reader.tab_id && matches!(&tab.kind, crate::tabs::TabKind::Agent { session: Some(_) });
    if can_mark || can_reply {
        let controls = row().w_full().min_h(44.0).px(10.0).gap(6.0).center_y().fill(rgb(p.surface));
        let busy = reader.saving.is_some();
        let idle = !busy && reader.pending.is_none() && !reader.open_note.as_ref().is_some_and(|n| n.edit.is_some());
        let can_undo = idle && !reader.undo.is_empty();
        let undo = icon_button(app, "pdf-mark-undo", "Undo last annotation change", Icon::Undo, can_undo);
        let can_save = idle && reader.dirty && reader.annotation_path.is_some();
        let save_button = icon_button(app, "pdf-save", "Save PDF", Icon::Save, can_save);
        let reply_enabled = can_reply && idle && !reader.dirty;
        let reply_help = if reader.dirty { "Save PDF before replying" } else { "Reply to PDF" };
        let reply_button = el().key("pdf-reply").label("Reply to PDF").help(reply_help).help_above().w(30.0).h(30.0).center().radius(6.0)
            .child(text(crate::ui::theme::glyph::REPLY).font(app.ty.icon_sized(16.0)).color(rgb(if reply_enabled { p.fg } else { p.muted })));
        let reply_button = if reply_enabled { reply_button.hover(rgb(p.hover)).cursor(rune::Cursor::Pointer).on_press_tx(reply) } else { reply_button };
        let notice = reader.error.or_else(|| busy.then_some("Saving PDF…"))
            .or_else(|| reader.saved.then_some("PDF saved"))
            .or_else(|| (reader.marks.len() >= MARK_LIMIT).then_some("Highlight limit reached"));
        content = content.child(controls
            .child(el().grow(1.0).min_w(0.0).children(notice.map(|notice|
                text(notice).font(app.ty.chat_sized(12.0)).color(rgb(p.dim)).truncate())))
            .child_if(can_mark, || if can_undo { undo.on_press(|a: &mut App| if let Some(r) = &mut a.attach.pdf.reader {
                match r.undo.pop_back() {
                    Some(AnnotationUndo::Added) => { r.marks.pop(); }
                    Some(AnnotationUndo::Edited(i, old)) => r.marks[i].comment = old,
                    Some(AnnotationUndo::Recolored(i, old)) => r.marks[i].color = Some(old),
                    Some(AnnotationUndo::Deleted(i, mark)) => r.marks.insert(i, mark),
                    None => return,
                }
                r.open_note = None; r.dirty = true; r.saved = false; r.error = None;
            }) } else { undo })
            .child_if(can_reply, || reply_button)
            .child_if(can_mark, || if can_save { save_button.on_press_tx(save) } else { save_button }));
    }
    if let Some(note) = &reader.open_note {
        let origin = if phone(app) { sheet_top + 26.0 + reader.sheet_offset } else { top + chrome_height.max(0.0) };
        content = content.child(note_popup(app, reader, note, [left, origin, width, h - bottom - origin]));
    }
    if !phone(app) {
        let chrome = chrome_height.max(0.0);
        return col().key("pdf-reader").absolute(0.0, 0.0).w(w).h(h).fill(rgb(p.bg)).on_press(|_: &mut App| {})
            .modal(false, |a: &mut App| {
                if a.attach.pdf.reader.as_mut().is_some_and(|r| r.pending.take().is_some() || r.open_note.take().is_some()) { return; }
                a.attach.pdf.reader = None;
            })
            .child_if(chrome > 0.0, || el().key("pdf-native-titlebar").absolute(0.0, top).w(w).h(chrome).fill(rgb(p.surface)).window_drag())
            .child(content.absolute(left, top + chrome).w(width).h((h - top - chrome - bottom).max(1.0)));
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
    let second = "BT /F1 20 Tf 24 295 Td (Page two) Tj 0 -30 Td (Second line of text) Tj ET";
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
        let (pdf, bytes) = parse(&source).unwrap();
        let first = rasterize(&pdf, &bytes, 0, 400.0, true).unwrap();
        let second = rasterize(&pdf, &bytes, 1, 400.0, false).unwrap();
        assert_eq!(first.ratios, [480.0 / 360.0, 360.0 / 480.0]);
        assert_eq!(first.page.image.size(), (300, 400));
        assert_eq!(second.page.image.size(), (400, 300));
        assert!(rasterize(&pdf, &bytes, 2, 400.0, false).is_err());
        assert!(parse(&Source::Inline("data:application/pdf;base64,bm90IGEgcGRm".into())).is_err());
    }

    #[test]
    fn pdf_reader_scrolls_saves_locally_and_reopens_comments() {
        let mut app = App::new();
        let storage = tempfile::tempdir().unwrap();
        app.attach.pdf.storage_dir = Some(storage.path().into());
        scene(&mut app);
        app.window = [390.0, 620.0];
        let mut rt = rune::Runtime::new(app, |app, _| {
            col().w_full().h_full().child(card(app, "sample".into(), "Brief.pdf", 320.0, || Source::Inline(sample_url().into())))
                .child(preview(app, [0.0; 4], 30.0))
        }, (390.0, 620.0), rune::Env::default());
        rt.on_key = Some(|app, key, tx| app.image_preview_key(key, tx));
        let clipboard = rune::clipboard::memory();
        rt.use_clipboard(&clipboard);
        fn rect(rt: &rune::Runtime<App>, key: &str) -> [f32; 4] {
            rt.elements().iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key}")).rect
        }
        fn click(rt: &mut rune::Runtime<App>, key: &str) {
            let [x, y, w, h] = rect(rt, key);
            rt.pointer_down(x + w / 2.0, y + h / 2.0);
            rt.pointer_up(x + w / 2.0, y + h / 2.0);
            rt.frame(1.0 / 120.0);
        }
        fn until(rt: &mut rune::Runtime<App>, done: impl Fn(&App) -> bool) {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                if poll(&mut rt.state) { rt.invalidate(); }
                rt.frame(1.0 / 120.0);
                if done(&rt.state) { return; }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("PDF worker did not finish");
        }
        rt.frame(1.0 / 120.0);
        click(&mut rt, "sample");
        assert!(rt.state.attach.pdf.is_open());
        until(&mut rt, |app| matches!(app.attach.pdf.reader.as_ref().unwrap().loads.get(&1), Some(Load::Ready(_))));
        assert_eq!(rect(&rt, "pdf-header")[1], 30.0);
        let first_y = rect(&rt, "pdf-page:0")[1];
        rt.wheel(190.0, 280.0, -460.0);
        rt.frame(1.0 / 120.0);
        assert!(rect(&rt, "pdf-page:0")[1] < first_y);
        let [_, y, w, h] = rect(&rt, "pdf-page:1");
        assert!(y < 570.0 && w > h);
        let [x, y, _, _] = rect(&rt, "pdf-page:1");
        rt.pointer_down(x + 25.0, y + 44.0);
        rt.pointer_move(x + 64.0, y + 68.0);
        rt.pointer_up(x + 64.0, y + 68.0);
        rt.frame(1.0 / 120.0);
        let [px, py, pw, ph] = rect(&rt, "pdf-mark-popup");
        rt.key(KeyEvent { key: Key::Command('c'), mods: rune::Mods { cmd: true, ..Default::default() } });
        rt.frame(0.0);
        assert!(clipboard.text().unwrap().as_str().contains("age two\nSecond"));
        assert!(px >= 0.0 && px + pw <= 390.0 && py >= 82.0 && py + ph <= 576.0);
        click(&mut rt, "pdf-mark-highlight");
        click(&mut rt, "pdf-color-Blue");
        let first = &rt.state.attach.pdf.reader.as_ref().unwrap().marks[0];
        assert_eq!(first.color, Some([79, 173, 255]));
        assert_eq!(first.rects.len(), 2);
        assert!(first.rects[0][0] > first.rects[1][0] && first.rects[0][3] < first.rects[1][1]);
        rt.pointer_down(x + 30.0, y + 44.0);
        rt.pointer_move(x + 79.0, y + 44.0);
        rt.pointer_up(x + 79.0, y + 44.0);
        rt.frame(1.0 / 120.0);
        click(&mut rt, "pdf-mark-comment");
        // Clicking the padded part of the field must keep the editor focused.
        let [input_x, input_y, _, input_h] = rect(&rt, "pdf-comment");
        rt.pointer_down(input_x - 4.0, input_y + input_h / 2.0);
        rt.pointer_up(input_x - 4.0, input_y + input_h / 2.0);
        rt.frame(1.0 / 120.0);
        rt.key(KeyEvent { key: Key::Text("Please review".into()), mods: Default::default() });
        rt.frame(1.0 / 120.0);
        click(&mut rt, "pdf-mark-add");
        let marks = &rt.state.attach.pdf.reader.as_ref().unwrap().marks;
        assert_eq!(marks.len(), 2);
        assert_eq!(marks[1].page, 1);
        assert_eq!(marks[1].comment, "Please review");
        assert_eq!(marks[1].color, None);
        let draft = rt.state.active_tab().draft.text.clone();
        click(&mut rt, "pdf-save");
        assert_eq!(rt.file_dialog().unwrap().1.file_name.as_deref(), Some("Brief-annotated.pdf"));
        let output = storage.path().join("reviewed.pdf");
        rt.resolve_file_dialog(Some(output.clone())).unwrap();
        until(&mut rt, |app| app.attach.pdf.reader.as_ref().unwrap().saved);
        let exported = std::fs::read(&output).unwrap();
        let original = Source::Inline(sample_url().into()).read().unwrap();
        assert_ne!(exported, original);
        assert!(Pdf::new(exported.clone()).is_ok());
        assert!(storage::write_pdf(&output, Some("wrong fingerprint"), storage.path(), &original, &[]).is_err());
        assert_eq!(std::fs::read(&output).unwrap(), exported);
        assert_eq!(rt.state.active_tab().draft.text, draft);
        click(&mut rt, "pdf-close");
        rt.update(|app, _| open(app, "reviewed.pdf".into(), Source::Local(output.to_str().unwrap().into())));
        until(&mut rt, |app| matches!(app.attach.pdf.reader.as_ref().unwrap().loads.get(&1), Some(Load::Ready(_))));
        rt.wheel(190.0, 280.0, -460.0);
        rt.frame(1.0 / 120.0);
        click(&mut rt, "pdf-note:1");
        let [nx, ny, nw, nh] = rect(&rt, "pdf-open-note");
        let [mx, my, mw, mh] = rect(&rt, "pdf-note:1");
        let [px, _, pw, _] = rect(&rt, "pdf-page:1");
        assert!(mx >= px + pw && mx + mw <= 390.0);
        assert!((nx + nw - mx - mw).abs() < 12.0);
        assert!((ny - my - mh).abs() < 12.0 || (ny + nh - my).abs() < 12.0);
        click(&mut rt, "pdf-note-edit");
        rt.key(KeyEvent { key: Key::Text("!".into()), mods: Default::default() });
        rt.frame(1.0 / 120.0);
        click(&mut rt, "pdf-note-apply");
        assert_eq!(rt.state.attach.pdf.reader.as_ref().unwrap().marks[1].comment, "Please review!");
        click(&mut rt, "pdf-note-delete");
        assert_eq!(rt.state.attach.pdf.reader.as_ref().unwrap().marks.len(), 1);
        click(&mut rt, "pdf-mark-undo");
        assert_eq!(rt.state.attach.pdf.reader.as_ref().unwrap().marks[1].comment, "Please review!");
        click(&mut rt, "pdf-note:1");
        click(&mut rt, "pdf-note-delete");
        click(&mut rt, "pdf-note:0");
        click(&mut rt, "pdf-recolor-Green");
        click(&mut rt, "pdf-note-delete");
        click(&mut rt, "pdf-mark-undo");
        click(&mut rt, "pdf-save");
        assert!(rt.file_dialog().is_none());
        until(&mut rt, |app| app.attach.pdf.reader.as_ref().unwrap().saved);
        let reader = rt.state.attach.pdf.reader.as_ref().unwrap();
        let (_, marks) = storage::load(Some(storage.path()), &reader.source.read().unwrap(), 2).unwrap();
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0].color, Some([94, 219, 123]));
        assert_ne!(std::fs::read(&output).unwrap(), exported);
        click(&mut rt, "pdf-reply");
        assert!(!rt.state.attach.pdf.is_open());
        assert_eq!(rt.state.reply_to, Some(("chat-pdf".into(), format!("PDF: {}", output.display()))));
        assert_eq!(rt.state.active_tab().draft.text, draft);
        click(&mut rt, "sample");
        rt.key(KeyEvent { key: Key::Escape, mods: Default::default() });
        rt.frame(1.0 / 120.0);
        assert!(!rt.state.attach.pdf.is_open());
    }
}