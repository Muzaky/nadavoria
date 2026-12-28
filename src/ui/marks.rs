//! The small marks that say where a song is from. They are white, and the window gives them the colour of
//! the words beside them.

use std::{cell::RefCell, collections::HashMap};

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use tiny_skia::{BlendMode, Color, FillRule, LineCap, Paint, Path, PathBuilder, Pixmap, Rect, Stroke, Transform};

thread_local!(static DRAWN: RefCell<HashMap<(bool, u32), Image>> = RefCell::default());

/// Spotify's mark or YouTube's, `px` pixels wide.
pub fn mark(spotify: bool, px: u32) -> Image {
    DRAWN.with_borrow_mut(|all| {
        all.entry((spotify, px)).or_insert_with(|| draw(spotify, px).unwrap_or_default()).clone()
    })
}

/// On a grid of 24 x 24.
fn draw(spotify: bool, px: u32) -> Option<Image> {
    let mut to = Pixmap::new(px, px)?;
    let size = Transform::from_scale(px as f32 / 24.0, px as f32 / 24.0);
    let mut ink = Paint { anti_alias: true, ..Paint::default() };
    ink.set_color(Color::WHITE);
    let hole = Paint { blend_mode: BlendMode::DestinationOut, ..ink.clone() };
    if spotify {
        to.fill_path(&PathBuilder::from_circle(12.0, 12.0, 11.5)?, &ink, FillRule::Winding, size, None);
        for (from, over, end, width) in [
            ((5.2, 8.7), (12.6, 6.3), (19.0, 10.0), 2.3),
            ((5.9, 12.5), (12.2, 10.6), (17.7, 13.8), 2.0),
            ((6.5, 16.1), (11.9, 14.6), (16.4, 17.3), 1.7),
        ] {
            let mut b = PathBuilder::new();
            b.move_to(from.0, from.1);
            b.quad_to(over.0, over.1, end.0, end.1);
            let line = Stroke { width, line_cap: LineCap::Round, ..Stroke::default() };
            to.stroke_path(&b.finish()?, &hole, &line, size, None);
        }
    } else {
        to.fill_path(&rounded(0.5, 3.8, 23.0, 16.4, 4.6)?, &ink, FillRule::Winding, size, None);
        let mut b = PathBuilder::new();
        b.move_to(9.6, 8.2);
        b.line_to(16.2, 12.0);
        b.line_to(9.6, 15.8);
        b.close();
        to.fill_path(&b.finish()?, &hole, FillRule::Winding, size, None);
    }
    let pixels = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(to.data(), px, px);
    Some(Image::from_rgba8_premultiplied(pixels))
}

fn rounded(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Path> {
    let c = Rect::from_xywh(x, y, w, h)?;
    let mut b = PathBuilder::new();
    b.move_to(c.left() + r, c.top());
    b.line_to(c.right() - r, c.top());
    b.quad_to(c.right(), c.top(), c.right(), c.top() + r);
    b.line_to(c.right(), c.bottom() - r);
    b.quad_to(c.right(), c.bottom(), c.right() - r, c.bottom());
    b.line_to(c.left() + r, c.bottom());
    b.quad_to(c.left(), c.bottom(), c.left(), c.bottom() - r);
    b.line_to(c.left(), c.top() + r);
    b.quad_to(c.left(), c.top(), c.left() + r, c.top());
    b.close();
    b.finish()
}
