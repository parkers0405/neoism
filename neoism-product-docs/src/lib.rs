/// One immutable documentation page bundled with Neoism.
#[derive(Debug, Clone, Copy)]
pub struct BundledDoc {
    pub path: &'static str,
    pub title: &'static str,
    pub body: &'static str,
}

// The same machine-readable bundle is published with the website and local
// handbook. It is compiled here so agent docs work offline, even without Notes.
include!(concat!(env!("OUT_DIR"), "/docs.rs"));

pub fn bundled_doc(path: &str) -> Option<&'static BundledDoc> {
    let normalized = path.trim().trim_start_matches('/');
    BUNDLED_DOCS
        .iter()
        .find(|doc| doc.path.eq_ignore_ascii_case(normalized))
}

pub fn title(doc: &BundledDoc) -> &str {
    doc.title
}
