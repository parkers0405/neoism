//! Markdown PDF export and source positions for ink anchoring.

pub mod pdf;

pub use pdf::{markdown_to_pdf, LayoutItem, RenderedPdf};

/// A **deterministic** v4-shaped UUID derived purely from `seed`. Same
/// seed → same UUID, which is what makes re-syncing idempotent: key it by
/// a note/folder's stable path and re-pushing overwrites in place instead
/// of piling up duplicate documents.
pub fn stable_uuid(seed: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in seed.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }

    let mut bytes = [0u8; 16];
    for (i, slot) in bytes.iter_mut().enumerate() {
        h ^= (i as u64).wrapping_add(1);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
        *slot = (h >> 24) as u8;
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40; // version 4
    bytes[8] = (bytes[8] & 0x3f) | 0x80; // variant

    let h = |r: std::ops::Range<usize>| {
        bytes[r]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    format!(
        "{}-{}-{}-{}-{}",
        h(0..4),
        h(4..6),
        h(6..8),
        h(8..10),
        h(10..16)
    )
}

#[cfg(test)]
mod tests {
    use super::stable_uuid;

    #[test]
    fn stable_uuids_are_deterministic_and_shaped() {
        // Same seed → same UUID (this is what de-dups re-shares); different
        // seed → different UUID.
        assert_eq!(stable_uuid("vault/note.md"), stable_uuid("vault/note.md"));
        assert_ne!(stable_uuid("a"), stable_uuid("b"));
        let u = stable_uuid("x");
        assert_eq!(u.len(), 36);
        assert_eq!(u.as_bytes()[14], b'4'); // version nibble
    }
}
