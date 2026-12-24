//! What is dragged, drawn see-through under the pointer. GPUI can't draw outside of its windows,
//! so this is drawn here once, and shown by GPUI in the window and by the desktop outside.

use std::sync::{Arc, Mutex, OnceLock};

use cosmic_text::{
    Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Style as Slant, SwashCache, SwashContent,
    Weight, Wrap,
};
use gpui::{Bounds, Font, FontStyle, Hsla, Pixels, Point, RenderImage, Rgba, point, px, size};

use super::theme::{hex, sans_font, z};

/// How much of what is under it a picture hides.
const OPACITY: f32 = 0.75;
/// Not wider or higher than a large screen.
const MOST: f32 = 4096.;
/// An image is made smaller to fit in a square of this size.
const IMAGE: f32 = 200.;

pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// Its pixels to one of the window's.
    pub scale: f32,
    /// Where the pointer is on it, in the window's pixels.
    pub pointer: Point<Pixels>,
    /// Blue, green, red and alpha, which the others are multiplied by.
    pub pixels: Vec<u8>,
}

impl Picture {
    pub fn size(&self) -> gpui::Size<Pixels> {
        size(
            px(self.width as f32 / self.scale),
            px(self.height as f32 / self.scale),
        )
    }

    /// For GPUI, which doesn't multiply.
    pub fn image(&self) -> Option<Arc<RenderImage>> {
        let mut pixels = self.pixels.clone();
        for pixel in pixels.as_chunks_mut::<4>().0 {
            let alpha = u32::from(pixel[3]).max(1);
            for part in &mut pixel[..3] {
                *part = (u32::from(*part) * 255 / alpha).min(255) as u8;
            }
        }
        let pixels = image::RgbaImage::from_raw(self.width, self.height, pixels)?;
        Some(Arc::new(RenderImage::new(vec![image::Frame::new(pixels)])))
    }
}

/// A part of a line, in one style.
pub struct Run<'a> {
    pub text: &'a str,
    pub font: &'a Font,
    pub size: Pixels,
    pub colour: Hsla,
    /// In ems.
    pub tracking: f32,
    /// The left end of its baseline.
    pub at: Point<Pixels>,
}

/// Reads the installed fonts, which takes a moment, before they are needed.
pub fn prepare() {
    std::thread::spawn(fonts);
}

fn fonts() -> &'static Mutex<(FontSystem, SwashCache)> {
    static FONTS: OnceLock<Mutex<(FontSystem, SwashCache)>> = OnceLock::new();
    FONTS.get_or_init(|| Mutex::new((FontSystem::new(), SwashCache::new())))
}

/// Something to draw on: a part of the window, in its coordinates.
pub struct Canvas {
    area: Bounds<Pixels>,
    scale: f32,
    width: usize,
    height: usize,
    /// Red, green, blue and alpha, which the others are multiplied by.
    pixels: Vec<[f32; 4]>,
}

impl Canvas {
    pub fn new(area: Bounds<Pixels>, scale: f32) -> Self {
        let length = |length: Pixels| (f32::from(length) * scale).ceil().clamp(1., MOST) as usize;
        let (width, height) = (length(area.size.width), length(area.size.height));
        Self {
            area,
            scale,
            width,
            height,
            pixels: vec![[0.; 4]; width * height],
        }
    }

    fn put(&mut self, x: i32, y: i32, colour: Rgba, cover: f32) {
        let (Ok(x), Ok(y)) = (usize::try_from(x), usize::try_from(y)) else {
            return;
        };
        if x >= self.width || y >= self.height {
            return;
        }
        let alpha = colour.a * cover;
        let under = &mut self.pixels[y * self.width + x];
        for (part, over) in under.iter_mut().zip([colour.r, colour.g, colour.b, 1.]) {
            *part = over * alpha + *part * (1. - alpha);
        }
    }

    /// In the canvas's own pixels.
    fn place(&self, at: Point<Pixels>) -> (f32, f32) {
        let at = at - self.area.origin;
        (f32::from(at.x) * self.scale, f32::from(at.y) * self.scale)
    }

    pub fn fill(&mut self, area: Bounds<Pixels>, radius: Pixels, colour: Hsla) {
        let (left, top) = self.place(area.origin);
        let (right, bottom) = self.place(area.bottom_right());
        let radius = f32::from(radius) * self.scale;
        let colour = Rgba::from(colour);
        for y in top.max(0.) as i32..bottom.ceil().min(self.height as f32) as i32 {
            for x in left.max(0.) as i32..right.ceil().min(self.width as f32) as i32 {
                // How far the pixel's middle is from the rounded edge.
                let far = |at: i32, low: f32, high: f32| {
                    let at = at as f32 + 0.5;
                    (low + radius - at).max(at - high + radius)
                };
                let (dx, dy) = (far(x, left, right), far(y, top, bottom));
                let outside = dx.max(0.).hypot(dy.max(0.)) + dx.max(dy).min(0.) - radius;
                self.put(x, y, colour, (0.5 - outside).clamp(0., 1.));
            }
        }
    }

    pub fn write(&mut self, run: &Run) {
        let (x, y) = self.place(run.at);
        let Ok(mut fonts) = fonts().lock() else {
            return;
        };
        let (system, cache) = &mut *fonts;
        let buffer = shape(run, system);
        let plain = Rgba::from(run.colour);
        for line in buffer.layout_runs() {
            for glyph in line.glyphs {
                let glyph = glyph.physical((x, y), self.scale);
                let Some(image) = cache.get_image(system, glyph.cache_key) else {
                    continue;
                };
                let (left, top) = (
                    glyph.x + image.placement.left,
                    glyph.y - image.placement.top,
                );
                let width = image.placement.width as usize;
                let colours = image.content != SwashContent::Mask;
                let wide = if colours { 4 } else { 1 };
                for (at, pixel) in image.data.chunks_exact(wide).enumerate() {
                    let (x, y) = (left + (at % width) as i32, top + (at / width) as i32);
                    let part = |at: usize| f32::from(pixel[at]) / 255.;
                    if colours {
                        let colour = Rgba {
                            r: part(0),
                            g: part(1),
                            b: part(2),
                            a: 1.,
                        };
                        self.put(x, y, colour, part(3));
                    } else {
                        self.put(x, y, plain, part(0));
                    }
                }
            }
        }
    }

    pub fn finish(self, pointer: Point<Pixels>) -> Picture {
        let part = |part: f32| (part * OPACITY * 255.).round() as u8;
        let pixels = self.pixels.iter();
        Picture {
            width: self.width as u32,
            height: self.height as u32,
            scale: self.scale,
            pointer: pointer - self.area.origin,
            pixels: pixels
                .flat_map(|[r, g, b, a]| [part(*b), part(*g), part(*r), part(*a)])
                .collect(),
        }
    }
}

fn shape(run: &Run, system: &mut FontSystem) -> Buffer {
    let size = f32::from(run.size);
    let attrs = Attrs::new()
        .family(Family::Name(&run.font.family))
        .weight(Weight(run.font.weight.0 as u16))
        .style(match run.font.style {
            FontStyle::Normal => Slant::Normal,
            FontStyle::Italic => Slant::Italic,
            FontStyle::Oblique => Slant::Oblique,
        })
        .letter_spacing(run.tracking);
    let mut buffer = Buffer::new(system, Metrics::new(size, size));
    buffer.set_wrap(Wrap::None);
    buffer.set_text(run.text, &attrs, Shaping::Advanced, None);
    buffer.shape_until_scroll(system, false);
    buffer
}

fn width(run: &Run) -> Pixels {
    let Ok(mut fonts) = fonts().lock() else {
        return px(0.);
    };
    let buffer = shape(run, &mut fonts.0);
    px(buffer.layout_runs().map(|line| line.line_w).sum())
}

/// A link: its text over where it goes, on a label.
pub fn link(label: &str, url: &str, scale: f32) -> Picture {
    const PAD: f32 = 4.;
    const WIDEST: f32 = 300.;
    let fonts = [sans_font(700.), sans_font(400.)];
    let lines = [(label, 12., 13.), (url, 11., 29.)];
    let mut shown = Vec::new();
    for ((text, size, baseline), font) in lines.into_iter().zip(&fonts) {
        let mut text = text.replace('\n', " ");
        let run = |text: &str| {
            width(&Run {
                text,
                font,
                size: z(size),
                colour: gpui::black(),
                tracking: 0.,
                at: Point::default(),
            })
        };
        let mut wide = run(&text);
        while wide > z(WIDEST) {
            // Nearer to what fits each time, and at least a letter shorter.
            let letters = text.trim_end_matches('…').chars().count();
            let fit = (letters as f32 * (z(WIDEST) / wide)) as usize;
            let keep = fit.min(letters.saturating_sub(1));
            text = text.chars().take(keep).chain(['…']).collect();
            wide = run(&text);
        }
        shown.push((text, z(size), z(baseline + PAD), wide));
    }
    let wide = shown.iter().map(|line| line.3).fold(px(0.), Pixels::max);
    let area = Bounds::new(Point::default(), size(wide + z(PAD * 2.), z(34. + PAD)));
    let mut canvas = Canvas::new(area, scale);
    canvas.fill(area, z(5.), hex(0x8c8c8c));
    for ((text, size, baseline, _), font) in shown.iter().zip(&fonts) {
        canvas.write(&Run {
            text,
            font,
            size: *size,
            colour: gpui::black(),
            tracking: 0.,
            at: point(z(PAD), *baseline),
        });
    }
    canvas.finish(point(area.size.width / 2., px(-2.)))
}

/// An image shown at `area`, dragged from `pointer`.
pub fn image(
    bytes: &[u8],
    area: Bounds<Pixels>,
    pointer: Point<Pixels>,
    scale: f32,
) -> Option<Picture> {
    let small = (px(IMAGE) / area.size.width.max(area.size.height)).min(1.);
    let shown = Bounds::new(Point::default(), area.size.map(|side| side * small));
    let mut canvas = Canvas::new(shown, scale);
    let (width, height) = (canvas.width as u32, canvas.height as u32);
    let pixels = image::load_from_memory(bytes)
        .ok()?
        .resize_exact(width, height, image::imageops::FilterType::Triangle)
        .into_rgba8();
    for (x, y, pixel) in pixels.enumerate_pixels() {
        let [r, g, b, a] = pixel.0.map(|part| f32::from(part) / 255.);
        canvas.put(x as i32, y as i32, Rgba { r, g, b, a: 1. }, a);
    }
    Some(canvas.finish((pointer - area.origin) * small))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_see_through() {
        let area = Bounds::new(point(px(10.), px(10.)), size(px(4.), px(4.)));
        let mut canvas = Canvas::new(area, 2.);
        canvas.fill(area, px(1.), gpui::red());
        let picture = canvas.finish(point(px(12.), px(11.)));
        assert_eq!((picture.width, picture.height), (8, 8));
        assert_eq!(picture.pointer, point(px(2.), px(1.)));
        let middle = &picture.pixels[(4 * 8 + 4) * 4..][..4];
        assert_eq!(middle, [0, 0, 191, 191]);
        assert!(picture.pixels[3] < 191, "the corner is rounded");
    }

    #[test]
    fn writes_text() {
        let area = Bounds::new(Point::default(), size(px(100.), px(20.)));
        let mut canvas = Canvas::new(area, 1.);
        canvas.write(&Run {
            text: "Text",
            font: &gpui::font("sans-serif"),
            size: px(16.),
            colour: gpui::white(),
            tracking: 0.,
            at: point(px(0.), px(15.)),
        });
        let covered = canvas.pixels.iter().filter(|pixel| pixel[3] > 0.5).count();
        assert!((20..600).contains(&covered), "{covered}");
    }
}
