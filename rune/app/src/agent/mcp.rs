//! MCP-supplied presentation shared by the server picker and timeline tool rows.
//! Decode bounded inline artwork on ingestion; frames only reuse uploaded images.
use base64::Engine;
use rune::{El, Image, ImageCache, el};
use serde_json::Value;
use std::{cell::RefCell, collections::{HashMap, VecDeque}};
use crate::{app::App, ui::theme::rgb};

const TWIST: &[u8] = include_bytes!("../../assets/icons/mcp-twist.png");

#[derive(Default)]
pub struct Icons {
    rasters: HashMap<String, Option<Raster>>,
    order: VecDeque<String>,
    twist: std::cell::OnceCell<Image>,
}
struct Raster {
    pixels: Vec<u8>,
    uploaded: RefCell<Option<Image>>,
}
impl Raster {
    fn image(&self, images: &ImageCache) -> Image {
        let mut uploaded = self.uploaded.borrow_mut();
        uploaded.get_or_insert_with(|| images.rgba(64, 64, self.pixels.clone())).clone()
    }
}
fn sources(entry: &Value) -> impl Iterator<Item = &str> {
    entry["serverInfo"]["icons"].as_array().into_iter().flatten().take(4)
        .filter_map(|icon| icon["src"].as_str()).filter(|src| src.len() <= 32_768)
}
impl Icons {
    pub fn prepare(&mut self, entry: &Value) {
        for source in sources(entry) {
            if self.rasters.contains_key(source) { continue; }
            while self.rasters.len() >= 128 {
                if let Some(old) = self.order.pop_front() { self.rasters.remove(&old); }
            }
            self.rasters.insert(source.into(), decode(source));
            self.order.push_back(source.into());
        }
    }
    pub fn prepare_message(&mut self, message: &neoism_protocol::agent::HistoryMessage) {
        if let Some(mcp) = &message.mcp { self.prepare(&mcp["presentation"]); }
        for child in &message.composition_children { self.prepare_message(child); }
    }
    fn image(&self, entry: &Value, images: &ImageCache) -> Option<Image> {
        sources(entry).find_map(|src| self.rasters.get(src)?.as_ref().map(|r| r.image(images)))
    }
}
fn decode(source: &str) -> Option<Raster> {
    if source.len() > 32_768 { return None; }
    let (format, data) = if let Some(data) = source.strip_prefix("data:image/png;base64,") {
        (image::ImageFormat::Png, data)
    } else { (image::ImageFormat::Jpeg, source.strip_prefix("data:image/jpeg;base64,")?) };
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).ok()?;
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(256);
    limits.max_image_height = Some(256);
    limits.max_alloc = Some(1_048_576);
    reader.limits(limits);
    let image = reader.decode().ok()?.thumbnail(64, 64).to_rgba8();
    let mut canvas = image::RgbaImage::new(64, 64);
    image::imageops::overlay(&mut canvas, &image, ((64-image.width())/2) as i64, ((64-image.height())/2) as i64);
    Some(Raster { pixels: canvas.into_raw(), uploaded: RefCell::new(None) })
}
fn brand(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "firecrawl" | "firecrawl-mcp" | "mcp-firecrawl" | "firecrawl-mcp-server" => Some("firecrawl"),
        "webflow" | "webflow-mcp" | "mcp-webflow" | "webflow-mcp-server" => Some("webflow"),
        "vercel" | "vercel-mcp" | "mcp-vercel" => Some("vercel"),
        _ => None,
    }
}
/// Catalog entries do not represent an in-progress call.
pub fn view(app: &App, name: &str, entry: &Value, size: f32) -> El {
    icon(app, name, entry, size, false)
}

pub(super) fn tool_icon(app: &App, call: &neoism_protocol::agent::HistoryMessage, size: f32) -> El {
    let mcp = call.mcp.as_ref().unwrap_or(&Value::Null);
    let name = mcp["server"].as_str().filter(|s| !s.is_empty())
        .or_else(|| call.tool.strip_prefix("mcp__")?.split_once("__").map(|(s, _)| s)).unwrap_or_default();
    let busy = super::tools::is_running(&call.status) && !app.neo_lights.reduced && !crate::glass_cursor::reduce_motion();
    icon(app, name, &mcp["presentation"], size, busy)
}

/// Keep server artwork and known brands ahead of the fallback. Rune's image atlas
/// advances the transparent APNG only while drawn; completed rows own no loop.
fn icon(app: &App, name: &str, entry: &Value, size: f32, busy: bool) -> El {
    let raster = app.images.as_ref().and_then(|images| app.mcp_icons.image(entry, images));
    let brand = entry["brand"].as_str().and_then(brand).or_else(|| brand(name))
        .or_else(|| entry["serverInfo"]["name"].as_str().and_then(brand));
    let image = raster.or_else(|| match brand {
        Some("vercel") => app.images.as_ref().and_then(|images| app.composer.logos.image(images, 5, app.pal.fg)),
        Some(name) => app.tools.icons.mcp_brand(name).cloned(),
        None => None,
    });
    let slot = el().w(size).h(size);
    if let Some(image) = image { return slot.pixels(image.pixels()); }
    if busy && let Some(cache) = app.images.as_ref() {
        let cube = app.mcp_icons.twist.get_or_init(|| cache.load(TWIST));
        return slot.child(el().key("mcp-turning").w(size).h(size).pixels(cube.pixels()).instant_changes().transition(rune::Transition::none()));
    }
    let edge = size * 0.35;
    let mut tiles = el().key("mcp-tiles").w(size).h(size).instant_changes();
    for (i, color) in [0xc9a3e8, 0xa8baf2, 0x99d8c2, 0xf29788].into_iter().enumerate() {
        let at = |n: usize| size * (0.11 + 0.43 * n as f32);
        tiles = tiles.child(el().w(edge).h(edge).radius(edge * 0.23).fill(rgb(color)).absolute(at(i % 2), at(i / 2)));
    }
    slot.child(tiles)
}
