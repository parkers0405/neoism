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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn inline(format: image::ImageFormat, width: u32) -> String {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(width, 8).write_to(&mut bytes, format).unwrap();
        format!("data:image/{};base64,{}", if format == image::ImageFormat::Png { "png" } else { "jpeg" }, base64::engine::general_purpose::STANDARD.encode(bytes.into_inner()))
    }
    #[test]
    fn busy_artwork_is_a_transparent_continuous_loop() {
        use image::AnimationDecoder;
        let decoder = image::codecs::png::PngDecoder::new(std::io::Cursor::new(TWIST)).unwrap();
        assert!(decoder.is_apng().unwrap());
        let anim = decoder.apng().unwrap();
        assert!(matches!(anim.loop_count(), image::metadata::LoopCount::Infinite));
        let mut previous = None;
        let mut changes = 0;
        for frame in anim.into_frames() {
            let frame = frame.unwrap().into_buffer();
            let (w, h) = frame.dimensions();
            for (x,y) in [(0,0),(w-1,0),(0,h-1),(w-1,h-1)] { assert_eq!(frame[(x,y)][3], 0); }
            assert!(frame.pixels().any(|p| p[3] == 255));
            changes += usize::from(previous.as_ref() != Some(&frame));
            previous = Some(frame);
        }
        assert!(changes > 60);
    }

    #[test]
    fn fallback_turns_only_during_a_live_unbranded_call() {
        use neoism_protocol::agent::{HistoryMessage, AgentServerMessage as Server};
        let mut app = App::new_surface(String::new());
        app.neo_lights.reduced = false;
        let cache = ImageCache::new(std::sync::Arc::new(|| {}));
        app.tools.icons.load(&cache);
        app.images = Some(cache);
        let mut call: HistoryMessage = serde_json::from_value(json!({
            "id":"cube", "role":"Assistant", "kind":"Tool", "tool":"execute", "title":"Neoboard", "status":"pending"
        })).unwrap();
        let update = |message: HistoryMessage| Server::MessageUpdated {
            session_id: "test".into(), message, parent_message_id: None,
        };
        app.apply_agent(update(call.clone()));
        let mut rt = rune::Runtime::new(app, |a: &App, _: &mut rune::Cx<App>| {
            el().w_full().h_full().child(super::super::tools::row(a, &a.sessions["test"].messages[0]))
        }, (500.0, 100.0), rune::Env::default());
        let mut check = |message: &HistoryMessage, turning: bool, tiles: bool| {
            rt.update(|a, _| { a.apply_agent(update(message.clone())); });
            for _ in 0..4 { rt.frame(0.016); }
            assert_eq!(rt.find("mcp-turning").is_some(), turning, "{} {}", message.tool, message.status);
            assert_eq!(rt.find("mcp-tiles").is_some(), tiles, "{} {}", message.tool, message.status);
        };
        let reduced = crate::glass_cursor::reduce_motion();
        for status in ["pending", "working", "running", "streaming"] {
            call.status = status.into();
            check(&call, !reduced, reduced);
        }
        for status in ["completed", "cancelled", "failed", "error", "done", "success"] {
            call.status = status.into();
            check(&call, false, true);
        }
        call.status = "running".into();
        call.tool = "mcp__webflow__inspect".into();
        check(&call, false, false);
        call.tool = "mcp__custom__inspect".into();
        call.mcp = Some(json!({"server":"custom", "presentation":{"serverInfo":{"icons":[{"src":inline(image::ImageFormat::Png,16)}]}}}));
        check(&call, false, false);
        call.mcp = Some(json!({"server":"custom", "presentation":{}}));
        check(&call, !reduced, reduced);
        rt.update(|a,_| a.neo_lights.reduced = true);
        for _ in 0..4 { rt.frame(0.016); }
        assert!(rt.find("mcp-turning").is_none() && rt.find("mcp-tiles").is_some());
    }
    #[test]
    fn supplied_png_and_jpeg_are_bounded_cached_and_shared_with_history() {
        for format in [image::ImageFormat::Png, image::ImageFormat::Jpeg] {
            let source = inline(format, 16);
            let entry = json!({"serverInfo":{"icons":[{"src": source}]}});
            let mut icons = Icons::default(); icons.prepare(&entry);
            let pixels = &icons.rasters[&source].as_ref().unwrap().pixels;
            assert_eq!(pixels.len(), 64*64*4);
            let pointer = pixels.as_ptr();
            icons.prepare(&entry);
            assert_eq!(icons.rasters[&source].as_ref().unwrap().pixels.as_ptr(), pointer);
            assert!(decode(&inline(format, 257)).is_none());
        }
    }
    #[test]
    fn catalog_history_and_live_compositions_ingest_supplied_artwork() {
        use neoism_protocol::agent::{AgentServerMessage as Server, HistoryMessage};
        let catalog: Value = serde_json::from_str(include_str!("../../fixtures/mcp-catalog.json")).unwrap();
        let source = catalog["custom-supplied"]["serverInfo"]["icons"][0]["src"].as_str().unwrap();
        let mut picker = App::new();
        picker.apply_agent(Server::McpCatalog { status: catalog.clone(), directory: None });
        assert!(picker.mcp_icons.rasters[source].is_some());
        let messages: Vec<HistoryMessage> = serde_json::from_str(include_str!("../../fixtures/mcp-timeline.json")).unwrap();
        let mut history = App::new();
        history.apply_agent(Server::HistoryChunk { session_id: "history".into(), messages: messages.clone(), next_cursor: None });
        assert!(history.mcp_icons.rasters[source].is_some());
        let mut parent = messages[0].clone();
        parent.mcp = None;
        parent.composition_children = messages;
        let mut live = App::new();
        live.mcp_icons.prepare_message(&parent);
        assert!(live.mcp_icons.rasters[source].is_some());
    }
    #[test]
    fn malformed_external_and_oversized_icons_fall_back_without_fetching() {
        for source in ["https://example.com/logo.png", "file:///tmp/icon", "data:image/svg+xml;base64,PHN2Zz4=", "data:image/png;base64,broken"] { assert!(decode(source).is_none()); }
        assert!(decode(&format!("data:image/png;base64,{}", "A".repeat(32768))).is_none());
        assert_eq!(brand("mcp_webflow"), Some("webflow"));
        assert_eq!(brand("not-webflow"), None);
    }
}
