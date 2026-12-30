//! The constellation's white sprites in the title's colour, made here and shared by every star. A Slint `colorize` is a
//! render target of its own per Image item: a new row made 53 of them, 50 to 60 ms of one frame on the PC (2026-12-27).
use slint::{Color, Image, Rgba8Pixel, SharedPixelBuffer};
use std::cell::RefCell;

/// Sprite `kind` (0 beam, 1 halo, 2 rim) as `colorize: c` would draw it: c's colour, the sprite's own shape.
pub(crate) fn of(kind: i32, c: Color) -> Image {
    thread_local! {
        static WHITE: [image::RgbaImage; 3] = [&include_bytes!("../ui/stars/beam.png")[..], include_bytes!("../ui/stars/halo.png"), include_bytes!("../ui/stars/rim.png")]
            .map(|b| image::load_from_memory(b).expect("a sprite built into the app").into_rgba8());
        static KEPT: RefCell<Vec<((i32, u32), Image)>> = Default::default();
    }
    let key = (kind, c.as_argb_encoded());
    KEPT.with_borrow_mut(|kept| {
        if let Some((_, i)) = kept.iter().find(|k| k.0 == key) { return i.clone(); }
        let made = WHITE.with(|w| {
            let w = &w[(kind as usize).min(2)];
            let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(w.width(), w.height());
            for (to, from) in buf.make_mut_slice().iter_mut().zip(w.pixels()) {
                *to = Rgba8Pixel { r: c.red(), g: c.green(), b: c.blue(), a: ((from.0[3] as u16 * c.alpha() as u16 + 127) / 255) as u8 };
            }
            Image::from_rgba8(buf)
        });
        // the last 8 colours of all three: the oldest goes
        if kept.len() >= 24 { kept.remove(0); }
        kept.push((key, made.clone()));
        made
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tint_keeps_the_shape_takes_the_colour_and_few_are_kept() {
        let c = Color::from_rgb_u8(10, 200, 30);
        let p = of(1, c).to_rgba8().unwrap();
        let halo = image::load_from_memory(include_bytes!("../ui/stars/halo.png")).unwrap().into_rgba8();
        assert_eq!((p.width(), p.height()), halo.dimensions());
        assert!(p.as_slice().iter().zip(halo.pixels()).all(|(t, w)| (t.r, t.g, t.b, t.a) == (10, 200, 30, w.0[3])));
        assert_eq!(of(1, c).to_rgba8().unwrap().as_slice().as_ptr(), p.as_slice().as_ptr(), "one copy per colour");
        for i in 0..40 { of(0, Color::from_rgb_u8(i, 0, 0)); }
        assert_ne!(of(1, c).to_rgba8().unwrap().as_slice().as_ptr(), p.as_slice().as_ptr(), "old colours are dropped");
    }
}
