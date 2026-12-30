//! One shared plate per sculpture. Only pupils and eyelids move inside the portrait pose.
use super::{Motion, Look, Pose};
use rune::{El, Pixels, el};
use std::{cell::RefCell, collections::HashMap, sync::LazyLock};
mod shape_eyes;
pub(super) use shape_eyes::shape_eye;

pub(crate) const CLAY: [&str; Look::CLAY_COUNT] = [
    "Dough", "Burger", "Steak", "Phone", "Milk", "Roast", "Hand", "Head",
    "Mushroom", "Clock", "Strawberry", "Teapot",
    "Toaster", "Pear", "TV", "Candle", "Boot", "Aubergine", "Donut",
    "Beehive", "Whiskers", "Sailor", "Pigtails", "Specs", "Chef", "Punk", "Elder",
    "Gardener", "Aviator", "Bob", "Surfer", "Artist", "Ponytail", "Fisher", "Wizard",
    "Molar", "Brain", "Eyeball", "Dentures", "Nose", "Moon", "Egg", "Butter",
    "Computer", "Lamp", "Pigeon", "Snail", "Loki",
];
const EYEBALL: usize = 41;
pub(super) fn single_eye(id: usize) -> bool { EYES[slot(id)].len() == 1 }
pub(super) const DENTURES: usize = 42;
type Anchor = [f32; 5]; // x, y, radius in 100 units, then pupil bias in radii
static EYES: LazyLock<[Vec<Anchor>; CLAY.len()]> = LazyLock::new(|| {
    let anchors: Vec<Vec<Anchor>> = serde_json::from_str(include_str!("../../../assets/clay/anchors.json")).unwrap();
    anchors.try_into().expect("one anchor set per Clay avatar")
});

macro_rules! plates {
    ($($id:literal),*) => { [$(include_bytes!(concat!("../../../assets/clay/", $id, ".webp")).as_slice()),*] };
}
const PLATES: [&[u8]; CLAY.len()] = plates!(0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,20,21,22,23,24,25,26,27,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51);

fn slot(id: usize) -> usize {
    Look::CLAY_IDS.binary_search(&id).expect("validated Clay ID")
}

// Aperture, inward slope, curvature, vertical bias, iris size and gaze bias, in FACES order.
const STYLES: [[f32; 7]; super::FACES.len()] = [
    [1.,0.,0.,0.,1.,0.,0.], [0.94,-0.1,0.,-0.08,0.79,0.,-0.16],
    [1.,0.,0.,0.,0.56,0.,0.], [1.,0.,0.,0.,1.24,0.,-0.12],
    [0.43,0.,0.49,-0.28,1.03,0.,-0.06], [0.09,0.,0.69,-0.39,1.,0.,0.],
    [0.36,0.52,0.,0.12,0.89,0.,0.11], [0.61,-0.48,0.,0.18,0.94,0.,0.26],
    [0.98,-0.31,0.,0.19,0.44,0.,0.26], [0.32,0.16,0.,0.04,0.95,-0.25,0.],
    [0.62,-0.22,0.,0.04,0.88,0.08,-0.16], [0.84,0.06,0.,-0.03,0.84,0.16,-0.15],
    [0.29,-0.28,0.13,-0.16,1.06,0.,-0.2], [0.51,-0.21,0.,0.24,0.73,0.21,0.22],
    [0.265,0.,0.,0.116,1.,0.,0.], [0.11,0.,-0.32,0.3,0.93,0.,0.2],
];

fn style(face: usize, side: usize) -> [f32; 7] {
    let mut s = STYLES[face];
    if face == 10 {
        s[0] += [-0.31,0.33][side];
        s[3] += [0.16,-0.14][side];
    } else if face == 11 {
        s[4] *= [1.14,0.74][side];
        s[0] -= side as f32 * 0.24;
    }
    s
}

fn position(id: usize, eye: Anchor, s: [f32;7], gaze: [f32;2]) -> [f32;2] {
    let x = eye[3] + s[5] + gaze[0]*0.12;
    let y = eye[4] + s[6] + gaze[1]*0.12;
    let radius = if id == EYEBALL { 0.61 } else { 0.534 };
    let reach = (0.95-radius*s[4]).min(0.38);
    let factor = reach / reach.max(x.hypot(y));
    [x*factor,y*factor]
}

pub(super) fn track(pose: &Pose, index: usize, face: usize, k: f32, gaze: [f32;2]) {
    for (side,&eye) in EYES[slot(index)].iter().enumerate() {
        let s = style(face,side);
        let rest = position(index,eye,s,[0.;2]);
        let target = position(index,eye,s,gaze);
        pose.pupils[side].set(std::array::from_fn(|i| (target[i]-rest[i])*eye[2]*0.28*k));
    }
}

fn pixels(im: image::RgbaImage) -> Pixels {
    let p = Pixels::new();
    p.set(im.width(),im.height(),im.into_raw());
    p
}

fn artwork(shape: usize) -> image::RgbaImage {
    const BODIES: [&[u8]; super::SHAPES.len()] = [
        include_bytes!("../../../assets/shapes/0.webp"), include_bytes!("../../../assets/shapes/1.webp"),
        include_bytes!("../../../assets/shapes/2.webp"), include_bytes!("../../../assets/shapes/3.webp"),
        include_bytes!("../../../assets/shapes/4.webp"), include_bytes!("../../../assets/shapes/5.webp"),
        include_bytes!("../../../assets/shapes/6.webp"), include_bytes!("../../../assets/shapes/7.webp"),
    ];
    image::load_from_memory_with_format(BODIES[shape], image::ImageFormat::WebP).unwrap().into_rgba8()
}

pub(super) fn shape(look: Look, size: f32) -> El {
    thread_local! {
        static SHAPES: RefCell<HashMap<(usize,u32),(Pixels,Pixels)>> = RefCell::new(HashMap::new());
    }
    SHAPES.with_borrow_mut(|cache| {
        let colour = super::shape_colour(look);
        // Bound the cache now that custom colours are not a finite palette.
        if cache.len() >= 80 && !cache.contains_key(&(look.shape,colour)) {
            cache.retain(|&(_,c),_| super::COLORS.iter().any(|&(_,preset)| c==preset));
        }
        let (large,small) = cache.entry((look.shape,colour)).or_insert_with(|| {
            let mut body = artwork(look.shape);
            let [_,r,g,b] = colour.to_be_bytes();
            for pixel in body.pixels_mut() {
                let light = pixel[0] as f32;
                for (channel, target) in pixel.0[..3].iter_mut().zip([r,g,b]) {
                    let base = target as f32;
                    *channel = (base * (light/207.).min(1.) + (255.-base) * ((light-207.)/48.).max(0.)) as u8;
                }
            }
            let small = pixels(image::imageops::thumbnail(&body,84,84));
            (pixels(body),small)
        });
        el().w(size).h(size).pixels(if size<=44. { small } else { large })
    })
}

// Fit the visible silhouette to Classic Circle's 98-unit diameter. Ignore
// resampling fringe when measuring, but keep the entire plate when drawing.
fn fit(body: &image::RgbaImage) -> (f32, [f32; 2]) {
    let side = body.width();
    let (mut left, mut top, mut right, mut bottom) = (side, side, 0, 0);
    for (x,y,p) in body.enumerate_pixels() {
        if p[3] < 16 { continue; }
        left = left.min(x);
        top = top.min(y);
        right = right.max(x+1);
        bottom = bottom.max(y+1);
    }
    if right == 0 { return (1., [0.;2]); }
    let span = (right-left).max(bottom-top) as f32;
    let scale = 0.98 * side as f32 / span;
    let offset = [left+right,top+bottom].map(|sum| (1. - sum as f32 / side as f32) * 0.5 * scale);
    (scale, offset)
}

struct Plate {
    fit: (f32, [f32; 2]),
    jaw: Option<Pixels>,
    body: Pixels,
    small: Pixels,
    pupil: Pixels,
    skin: image::RgbaImage,
    lids: HashMap<(usize,usize,usize),Pixels>,
}

// Red and green store feature coverage for the sculpted and smooth faces respectively.
fn dough(body: &mut image::RgbaImage, skin: &mut image::RgbaImage, look: Look) {
    if look.dough_color == 0 && look.dough_rgb.is_none() { return; }
    let mask = image::load_from_memory_with_format(include_bytes!("../../../assets/dough-mask.webp"),
        image::ImageFormat::WebP).unwrap().into_rgb8();
    let [_,r,g,b] = super::COLORS[look.dough_color].1.to_be_bytes();
    let tint = |pixel: &mut image::Rgba<u8>, keep: u8| {
        // Retain the sculpt's luminance, including highlights, dents and contact shadows.
        let light = (pixel[0] as f32 + 2.*pixel[1] as f32 + pixel[2] as f32) / 812.;
        for (channel, target) in pixel.0[..3].iter_mut().zip(look.dough_rgb.unwrap_or([r,g,b])) {
            let value = target as f32 * light.min(1.) + (255-target) as f32 * (light-1.).max(0.);
            *channel = (value + (*channel as f32 - value) * (keep as f32/255.)).round() as u8;
        }
    };
    for (pixel,coverage) in body.pixels_mut().zip(mask.pixels()) {
        tint(pixel,coverage[0]);
    }
    for pixel in skin.pixels_mut() { tint(pixel,0); }
}

impl Plate {
    fn new(index: usize, look: Look) -> Self {
        #[cfg(test)]
        let started = std::time::Instant::now();
        let atlas = image::load_from_memory_with_format(PLATES[index],image::ImageFormat::WebP).unwrap().into_rgba8();
        let crop = |x,y,w,h| image::imageops::crop_imm(&atlas,x,y,w,h).to_image();
        let mut body = crop(0,0,288,288);
        let fit = fit(&body);
        let mut skin = crop(0,288,192,96);
        if index == 0 { dough(&mut body,&mut skin,look); }
        // The dentures plate has a transparent gap exactly at the equator.
        let jaw = (Look::CLAY_IDS[index] == DENTURES).then(|| {
            let lower = pixels(crop(0,144,288,144));
            body.as_mut()[288*144*4..].fill(0);
            lower
        });
        let small = pixels(image::imageops::thumbnail(&body,84,84));
        let plate = Self { fit, jaw, body: pixels(body), small, pupil: pixels(crop(192,288,96,96)),
               skin, lids: HashMap::new() };
        #[cfg(test)]
        {
            let (count,us) = PLATE_COST.get();
            PLATE_COST.set((count+1,us+started.elapsed().as_micros()));
        }
        plate
    }

    fn lid(&mut self, face: usize, side: usize, level: usize, style: [f32;7]) -> &Pixels {
        self.lids.entry((face,side,level)).or_insert_with(|| {
            let [a,s,c,h,..] = style;
            let f = level as f32/6.;
            let profile: [_; 64] = std::array::from_fn(|i| {
                let x = (i as f32-31.5)*2.3/64.;
                let seam = 0.11-0.17*x*x+0.017*(6.*x).sin();
                let mid = seam*(1.-f)+f*(h+s*x*if side==0 {1.} else {-1.}+c*x*x);
                (x, mid, a*f*(1.-(x/1.05).powi(2)).max(0.).sqrt())
            });
            pixels(image::RgbaImage::from_fn(64,64,|i,j| {
                let (x,mid,radius) = profile[i as usize];
                let y = (j as f32-31.5)*2.3/64.;
                let edge = (y-mid).abs()-radius;
                let mut alpha = ((1.099-x.hypot(y))*21.).clamp(0.,1.);
                if level>0 { alpha *= (edge*28.+0.61).clamp(0.,1.); }
                let shade = 1.-0.93*(-(edge/0.052).powi(2)).exp()+0.1*(-((edge-0.095)/0.053).powi(2)).exp();
                let mut p = *self.skin.get_pixel(side as u32*96+i*3/2,j*3/2);
                for u in &mut p.0[..3] { *u = (*u as f32*shade) as u8; }
                p[3] = (alpha*p[3] as f32) as u8;
                p
            }))
        })
    }
}

thread_local! {
    #[cfg(test)]
    pub(crate) static PLATE_COST: std::cell::Cell<(usize,u128)> = const { std::cell::Cell::new((0,0)) };
    #[cfg(test)]
    static SINGLE_SLOT: bool = std::env::var_os("SWITCH_SINGLE_SLOT").is_some();
    static CACHE: RefCell<HashMap<(usize,usize),Plate>> = RefCell::new(HashMap::new());
    // Neo and Ministers can share a sidebar. Keep recent colours together without
    // retaining a plate and lid atlas for every intermediate colour in Studio.
    static CUSTOM: RefCell<Vec<([u8;3],Plate)>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn portrait(lights: &Motion, id: usize, look: Look, size: f32, pose: Option<&Pose>) -> El {
    let face = look.face;
    let index = slot(id);
    let moving = pose.is_some();
    let draw = |plate: &mut Plate| {
        let mut body = el().w(size).h(size).pixels(if size<=44. { &plate.small } else { &plate.body });
        if let Some(jaw) = &plate.jaw {
            let lower = el().absolute(0.,size*0.5).w(size).h(size*0.5).pixels(jaw);
            body = body.child(if let Some(pose) = pose { lower.live_offset(&pose.jaw) } else { lower });
        }
        for (side,&eye) in EYES[index].iter().enumerate() {
            let [x,y,r,..] = eye.map(|v| v*size/100.);
            let s = style(face,side);
            let [dx,dy] = position(id,eye,s,[0.;2]);
            let p = r*s[4]*if id == EYEBALL {0.59} else {0.65};
            let mut pupil = el().absolute(x+r*dx-p,y+r*dy-p).w(2.*p).h(2.*p).pixels(&plate.pupil);
            if let Some(pose) = pose { pupil = pupil.live_offset(&pose.pupils[side]); }
            body = body.child(pupil);
            for (level,opacity) in lights.lids[if single_eye(id) {1} else {side}].iter().enumerate() {
                if (!moving && level!=6) || (level>=6 && s[0]>=1.) { continue; }
                let radius = 1.15*r;
                let mut lid = el().absolute(x-radius,y-radius).w(2.*radius).h(2.*radius).pixels(plate.lid(face,side,level,s));
                if moving { lid = lid.live_opacity(opacity); }
                body = body.child(lid);
            }
        }
        // Transform the whole rig, not the layout/hit box or the outer motion.
        let (scale,[x,y]) = plate.fit;
        let frame = el().w(size).h(size).child(body.absolute(x*size,y*size).scale(scale));
        if let Some(pose) = pose { frame.live_scale(&pose.scale).live_offset(&pose.body) } else { frame }
    };
    if let (0,Some(rgb)) = (id,look.dough_rgb) {
        return CUSTOM.with_borrow_mut(|plates| {
            const LIMIT: usize = 8;
            if let Some(i) = plates.iter().position(|(color,_)| *color == rgb) {
                plates[i..].rotate_left(1);
            } else {
                if plates.len() == LIMIT { plates.remove(0); }
                #[cfg(test)]
                if SINGLE_SLOT.with(|single| *single) { plates.clear(); }
                plates.push((rgb, Plate::new(index,look)));
            }
            draw(&mut plates.last_mut().unwrap().1)
        });
    }
    CACHE.with_borrow_mut(|cache| {
        let key = (index, if id == 0 { look.dough_color } else { 0 });
        draw(cache.entry(key).or_insert_with(|| Plate::new(index,look)))
    })
}