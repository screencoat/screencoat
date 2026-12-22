//! Frosted backdrop for toolbars drawn over a frozen screenshot.
//!
//! The system blurs what is *behind a window*, but the capture overlay paints
//! the screenshot inside its own window, and GPUI has no backdrop filter. The
//! frame is frozen, so one small blurred copy serves the whole session; each
//! card shows the part it covers, enlarged by the GPU.

use std::sync::Arc;

use gpui_kit::{Bounds, Pixels, RenderImage, Size};
use image::RgbaImage;

/// Physical pixels per blurred pixel.
const REDUCE: u32 = 8;
/// Three box passes of this radius approximate a gaussian.
const RADIUS: usize = 2;

struct Pane {
    bounds: Bounds<Pixels>,
    render: Arc<RenderImage>,
}

/// The blurred frame and the piece shown under each card.
#[derive(Default)]
pub struct Backdrop {
    blurred: Option<RgbaImage>,
    panes: [Option<Pane>; 2],
}

/// The cards of one overlay.
#[derive(Clone, Copy)]
pub enum Card {
    Toolbar,
    Style,
}

impl Backdrop {
    /// The backdrop of `card` at `bounds` in a `viewport` that `frame` fills.
    /// The second value is a replaced image: the caller must free it with
    /// `drop_image`.
    pub fn pane(
        &mut self,
        card: Card,
        bounds: Bounds<Pixels>,
        viewport: Size<Pixels>,
        frame: &RgbaImage,
    ) -> (Option<Arc<RenderImage>>, Option<Arc<RenderImage>>) {
        let slot = &mut self.panes[card as usize];
        if let Some(pane) = slot.as_ref().filter(|pane| pane.bounds == bounds) {
            return (Some(pane.render.clone()), None);
        }
        if frame.width() == 0 || frame.height() == 0 || viewport.width.as_f32() <= 0. {
            return (None, None);
        }
        let blurred = self.blurred.get_or_insert_with(|| blur(reduce(frame)));
        let render = crate::session::render_image(&crop(blurred, bounds, viewport));
        let stale = slot
            .replace(Pane {
                bounds,
                render: render.clone(),
            })
            .map(|pane| pane.render);
        (Some(render), stale)
    }
}

/// Average a sparse grid of each block; the blur hides the skipped pixels.
fn reduce(frame: &RgbaImage) -> RgbaImage {
    let (width, height) = frame.dimensions();
    RgbaImage::from_fn(width.div_ceil(REDUCE), height.div_ceil(REDUCE), |x, y| {
        let mut sum = [0u32; 3];
        for dy in [1, 3, 5, 7] {
            for dx in [1, 3, 5, 7] {
                let pixel = frame.get_pixel(
                    (x * REDUCE + dx).min(width - 1),
                    (y * REDUCE + dy).min(height - 1),
                );
                for (sum, value) in sum.iter_mut().zip(pixel.0) {
                    *sum += u32::from(value);
                }
            }
        }
        let [r, g, b] = sum.map(|sum| (sum / 16) as u8);
        image::Rgba([r, g, b, 255])
    })
}

fn blur(mut image: RgbaImage) -> RgbaImage {
    for _ in 0..3 {
        // Blurring rows into a transposed copy twice covers both axes.
        image = blur_rows_transposed(&image);
        image = blur_rows_transposed(&image);
    }
    image
}

fn blur_rows_transposed(image: &RgbaImage) -> RgbaImage {
    let last = image.width() as usize - 1;
    RgbaImage::from_fn(image.height(), image.width(), |row, column| {
        let column = column as usize;
        let mut sum = [0u32; 4];
        for offset in 0..=2 * RADIUS {
            let x = (column + offset).saturating_sub(RADIUS).min(last);
            for (sum, value) in sum.iter_mut().zip(image.get_pixel(x as u32, row).0) {
                *sum += u32::from(value);
            }
        }
        image::Rgba(sum.map(|sum| (sum / (2 * RADIUS as u32 + 1)) as u8))
    })
}

fn crop(blurred: &RgbaImage, bounds: Bounds<Pixels>, viewport: Size<Pixels>) -> RgbaImage {
    let span = |start: Pixels, length: Pixels, total: Pixels, pixels: u32| {
        let ratio = pixels as f32 / total.as_f32().max(1.);
        let first = ((start.as_f32() * ratio).floor().max(0.) as u32).min(pixels - 1);
        let count = ((length.as_f32() * ratio).ceil() as u32).clamp(1, pixels - first);
        (first, count)
    };
    let (x, width) = span(
        bounds.origin.x,
        bounds.size.width,
        viewport.width,
        blurred.width(),
    );
    let (y, height) = span(
        bounds.origin.y,
        bounds.size.height,
        viewport.height,
        blurred.height(),
    );
    image::imageops::crop_imm(blurred, x, y, width, height).to_image()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{point, px, size};

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn a_flat_frame_keeps_its_color_and_an_edge_becomes_soft() {
        let flat = RgbaImage::from_pixel(100, 60, image::Rgba([10, 20, 30, 255]));
        let blurred = blur(reduce(&flat));
        assert_eq!(blurred.dimensions(), (13, 8));
        assert!(blurred.pixels().all(|pixel| pixel.0 == [10, 20, 30, 255]));

        let edge = RgbaImage::from_fn(320, 80, |x, _| {
            image::Rgba([if x < 160 { 0 } else { 255 }, 0, 0, 255])
        });
        let blurred = blur(reduce(&edge));
        assert_eq!(blurred.get_pixel(0, 5).0[0], 0);
        let middle = blurred.get_pixel(20, 5).0[0];
        assert!((60..200).contains(&middle), "{middle}");
    }

    #[test]
    fn a_pane_is_reused_until_the_card_moves() {
        let frame = RgbaImage::from_pixel(1600, 800, image::Rgba([9, 9, 9, 255]));
        let viewport = size(px(800.), px(400.));
        let mut backdrop = Backdrop::default();
        let at = rect(100., 50., 400., 40.);
        let (first, stale) = backdrop.pane(Card::Toolbar, at, viewport, &frame);
        assert!(stale.is_none());
        let (again, stale) = backdrop.pane(Card::Toolbar, at, viewport, &frame);
        assert!(stale.is_none());
        assert_eq!(first.as_ref().unwrap().id, again.unwrap().id);
        // A card partly outside the viewport must not read past the frame.
        let (_, stale) =
            backdrop.pane(Card::Toolbar, rect(780., 390., 400., 40.), viewport, &frame);
        assert_eq!(stale.unwrap().id, first.unwrap().id);
    }
}
