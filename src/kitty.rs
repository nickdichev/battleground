//! Kitty graphics: images that programs (terminal-browser, image viewers,
//! plotting tools) place in the terminal. libghostty-vt parses the protocol
//! and stores the images; this turns its placements into gpui images.
//!
//! Each stored image is converted to a BGRA `RenderImage` once per
//! generation (a retransmission bumps the generation). Replaced images go on
//! a stale list so the paint code can free them from gpui's sprite atlas;
//! terminal-browser replaces its frame many times a second.
//! When a terminal is dropped, all its images go on a list the canvas frees
//! at its next render (`drop_orphans`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{Bounds, Pixels, RenderImage, Window, point, px, size};
use libghostty_vt::Terminal;
use libghostty_vt::kitty::graphics::{self, ImageFormat, PlacementIterator};

/// Bytes of images one terminal may hold.
pub const STORAGE_LIMIT: u64 = 128 * 1024 * 1024;

/// Install the PNG decoder. libghostty-vt's system hooks are process-wide and can only
/// be installed before the first terminal exists, so call this before `Terminal::new`.
pub fn install_png_decoder() {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        let _ = libghostty_vt::sys::PNG_DECODER.install(&PngDecoder);
    });
}

/// Turn on Kitty graphics for a terminal (the decoder is installed by `install_png_decoder`).
pub fn enable(term: &mut Terminal<'_>) {
    let _ = term.set_kitty_image_storage_limit(STORAGE_LIMIT);
}

/// PNG images (`f=100`) decoded with the `image` crate into RGBA.
struct PngDecoder;

impl libghostty_vt::sys::DecodePng for PngDecoder {
    fn decode_png<'alloc>(&self, alloc: &'alloc libghostty_vt::alloc::Allocator<'_>, data: &[u8]) -> Option<libghostty_vt::sys::DecodedImage<'alloc>> {
        let img = image::load_from_memory_with_format(data, image::ImageFormat::Png).ok()?.into_rgba8();
        let (width, height) = img.dimensions();
        let raw = img.into_raw();
        let mut bytes = libghostty_vt::alloc::Bytes::new_zeroed_in(alloc, raw.len()).ok()?;
        bytes.copy_from_slice(&raw);
        Some(libghostty_vt::sys::DecodedImage { width, height, data: bytes })
    }
}

/// One image placement to draw, in terminal coordinates.
#[derive(Clone)]
pub struct Placed {
    pub image: Arc<RenderImage>,
    /// Viewport cell of the top-left corner (row may be negative when scrolled).
    pub col: i32,
    pub row: i32,
    /// Pixel offset inside that cell, and the drawn size, in terminal pixels.
    pub offset: (u32, u32),
    pub pixels: (u32, u32),
    /// Below the text (z < 0) or above it.
    pub below_text: bool,
}

#[derive(Default)]
pub struct Cache {
    /// (image id, source rect) → (generation, converted image).
    images: HashMap<(u32, [u32; 4]), (u64, Arc<RenderImage>)>,
    /// Images no longer shown, to drop from the sprite atlas at the next paint.
    pub stale: Rc<RefCell<Vec<Arc<RenderImage>>>>,
}

impl Cache {
    /// The visible placements, converting any image that changed.
    pub fn placements(&mut self, term: &Terminal<'_>) -> Vec<Placed> {
        let Ok(storage) = term.kitty_graphics() else { return Vec::new() };
        let Ok(mut it) = PlacementIterator::new() else { return Vec::new() };
        let Ok(mut iter) = it.update(&storage) else { return Vec::new() };
        let mut out = Vec::new();
        let mut seen = Vec::new();
        let debug = std::env::var_os("BG_KITTY_DEBUG").is_some();
        while let Some(p) = iter.next() {
            if p.is_virtual().unwrap_or(true) {
                continue;
            }
            let Ok(id) = p.image_id() else { continue };
            let Some(image) = storage.image(id) else { continue };
            let Ok(info) = p.render_info(&image, term) else { continue };
            let Some(viewport) = info.viewport else { continue };
            let rect = [info.source_rect.x, info.source_rect.y, info.source_rect.width, info.source_rect.height];
            let key = (id, rect);
            seen.push(key);
            let generation = image.generation().unwrap_or(0);
            let render = match self.images.get(&key) {
                Some((g, r)) if *g == generation => r.clone(),
                _ => {
                    let Some(r) = convert(&image, rect) else { continue };
                    if let Some((_, old)) = self.images.insert(key, (generation, r.clone())) {
                        self.stale.borrow_mut().push(old);
                    }
                    r
                }
            };
            out.push(Placed {
                image: render,
                col: viewport.col,
                row: viewport.row,
                offset: (p.x_offset().unwrap_or(0), p.y_offset().unwrap_or(0)),
                pixels: (info.pixel_size.width, info.pixel_size.height),
                below_text: p.z().unwrap_or(0) < 0,
            });
        }
        if debug {
            eprintln!("kitty: {} placements, limit {:?}", out.len(), term.kitty_image_storage_limit());
        }
        // Forget images that are no longer placed.
        let gone: Vec<_> = self.images.keys().filter(|k| !seen.contains(k)).copied().collect();
        for k in gone {
            if let Some((_, old)) = self.images.remove(&k) {
                self.stale.borrow_mut().push(old);
            }
        }
        out
    }
}

/// Stored image → BGRA frame, cropped to the placement's source rectangle.
fn convert(image: &graphics::Image<'_>, [sx, sy, sw, sh]: [u32; 4]) -> Option<Arc<RenderImage>> {
    let (w, h) = (image.width().ok()?, image.height().ok()?);
    let data = image.data().ok()??;
    let bpp = match image.format().ok()? {
        ImageFormat::Rgba => 4,
        ImageFormat::Rgb => 3,
        ImageFormat::GrayAlpha => 2,
        ImageFormat::Gray => 1,
        // Stored PNGs are decoded on load; anything else we can't draw.
        _ => return None,
    };
    if sw == 0 || sh == 0 || sx + sw > w || sy + sh > h || data.len() < (w * h) as usize * bpp {
        return None;
    }
    let mut bgra = Vec::with_capacity((sw * sh * 4) as usize);
    for y in sy..sy + sh {
        let row = &data[((y * w + sx) as usize * bpp)..((y * w + sx + sw) as usize * bpp)];
        for px in row.chunks_exact(bpp) {
            let (r, g, b, a) = match bpp {
                4 => (px[0], px[1], px[2], px[3]),
                3 => (px[0], px[1], px[2], 255),
                2 => (px[0], px[0], px[0], px[1]),
                _ => (px[0], px[0], px[0], 255),
            };
            bgra.extend_from_slice(&[b, g, r, a]);
        }
    }
    let buf = image::RgbaImage::from_raw(sw, sh, bgra)?;
    Some(Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(buf)])))
}

/// Draw placements. `origin` is the grid's top-left on screen; `scale` maps
/// terminal pixels to screen pixels on each axis (cell size on screen ÷ cell
/// size the program was told).
pub fn paint(placed: &[Placed], below_text: bool, origin: gpui::Point<Pixels>, scale: (f32, f32), cell: (f32, f32), window: &mut Window) {
    for p in placed.iter().filter(|p| p.below_text == below_text) {
        let at = origin + point(px((p.col as f32 * cell.0 + p.offset.0 as f32) * scale.0), px((p.row as f32 * cell.1 + p.offset.1 as f32) * scale.1));
        let bounds = Bounds::new(at, size(px(p.pixels.0 as f32 * scale.0), px(p.pixels.1 as f32 * scale.1)));
        let _ = window.paint_image(bounds, bounds, Default::default(), p.image.clone(), 0, false);
    }
}

/// Free replaced images from the sprite atlas.
pub fn drop_stale(stale: &RefCell<Vec<Arc<RenderImage>>>, window: &mut Window) {
    for img in stale.borrow_mut().drain(..) {
        let _ = window.drop_image(img);
    }
}

thread_local! {
    /// Images of terminals that are gone, to free from the sprite atlas at
    /// the next render (`drop_orphans`). Per thread, and caches live on the
    /// main thread only, so this is the main thread's list.
    static ORPHANS: RefCell<Vec<Arc<RenderImage>>> = const { RefCell::new(Vec::new()) };
}

/// A terminal session is dropped (its node removed, or replaced when it
/// attaches again): its images are still in gpui's sprite atlas, which only
/// frees an image it is told to. There is no window here, so they wait on
/// `ORPHANS` for the next render.
impl Drop for Cache {
    fn drop(&mut self) {
        let mut gone: Vec<_> = self.images.drain().map(|(_, (_, img))| img).collect();
        // Shared with the last frame; a frame being painted holds it only
        // for the moment `drop_stale` runs, never while a node is removed.
        if let Ok(mut stale) = self.stale.try_borrow_mut() {
            gone.append(&mut stale);
        }
        let _ = ORPHANS.try_with(|o| o.borrow_mut().append(&mut gone));
    }
}

/// The images of dropped terminals, taken off the list.
pub(crate) fn take_orphans() -> Vec<Arc<RenderImage>> {
    ORPHANS.try_with(|o| std::mem::take(&mut *o.borrow_mut())).unwrap_or_default()
}

/// Free the images of dropped terminals from the sprite atlas. Called once
/// per render of the canvas.
pub fn drop_orphans(window: &mut Window) {
    for img in take_orphans() {
        let _ = window.drop_image(img);
    }
}

#[cfg(test)]
mod tests {
    use libghostty_vt::Terminal;

    use super::*;

    fn placements_after(bytes: &[u8], cols: u16, rows: u16) -> (Vec<Placed>, Cache) {
        install_png_decoder();
        let mut term = Terminal::new(cols, rows).unwrap();
        term.set_scrollback_max_lines(0).unwrap();
        let cell: (u32, u32) = std::env::var("BG_KITTY_CELL")
            .ok()
            .and_then(|g| {
                let (w, h) = g.split_once('x')?;
                Some((w.parse().ok()?, h.parse().ok()?))
            })
            .unwrap_or((8, 16));
        term.resize(cols, rows, cell.0, cell.1).unwrap();
        enable(&mut term);
        term.vt_write(bytes);
        let mut cache = Cache::default();
        (cache.placements(&term), cache)
    }

    #[test]
    fn rgba_placement_becomes_a_bgra_image() {
        // A 2x1 RGBA image (red, green) at row 1, col 2.
        let pixels = [255u8, 0, 0, 255, 0, 255, 0, 255];
        let b64 = base64(&pixels);
        let seq = format!("\x1b[2;3H\x1b_Ga=T,f=32,s=2,v=1,i=7,q=2;{b64}\x1b\\");
        let (placed, _) = placements_after(seq.as_bytes(), 20, 5);
        assert_eq!(placed.len(), 1);
        let p = &placed[0];
        assert_eq!((p.col, p.row, p.pixels), (2, 1, (2, 1)));
        assert_eq!(p.image.as_bytes(0).unwrap(), &[0, 0, 255, 255, 0, 255, 0, 255]);
    }

    /// Finding 3 of the 2026-12-31 scan: a dropped terminal left its images
    /// in gpui's sprite atlas. Dropping the cache hands every image it
    /// holds (shown and stale) to the next render. The render's
    /// `window.drop_image` itself needs a window and is not tested here.
    #[test]
    fn a_dropped_cache_hands_its_images_to_the_next_render() {
        let b64 = base64(&[255u8, 0, 0, 255, 0, 255, 0, 255]);
        let seq = format!("\x1b_Ga=T,f=32,s=2,v=1,i=7,q=2;{b64}\x1b\\");
        let (placed, cache) = placements_after(seq.as_bytes(), 20, 5);
        assert_eq!(placed.len(), 1);
        let replaced = Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(image::RgbaImage::new(1, 1))]));
        cache.stale.borrow_mut().push(replaced.clone());
        let _ = take_orphans();
        drop(cache);
        let orphans = take_orphans();
        assert_eq!(orphans.len(), 2);
        assert!(orphans.iter().any(|o| Arc::ptr_eq(o, &placed[0].image)));
        assert!(orphans.iter().any(|o| Arc::ptr_eq(o, &replaced)));
        assert!(take_orphans().is_empty(), "taken once");
    }

    /// BG_KITTY_REPLAY=path/to/session-N.raw: feed a recording through and print what's placed.
    #[test]
    #[ignore = "needs a recording; run by hand"]
    fn replay_recording() {
        let path = std::env::var("BG_KITTY_REPLAY").expect("set BG_KITTY_REPLAY");
        let bytes = std::fs::read(path).unwrap();
        let (cols, rows) = std::env::var("BG_KITTY_GRID")
            .ok()
            .and_then(|g| {
                let (c, r) = g.split_once('x')?;
                Some((c.parse().ok()?, r.parse().ok()?))
            })
            .unwrap_or((100, 30));
        let (placed, cache) = placements_after(&bytes, cols, rows);
        for p in &placed {
            let s = p.image.size(0);
            println!("placed at col {} row {}: {}x{} px, image {}x{}", p.col, p.row, p.pixels.0, p.pixels.1, s.width.0, s.height.0);
        }
        println!("{} cached, {} stale", cache.images.len(), cache.stale.borrow().len());
        if let (Ok(out), Some(p)) = (std::env::var("BG_KITTY_PNG"), placed.first()) {
            let s = p.image.size(0);
            let mut rgba = p.image.as_bytes(0).unwrap().to_vec();
            for px in rgba.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
            image::RgbaImage::from_raw(s.width.0 as u32, s.height.0 as u32, rgba).unwrap().save(out).unwrap();
        }
        assert!(!placed.is_empty());
    }

    fn base64(data: &[u8]) -> String {
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for c in data.chunks(3) {
            let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
            for k in 0..4 {
                if k <= c.len() {
                    out.push(T[(n >> (18 - 6 * k) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }
}
