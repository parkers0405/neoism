//! CoreText can decode Apple emoji strikes that Swash cannot. Keep the shaped
//! glyph ID and baseline; only the bitmap changes, never the advance or cluster.
use std::ffi::c_void;
use swash::{FontRef, StringId, zeno::Placement};

type Ref = *const c_void;
#[repr(C)]
struct Point { x: f64, y: f64 }

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringCreateWithBytes(alloc: Ref, bytes: *const u8, len: isize, encoding: u32, external: u8) -> Ref;
    fn CFRelease(value: Ref);
}
#[link(name = "CoreText", kind = "framework")]
unsafe extern "C" {
    fn CTFontCreateWithName(name: Ref, size: f64, matrix: Ref) -> Ref;
    fn CTFontDrawGlyphs(font: Ref, glyphs: *const u16, positions: *const Point, count: usize, context: Ref);
}
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGColorSpaceCreateDeviceRGB() -> Ref;
    fn CGBitmapContextCreate(data: *mut u8, w: usize, h: usize, bits: usize, stride: usize, space: Ref, info: u32) -> Ref;
}

struct Owned(Ref);
impl Owned {
    fn new(ptr: Ref) -> Option<Self> { (!ptr.is_null()).then(|| Self(ptr)) }
}
impl Drop for Owned {
    fn drop(&mut self) { unsafe { CFRelease(self.0) } }
}

pub(super) fn rasterize(face: FontRef<'_>, glyph: u16, size: f32) -> Option<(crate::Pixels, Placement)> {
    if glyph == 0 || !(1.0..=1024.0).contains(&size) { return None; }
    let name: String = face.localized_strings().find_by_id(StringId::PostScript, None)?.chars().collect();
    if !name.starts_with("AppleColorEmoji") { return None; }
    let pad = (size * 0.25).ceil() as usize;
    let side = size.ceil() as usize + pad * 2;
    let baseline = pad + (size * 0.2).round() as usize;
    let mut rgba = vec![0; side * side * 4];
    // The bitmap context borrows rgba only until the end of this scope. Its
    // default coordinates start at bottom left, Rune's placement at the top.
    unsafe {
        let null = std::ptr::null();
        let ps = Owned::new(CFStringCreateWithBytes(null, name.as_ptr(), name.len() as isize, 0x08000100, 0))?;
        let font = Owned::new(CTFontCreateWithName(ps.0, size as f64, null))?;
        let space = Owned::new(CGColorSpaceCreateDeviceRGB())?;
        let ctx = Owned::new(CGBitmapContextCreate(rgba.as_mut_ptr(), side, side, 8, side * 4, space.0, 1))?;
        CTFontDrawGlyphs(font.0, &glyph, &Point { x: pad as f64, y: baseline as f64 }, 1, ctx.0);
    }
    let mut visible = false;
    for pixel in rgba.chunks_exact_mut(4) {
        let a = u16::from(pixel[3]);
        if a == 0 { continue; }
        visible = true;
        for c in &mut pixel[..3] { *c = ((u16::from(*c) * 255 + a / 2) / a).min(255) as u8; }
    }
    if !visible { return None; }
    let pixels = crate::Pixels::new();
    pixels.set(side as u32, side as u32, rgba);
    Some((pixels, Placement { left: -(pad as i32), top: (side - baseline) as i32, width: side as u32, height: side as u32 }))
}