//! Service artwork for tool rows: the agent logo a `task` row shows for its sub-agent, and the
//! brand marks of MCP servers that ship one (`agent_pane/icon.rs`, `mcp_icon.rs`).

use rune::{Image, ImageCache};

#[derive(Default)]
pub struct Icons {
    claude: Option<Image>,
    codex: Option<Image>,
    opencode: Option<Image>,
    neoism: Option<Image>,
    firecrawl: Option<Image>,
    webflow: Option<Image>,
}

impl Icons {
    pub fn load(&mut self, images: &ImageCache) {
        let load = |bytes: &[u8]| decode(bytes).map(|(w, h, rgba)| images.rgba(w, h, rgba));
        self.claude = load(include_bytes!("../../../assets/icons/claude.png"));
        self.codex = load(include_bytes!("../../../assets/icons/codex.png"));
        self.opencode = load(include_bytes!("../../../assets/icons/opencode.png"));
        self.neoism = load(include_bytes!("../../../assets/icons/neoism.png"));
        self.firecrawl = load(include_bytes!("../../../assets/icons/mcp-firecrawl.png"));
        self.webflow = load(include_bytes!("../../../assets/icons/mcp-webflow.png"));
    }

    /// The logo for a task's `agent_kind` (`neoism` when unknown).
    pub fn agent(&self, kind: Option<&str>) -> Option<&Image> {
        let kind = kind.unwrap_or("neoism").trim().to_ascii_lowercase();
        match kind.as_str() {
            "claude" | "claude-code" | "claude-agent" => self.claude.as_ref(),
            "codex" => self.codex.as_ref(),
            "opencode" => self.opencode.as_ref(),
            _ => self.neoism.as_ref(),
        }
        .or(self.neoism.as_ref())
    }

    pub fn mcp_brand(&self, name: &str) -> Option<&Image> {
        match name { "firecrawl" => self.firecrawl.as_ref(), "webflow" => self.webflow.as_ref(), _ => None }
    }

}

fn decode(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buffer = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buffer).ok()?;
    buffer.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => buffer,
        png::ColorType::Rgb => buffer.chunks_exact(3).flat_map(|c| [c[0], c[1], c[2], 255]).collect(),
        png::ColorType::GrayscaleAlpha => buffer.chunks_exact(2).flat_map(|c| [c[0], c[0], c[0], c[1]]).collect(),
        png::ColorType::Grayscale => buffer.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return None,
    };
    Some((info.width, info.height, rgba))
}
