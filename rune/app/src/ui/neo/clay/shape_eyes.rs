//! Textured shapes only. Cache cropped lid sprites, not full avatar-sized layers.
use super::{Look, artwork, pixels};
use image::{GrayImage, Luma, Rgba, RgbaImage, imageops};
use rune::{El, Pixels, el};
use std::{cell::RefCell, collections::HashMap};

const SIZE: u32 = 256;

// Sample the pitted lower portion of each original plate at 1:1 scale. Remove
// broad body lighting before mapping the relief into the matte black range.
fn texture(shape: usize) -> GrayImage {
    let raw = artwork(shape);
    let dy = [0.244, 0.21, 0.26, 0.21, 0.12, 0.23, 0.21, 0.12][shape];
    let plate = imageops::thumbnail(&raw, SIZE, SIZE);
    let sample = GrayImage::from_fn(SIZE, SIZE, |x,y| {
        let sy = (y + (dy * SIZE as f32).round() as u32).min(SIZE-1);
        Luma([plate.get_pixel(x.saturating_sub(14),sy)[0]])
    });
    let broad = imageops::fast_blur(&sample, 0.019 * SIZE as f32);
    let detail = |x,y| sample[(x,y)][0] as f32 - broad[(x,y)][0] as f32;
    let (x,y,w,h) = if matches!(shape,4|7) {(97,136,62,36)} else {(100,87,92,51)};
    let mut sum = 0.;
    let mut squares = 0.;
    for j in y..y+h {
        for i in x..x+w {
            let d = detail(i,j);
            sum += d;
            squares += d*d;
        }
    }
    let n = (w*h) as f32;
    let contrast = (squares/n - (sum/n).powi(2)).max(1.).sqrt();
    GrayImage::from_fn(SIZE,SIZE,|x,y| {
        let d = detail(x,y)/contrast;
        Luma([(31. + 31.*(0.8*d).tanh() + 13.*(d-0.8).max(0.)) as u8])
    })
}

fn sprite(look: Look, side: usize, step: usize, clay: &GrayImage) -> (u32,u32,RgbaImage) {
    let path = super::super::eye(look,side,step);
    let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">{path}</svg>"#);
    let tree = resvg::usvg::Tree::from_str(&svg, &Default::default()).unwrap();
    let scale = SIZE as f32/100.;
    let bounds = tree.root().abs_bounding_box();
    let x = (bounds.x()*scale - 12.) as u32;
    let y = (bounds.y()*scale - 12.) as u32;
    let w = SIZE.min((bounds.right()*scale + 12.).ceil() as u32)-x;
    let h = SIZE.min((bounds.bottom()*scale + 12.).ceil() as u32)-y;
    let mut mask = resvg::tiny_skia::Pixmap::new(w,h).unwrap();
    let transform = resvg::tiny_skia::Transform::from_scale(scale,scale).post_translate(-(x as f32),-(y as f32));
    resvg::render(&tree,transform,&mut mask.as_mut());
    let alpha = GrayImage::from_fn(w,h,|i,j| Luma([mask.pixels()[(j*w+i) as usize].alpha()]));
    let radius = match look.shape { 4|7 => 7.6, 3 => 8.8, _ => 11.7 };
    let soft = imageops::fast_blur(&alpha, radius*0.23);
    let contact = imageops::fast_blur(&alpha, radius*0.115);
    let at = |i,j| soft[(i,j)][0] as f32;
    let rgba = RgbaImage::from_fn(w,h,|i,j| {
        if i==0 || j==0 || i+1==w || j+1==h { return Rgba([0;4]); }
        let slope = at(i,j+1)-at(i,j-1) + 0.65*(at(i+1,j)-at(i-1,j));
        let rim = (slope*radius*15./510.).clamp(-22.,21.);
        let ink = (clay[(x+i,y+j)][0] as f32 + rim).clamp(4.,89.);
        let a = alpha[(i,j)][0] as f32;
        let shade = 0.53*(0.58*contact[(i-1,j-1)][0] as f32 + 0.42*at(i-1,j.saturating_sub(2)));
        let shadow = shade*(1.-a/255.);
        let opacity = a+shadow;
        let channel = |c| ((ink*a+c*shadow)/opacity.max(1.)) as u8;
        Rgba([channel(27.),channel(19.),channel(16.),opacity as u8])
    });
    (x,y,rgba)
}

#[derive(Default)]
struct Cache {
    textures: HashMap<usize,GrayImage>,
    lids: HashMap<(usize,usize,usize,usize),([f32;4],Pixels,Pixels)>,
}

pub(in crate::ui::neo) fn shape_eye(look: Look, size: f32, side: usize, step: usize) -> El {
    thread_local! { static CACHE: RefCell<Cache> = RefCell::default(); }
    CACHE.with_borrow_mut(|Cache { textures, lids }| {
        let (rect, large, small) = lids.entry((look.shape,look.face,side,step)).or_insert_with(|| {
            let clay = textures.entry(look.shape).or_insert_with(|| texture(look.shape));
            let (x,y,im) = sprite(look,side,step,clay);
            let small = imageops::thumbnail(&im,im.width()/3,im.height()/3);
            ([x,y,im.width(),im.height()].map(|v| v as f32/SIZE as f32), pixels(im), pixels(small))
        });
        let [x,y,w,h] = rect.map(|v| size*v);
        el().w(size).h(size).child(el().absolute(x,y).w(w).h(h).pixels(if size<=44. { small } else { large }))
    })
}

#[test]
fn neo_textured_lids_keep_matte_relief_and_blink_on_every_shape() {
    for shape in 0..super::super::SHAPES.len() {
        let clay = texture(shape);
        let look = Look { shape, ..Default::default() };
        for side in 0..2 {
            let (_,_,open) = sprite(look,side,6,&clay);
            let (_,_,closed) = sprite(look,side,0,&clay);
            let ink: Vec<_> = open.pixels().filter(|p| p[3]==255).map(|p| p[0]).collect();
            assert!(ink.iter().all(|&v| v<=89));
            assert!(ink.iter().any(|&v| v<16) && ink.iter().any(|&v| v>42));
            assert!(closed.pixels().filter(|p| p[3]>200).count() < ink.len()/3);
        }
    }
}