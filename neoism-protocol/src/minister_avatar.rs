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