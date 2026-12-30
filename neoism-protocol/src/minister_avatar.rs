use super::NeoLook;

// Cabinet stores JSON TEXT. The wire u32 uses all 32 bits, including bit 31.
// Big-endian bytes, motion = speed * 4 + 2 * !follow + !blink (default 4).
// Plain clay IDs, including hidden Loki, retain their original default motion.
// 0x10 motion body index: palette. Body 0..7 textured, 8..15 smooth, 16 Dough.
// 0x11 motion 00 clay: nondefault motion on a non-Dough clay character.
// (0x20 + motion * 17 + body) RR GG BB: full RGB, tags 0x20..=0xeb.
const PALETTE: u8 = 0x10;
const CHARACTER: u8 = 0x11;
const RGB: u8 = 0x20;
const DOUGH: u8 = 16;
const BODIES: u8 = DOUGH + 1;
const DEFAULT_MOTION: u8 = 4;

impl NeoLook {
    pub fn from_minister_avatar(id: u32) -> Option<Self> {
        let mut look = Self::default();
        if Self::valid_clay(id as usize) {
            look.clay = Some(id as usize);
            return Some(look);
        }
        let [tag, a, b, c] = id.to_be_bytes();
        let (motion, body, color, rgb) = match tag {
            CHARACTER if a != DEFAULT_MOTION && b == 0 && c != 0 && Self::valid_clay(c as usize) => {
                look.clay = Some(c as usize);
                (a, None, 0, None)
            }
            PALETTE if b <= DOUGH && c < 8 => {
                if (a, b, c) == (DEFAULT_MOTION, DOUGH, 0) { return None; }
                (a, Some(b), c as usize, None)
            }
            RGB.. => ((tag - RGB) / BODIES, Some((tag - RGB) % BODIES), 0, Some([a, b, c])),
            _ => return None,
        };
        if motion >= 12 { return None; }
        look.speed = (motion / 4) as usize;
        look.follow = motion & 2 == 0;
        look.blink = motion & 1 == 0;
        match body {
            Some(DOUGH) => {
                look.clay = Some(0);
                look.dough_color = color;
                look.dough_rgb = rgb;
            }
            Some(shape) => {
                look.shape = (shape & 7) as usize;
                look.set_clay_style(shape < 8);
                look.color = color;
                look.shape_rgb = rgb;
            }
            None => (),
        }
        Some(look)
    }

    /// Store the active identity, finish, color and motion, not inactive preferences.
    pub fn to_minister_avatar(&self) -> Option<u32> {
        if self.speed >= 3 { return None; }
        let motion = self.speed as u8 * 4 + (!self.follow as u8) * 2 + !self.blink as u8;
        let (body, color, rgb) = match self.clay {
            Some(0) if motion != DEFAULT_MOTION || self.dough_rgb.is_some() || self.dough_color != 0 => {
                (DOUGH, self.dough_color, self.dough_rgb)
            }
            Some(id) => {
                if !Self::valid_clay(id) { return None; }
                return Some(if motion == DEFAULT_MOTION { id as u32 } else {
                    u32::from_be_bytes([CHARACTER, motion, 0, id as u8])
                });
            }
            None if self.shape < Self::SHAPE_COUNT => {
                let style = if self.clay_style() { 0 } else { 8 };
                (style | self.shape as u8, self.color, self.shape_rgb)
            }
            None => return None,
        };
        if color >= 8 { return None; }
        Some(u32::from_be_bytes(match rgb {
            Some([r, g, b]) => [RGB + motion * BODIES + body, r, g, b],
            None => [PALETTE, motion, body, color as u8],
        }))
    }

    pub fn minister_avatar_choices() -> impl Iterator<Item = u32> {
        (0..Self::SHAPE_COUNT)
            .filter_map(|shape| Self { shape, ..Self::default() }.to_minister_avatar())
            .chain(Self::CLAY_IDS.into_iter().filter(|&id| Self::clay_group(id).is_some()).map(|id| id as u32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::Minister;

    fn roundtrip(mut look: NeoLook) {
        for motion in 0..12 {
            look.speed = motion / 4;
            look.follow = motion & 2 == 0;
            look.blink = motion & 1 == 0;
            transfer(look);
        }
    }

    fn transfer(look: NeoLook) {
        use crate::agent::AgentClientMessage;
        let avatar = look.to_minister_avatar().unwrap();
        let saved = Minister { name: "Juniper".into(), responsibility: String::new(), avatar };
        assert!(saved.valid());
        let message = AgentClientMessage::SetMinister {
            session_id: "test".into(), directory: "/fixture".into(), minister: Some(saved.clone()),
        };
        let bytes = serde_json::to_vec(&message).unwrap();
        let AgentClientMessage::SetMinister { minister: Some(loaded), .. } = serde_json::from_slice(&bytes).unwrap() else { panic!() };
        assert_eq!(loaded, saved);
        assert_eq!(NeoLook::from_minister_avatar(loaded.avatar), Some(look));
        let governor = AgentClientMessage::SetGovernor {
            session_id: "test".into(), directory: "/fixture".into(), governor: Some(saved.clone()),
        };
        let bytes = serde_json::to_vec(&governor).unwrap();
        let AgentClientMessage::SetGovernor { governor: Some(profile), .. } = serde_json::from_slice(&bytes).unwrap() else { panic!() };
        assert_eq!(profile, saved);
    }

    #[test]
    fn shapes_and_dough_keep_palette_and_rgb() {
        for (color, rgb) in (0..8).map(|i| (i, None)).chain(
            [[0; 3], [255; 3], [0, 15, 255], [180, 67, 9]].map(|c| (0, Some(c)))
        ) {
            roundtrip(NeoLook { clay: Some(0), dough_color: color, dough_rgb: rgb, ..Default::default() });
            for shape in 0..8 {
                let mut look = NeoLook { shape, color, shape_rgb: rgb, ..Default::default() };
                roundtrip(look);
                look.set_clay_style(false);
                roundtrip(look);
            }
        }
    }

    #[test]
    fn stable_identities_and_strict_tags() {
        let pool: Vec<_> = NeoLook::minister_avatar_choices().collect();
        assert_eq!(pool.len(), 8 + 47);
        for (shape, &avatar) in pool[..8].iter().enumerate() {
            assert_eq!(NeoLook::from_minister_avatar(avatar), Some(NeoLook { shape, ..Default::default() }));
        }
        for id in NeoLook::CLAY_IDS {
            let look = NeoLook::from_minister_avatar(id as u32).unwrap();
            assert_eq!(look.clay, Some(id));
            assert_eq!(look.to_minister_avatar(), Some(id as u32));
            roundtrip(look);
            assert_eq!(pool.contains(&(id as u32)), id != 51);
        }
        for id in [19, 28, 29, 30, 52, 9999, 0x10000008, 0x10001100, 0x10041000, 0x100c0000,
            0x11000013, 0x11000000, 0x11040001, 0x11000101, 0xec000000, u32::MAX] {
            assert!(NeoLook::from_minister_avatar(id).is_none());
        }
        for look in [NeoLook { shape: 8, ..Default::default() }, NeoLook { color: 8, ..Default::default() },
            NeoLook { speed: 3, ..Default::default() }, NeoLook { clay: Some(19), ..Default::default() }] {
            assert!(look.to_minister_avatar().is_none());
        }
    }
}