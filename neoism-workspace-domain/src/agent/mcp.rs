#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Brand {
    Firecrawl,
    Webflow,
    Vercel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Raster {
    source: String,
    id: u32,
    pixels: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpServiceIcon {
    brand: Option<Brand>,
    raster: Option<Arc<Raster>>,
}

/// Exact originating service, independent of humanized title or lifecycle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpToolPresentation {
    pub server: Option<String>,
    pub icon: McpServiceIcon,
}

impl McpToolPresentation {
    pub fn new(server: Option<String>, entry: &Value) -> Self {
        let icon =
            McpServiceIcon::from_entry(server.as_deref().unwrap_or(""), entry, None);
        Self { server, icon }
    }

    /// Compact, additive history transport. Never serialize decoded pixels.
    pub fn to_wire(&self) -> Value {
        let brand = self.icon.brand.map(|brand| match brand {
            Brand::Firecrawl => "firecrawl",
            Brand::Webflow => "webflow",
            Brand::Vercel => "vercel",
        });
        let icons = self
            .icon
            .raster
            .as_ref()
            .map(|raster| vec![serde_json::json!({"src":raster.source})])
            .unwrap_or_default();
        serde_json::json!({"server":self.server, "presentation":{"brand":brand, "serverInfo":{"icons":icons}}})
    }

    pub fn from_wire(value: &Value) -> Option<Self> {
        value.as_object()?;
        let server = value["server"]
            .as_str()
            .filter(|s| {
                !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control)
            })
            .map(str::to_owned);
        Some(Self::new(server, &value["presentation"]))
    }
}

fn brand(value: &str) -> Option<Brand> {
    match value.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "firecrawl" | "firecrawl-mcp" | "mcp-firecrawl" | "firecrawl-mcp-server" => {
            Some(Brand::Firecrawl)
        }
        "webflow" | "webflow-mcp" | "mcp-webflow" | "webflow-mcp-server" => {
            Some(Brand::Webflow)
        }
        "vercel" | "vercel-mcp" | "mcp-vercel" => Some(Brand::Vercel),
        _ => None,
    }
}

impl McpServiceIcon {
    /// Called on catalog ingestion, never from the renderer. Reuse decoded data
    /// across passive refreshes. Only tiny embedded PNG/JPEG are accepted.
    pub fn from_entry(name: &str, entry: &Value, previous: Option<&Self>) -> Self {
        let mut result = Self {
            brand: entry["brand"]
                .as_str()
                .and_then(brand)
                .or_else(|| brand(name))
                .or_else(|| entry["serverInfo"]["name"].as_str().and_then(brand)),
            raster: None,
        };
        if let Some(icons) = entry["serverInfo"]["icons"].as_array() {
            for icon in icons.iter().take(4) {
                let Some(source) = icon["src"].as_str().filter(|s| s.len() <= 32_768)
                else {
                    continue;
                };
                if let Some(raster) = previous
                    .and_then(|p| p.raster.as_ref())
                    .filter(|r| r.source == source)
                {
                    result.raster = Some(raster.clone());
                    break;
                }
                if let Some(raster) = decode_inline(source) {
                    result.raster = Some(Arc::new(raster));
                    break;
                }
            }
        }
        result
    }
}

fn decode_inline(source: &str) -> Option<Raster> {
    let (format, data) = if let Some(data) = source.strip_prefix("data:image/png;base64,")
    {
        (image_rs::ImageFormat::Png, data)
    } else {
        (
            image_rs::ImageFormat::Jpeg,
            source.strip_prefix("data:image/jpeg;base64,")?,
        )
    };
    if source.len() > 32_768 {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .ok()?;
    let mut reader =
        image_rs::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = image_rs::Limits::default();
    limits.max_image_width = Some(256);
    limits.max_image_height = Some(256);
    limits.max_alloc = Some(1_048_576);
    reader.limits(limits);
    let image = reader.decode().ok()?.thumbnail(64, 64).to_rgba8();
    let mut canvas = image_rs::RgbaImage::new(64, 64);
    image_rs::imageops::overlay(
        &mut canvas,
        &image,
        ((64 - image.width()) / 2) as i64,
        ((64 - image.height()) / 2) as i64,
    );
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    source.hash(&mut hash);
    Some(Raster {
        source: source.into(),
        id: 0xAD00_0000 | (hash.finish() as u32 & 0x00ff_ffff),
        pixels: canvas.into_raw(),
    })
}