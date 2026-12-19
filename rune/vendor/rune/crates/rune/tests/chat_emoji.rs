#![cfg(target_vendor = "apple")]

use rune::{Pixels, text::TextSystem, tok::TextStyle};
#[path = "../src/text/apple_emoji.rs"]
mod apple_emoji;

#[test]
fn emoji_clusters_retain_their_stream_byte_offsets() {
    let mut ts = TextSystem::default();
    let text = "🔴 Alert 🟠 Update 🟡 Report 👩🏽‍💻 Team ❤️ ☀️ ☺︎";
    let offsets: Vec<_> = ["🔴", "🟠", "🟡", "👩🏽‍💻", "❤️", "☀️"].map(|s| text.find(s).unwrap() as u32).into();
    for scale in [1.0, 2.0, 3.0] {
        let layout = ts.layout_rich(text, &[], TextStyle::new(16.0, 400.0), scale, Some(240.0));
        let mut quads = Vec::new();
        ts.glyphs_for_layout(&layout, scale, [0.0; 2], true, &mut quads);
        assert_eq!(quads.iter().filter(|q| q.color != 0).map(|q| q.byte).collect::<Vec<_>>(), offsets);
    }
}

#[test]
fn native_strike_draws_the_shaped_circle() {
    let mut ts = TextSystem::default();
    let layout = ts.layout_rich("🔴", &[], TextStyle::new(16.0, 400.0), 2.0, None);
    let line = layout.get(0).unwrap();
    let run = line.runs().next().unwrap();
    let font = run.font();
    let face = swash::FontRef::from_index(font.data.as_ref(), font.index as usize).unwrap();
    assert!(apple_emoji::rasterize(face, face.charmap().map('🔴'), 32.0).is_some());
}