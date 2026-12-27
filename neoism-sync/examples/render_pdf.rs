//! Render markdown to a PDF for inspection.
//! `cargo run -p neoism-sync --example render_pdf -- out/`

use neoism_sync::markdown_to_pdf;
use std::io::Write;

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| ".".into());
    std::fs::create_dir_all(&out).unwrap();
    let md = "# Neoism\n\n## Notes\n\nA PDF page with room for handwritten annotations.";
    let rendered = markdown_to_pdf(md);
    std::fs::File::create_new(std::path::Path::new(&out).join("demo.pdf"))
        .unwrap()
        .write_all(&rendered.bytes)
        .unwrap();
    println!(
        "pages: {}  layout lines: {}",
        rendered.page_count,
        rendered.layout.len()
    );
}
