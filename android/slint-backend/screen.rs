//! The window's picture, painted by the software renderer as on Windows: Skia, which Slint uses here,
//! would more than double the app and keep a graphics context in memory.

use super::ndk::hardware_buffer_format::HardwareBufferFormat;
use super::ndk::native_window::{NativeWindow, Rect};
use i_slint_core::api::PlatformError;
use i_slint_renderer_software::{
    PremultipliedRgbaColor, RepaintBufferType, SoftwareRenderer, TargetPixel,
};
use std::cell::RefCell;

/// As it lies in the window: red in the lowest byte.
#[derive(Clone, Copy)]
#[repr(transparent)]
struct Pixel(u32);

impl TargetPixel for Pixel {
    fn blend(&mut self, c: PremultipliedRgbaColor) {
        // Two of the four channels at a time.
        let keep = 256 - (c.alpha as u32 + (c.alpha >> 7) as u32);
        let (even, odd) = (self.0 & 0x00ff_00ff, (self.0 >> 8) & 0x00ff_00ff);
        let under = ((even * keep) >> 8 & 0x00ff_00ff) | ((odd * keep) & 0xff00_ff00);
        let over = u32::from_le_bytes([c.red, c.green, c.blue, c.alpha]);
        self.0 = under.wrapping_add(over) | 0xff00_0000;
    }
    fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        Pixel(u32::from_le_bytes([r, g, b, 0xff]))
    }
}

#[derive(Default)]
struct Picture {
    pixels: Vec<Pixel>,
    size: (usize, usize),
    /// Android has not shown it yet, so all of it has to go to the window.
    new: bool,
}

pub struct Screen {
    pub renderer: SoftwareRenderer,
    picture: RefCell<Picture>,
}

impl Screen {
    pub fn new() -> Screen {
        Screen {
            renderer: SoftwareRenderer::new_with_repaint_buffer_type(RepaintBufferType::ReusedBuffer),
            picture: RefCell::default(),
        }
    }

    /// Another window: it has nothing of the picture.
    pub fn open(&self) {
        self.picture.borrow_mut().new = true;
    }

    /// Nobody sees it: gives its memory back.
    pub fn close(&self) {
        *self.picture.borrow_mut() = Picture::default();
    }

    pub fn paint(&self, window: &NativeWindow) -> Result<(), PlatformError> {
        let fail = |e: std::io::Error| PlatformError::from(format!("the window took no picture: {e}"));
        let size = (window.width().max(0) as usize, window.height().max(0) as usize);
        if size.0 == 0 || size.1 == 0 {
            return Ok(());
        }
        let mut p = self.picture.borrow_mut();
        let p = &mut *p;
        if p.size != size || p.pixels.is_empty() {
            p.pixels = vec![Pixel(0xff00_0000); size.0 * size.1];
            (p.size, p.new) = (size, true);
        }
        self.renderer.set_repaint_buffer_type(if p.new {
            RepaintBufferType::NewBuffer
        } else {
            RepaintBufferType::ReusedBuffer
        });
        let changed = self.renderer.render(&mut p.pixels, size.0);
        let (at, extent) = (changed.bounding_box_origin(), changed.bounding_box_size());
        if !p.new && (extent.width == 0 || extent.height == 0) {
            return Ok(());
        }
        let mut dirty = Rect {
            left: at.x,
            top: at.y,
            right: at.x + extent.width as i32,
            bottom: at.y + extent.height as i32,
        };
        if p.new {
            window
                .set_buffers_geometry(0, 0, Some(HardwareBufferFormat::R8G8B8A8_UNORM))
                .map_err(fail)?;
            dirty = Rect { left: 0, top: 0, right: size.0 as i32, bottom: size.1 as i32 };
        }
        // Android makes `dirty` larger when its buffer is older than the last picture.
        let mut buffer = window.lock(Some(&mut dirty)).map_err(fail)?;
        let (stride, width, height) = (buffer.stride(), buffer.width(), buffer.height());
        let side = |v: i32, most: usize| (v.max(0) as usize).min(most);
        let (left, right) = (side(dirty.left, width.min(size.0)), side(dirty.right, width.min(size.0)));
        let (top, bottom) = (side(dirty.top, height.min(size.1)), side(dirty.bottom, height.min(size.1)));
        let to = buffer.bits().cast::<Pixel>();
        for y in top..bottom {
            let from = &p.pixels[y * size.0..][left..right.max(left)];
            // The row lies in the locked buffer, which has `stride` pixels to a row.
            unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), to.add(y * stride + left), from.len()) };
        }
        drop(buffer);
        p.new = false;
        Ok(())
    }
}
