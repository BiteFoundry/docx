//! Inline images: decoded once into shared RGBA pixels, then scaled onto the canvas at paint time.

use std::fmt;
use std::io::Cursor;
use std::sync::Arc;

use bitefoundry_docx::DocEdit;
use image::error::{LimitError, LimitErrorKind};
use image::{ImageDecoder, ImageError, ImageReader, ImageResult, Limits};

use super::layout::BlockId;

/// English Metric Units per CSS pixel at 96 dpi.
pub const EMU_PER_PX: u64 = 9525;
/// Width a newly inserted image is scaled down to: 600 px, the engine's own natural-size limit.
const MAX_INSERT_EMU: u64 = 5_715_000;
/// Vertical gap above each image inside its paragraph, in pixels.
pub const IMAGE_GAP: i32 = 6;

/// Decoded pixels of one image, shared by reference between the canvas and the undo history.
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

const MAX_IMAGE_DIM: u32 = 8192;
const MAX_IMAGE_PIXELS: u64 = 16_777_216;
const MAX_DECODE_ALLOC: u64 = 64 * 1024 * 1024;

fn reader(bytes: &[u8]) -> ImageResult<ImageReader<Cursor<&[u8]>>> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIM);
    limits.max_image_height = Some(MAX_IMAGE_DIM);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    reader.limits(limits);
    Ok(reader)
}

pub(crate) fn validate_dimensions(w: u32, h: u32) -> ImageResult<()> {
    if !(1..=MAX_IMAGE_DIM).contains(&w)
        || !(1..=MAX_IMAGE_DIM).contains(&h)
        || u64::from(w) * u64::from(h) > MAX_IMAGE_PIXELS
    {
        return Err(ImageError::Limits(LimitError::from_kind(
            LimitErrorKind::DimensionError,
        )));
    }
    Ok(())
}

pub(crate) fn validate_image_header(bytes: &[u8]) -> ImageResult<(u32, u32)> {
    let decoder = reader(bytes)?.into_decoder()?;
    let (w, h) = decoder.dimensions();
    validate_dimensions(w, h)?;
    // 16-bit samples can exceed the decoder budget even when the final RGBA8 fits.
    if decoder.total_bytes() > MAX_DECODE_ALLOC {
        return Err(ImageError::Limits(LimitError::from_kind(
            LimitErrorKind::InsufficientMemory,
        )));
    }
    Ok((w, h))
}

pub(crate) fn decode_validated(bytes: &[u8]) -> ImageResult<image::RgbaImage> {
    Ok(reader(bytes)?.decode()?.into_rgba8())
}

/// Decodes PNG, JPEG, GIF (first frame), BMP or WebP bytes; also returns the file extension of the format found.
pub fn decode(bytes: &[u8]) -> Result<(Arc<DecodedImage>, &'static str), String> {
    validate_image_header(bytes).map_err(|err| err.to_string())?;
    let format = image::guess_format(bytes).map_err(|err| err.to_string())?;
    let rgba = decode_validated(bytes).map_err(|err| err.to_string())?;
    let decoded = DecodedImage {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    };
    Ok((Arc::new(decoded), format.extensions_str()[0]))
}

/// One inline image of a paragraph.
#[derive(Clone)]
pub struct ImageItem {
    pub id: BlockId,
    /// 0-based `<w:drawing>` occurrence in its paragraph as last loaded.
    pub drawing_index: usize,
    pub name: Option<String>,
    pub width_emu: u64,
    pub height_emu: u64,
    /// File bytes and their extension; `None` when the document has no such part.
    pub source: Option<(Arc<Vec<u8>>, String)>,
    /// `None` when the bytes are missing or not a supported image: a labelled box is drawn.
    pub pixels: Option<Arc<DecodedImage>>,
    /// `(x, y, w, h)` inside the paragraph, set by layout.
    pub rect: (i32, i32, i32, i32),
}

impl PartialEq for ImageItem {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.width_emu == other.width_emu
            && self.height_emu == other.height_emu
    }
}

impl Eq for ImageItem {}

impl fmt::Debug for ImageItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ImageItem({:?}, {:?})", self.id, self.name)
    }
}

/// The media part of an image, read and decoded once and shared by every place it is shown.
pub struct CachedImagePayload {
    pub source: Arc<Vec<u8>>,
    pub extension: String,
    /// `None` when the bytes are not a supported image.
    pub pixels: Option<Arc<DecodedImage>>,
}

impl CachedImagePayload {
    /// The media part `part_path` holding `bytes`.
    pub fn new(part_path: &str, bytes: Vec<u8>) -> Self {
        let extension = part_path.rsplit_once('.');
        Self {
            extension: extension.map_or_else(String::new, |(_, ext)| ext.to_ascii_lowercase()),
            pixels: decode(&bytes).ok().map(|d| d.0),
            source: Arc::new(bytes),
        }
    }
}

impl ImageItem {
    /// One place an image of the document is shown, with its own size there; `payload` is its
    /// media part when it could be read.
    pub fn from_cached_payload(
        id: BlockId,
        drawing_index: usize,
        name: Option<String>,
        size_emu: (u64, u64),
        payload: Option<&CachedImagePayload>,
    ) -> Self {
        Self {
            id,
            drawing_index,
            name,
            width_emu: size_emu.0,
            height_emu: size_emu.1,
            source: payload.map(|p| (p.source.clone(), p.extension.clone())),
            pixels: payload.and_then(|p| p.pixels.clone()),
            rect: (0, 0, 0, 0),
        }
    }

    /// An image the document already contains; `bytes` is its media part when it could be read.
    pub fn from_part(
        id: BlockId,
        drawing_index: usize,
        name: Option<String>,
        size_emu: (u64, u64),
        part_path: Option<&str>,
        bytes: Option<Vec<u8>>,
    ) -> Self {
        let extension = part_path
            .and_then(|path| path.rsplit_once('.'))
            .map_or_else(String::new, |(_, ext)| ext.to_ascii_lowercase());
        let pixels = bytes
            .as_deref()
            .and_then(|bytes| decode(bytes).ok())
            .map(|d| d.0);
        Self {
            id,
            drawing_index,
            name,
            width_emu: size_emu.0,
            height_emu: size_emu.1,
            source: bytes.map(|bytes| (Arc::new(bytes), extension)),
            pixels,
            rect: (0, 0, 0, 0),
        }
    }

    /// A new image from file bytes. Without `size_emu` it gets its natural size at 96 dpi,
    /// scaled down to 600 px wide.
    pub fn from_bytes(
        id: BlockId,
        bytes: Vec<u8>,
        name: Option<String>,
        size_emu: Option<(u64, u64)>,
    ) -> Result<Self, String> {
        let (pixels, extension) = decode(&bytes)?;
        let (width_emu, height_emu) = size_emu.unwrap_or_else(|| {
            let w = u64::from(pixels.width) * EMU_PER_PX;
            let h = u64::from(pixels.height) * EMU_PER_PX;
            if w > MAX_INSERT_EMU {
                (
                    MAX_INSERT_EMU,
                    (u128::from(h) * u128::from(MAX_INSERT_EMU) / u128::from(w)).max(1) as u64,
                )
            } else {
                (w, h)
            }
        });
        Ok(Self {
            id,
            drawing_index: 0,
            name,
            width_emu,
            height_emu,
            source: Some((Arc::new(bytes), extension.to_string())),
            pixels: Some(pixels),
            rect: (0, 0, 0, 0),
        })
    }

    /// Size on the canvas in pixels: the document size, fitted to the text width `text_w`.
    pub fn size_px(&self, text_w: i32) -> (i32, i32) {
        let (w, h) = match &self.pixels {
            _ if self.width_emu > 0 && self.height_emu > 0 => (
                (self.width_emu / EMU_PER_PX).max(1),
                (self.height_emu / EMU_PER_PX).max(1),
            ),
            Some(pixels) => (u64::from(pixels.width), u64::from(pixels.height)),
            None => (160, 48),
        };
        const MAX_DISPLAY: u128 = 16_384;
        let (w, h) = (u128::from(w.max(1)), u128::from(h.max(1)));
        let fitted = w.min(text_w.max(1) as u128).min(MAX_DISPLAY);
        let height = h * fitted / w;
        if height > MAX_DISPLAY {
            ((w * MAX_DISPLAY / h).max(1) as i32, MAX_DISPLAY as i32)
        } else {
            (fitted as i32, height.max(1) as i32)
        }
    }

    /// Text of the box drawn when the image cannot be shown.
    pub fn label(&self) -> String {
        format!("[Image: {}]", self.name.as_deref().unwrap_or("?"))
    }

    /// The edit that adds this image as its own paragraph after `after_path`.
    pub fn insert_edit(&self, after_path: Option<String>) -> Option<DocEdit> {
        let (bytes, extension) = self.source.as_ref()?;
        Some(DocEdit::InsertImage {
            after_path,
            image_bytes: bytes.to_vec(),
            extension: extension.clone(),
            width_emu: (self.width_emu > 0).then_some(self.width_emu),
            height_emu: (self.height_emu > 0).then_some(self.height_emu),
            alt_name: self.name.clone(),
        })
    }
}

/// Draws `image` scaled into `rect` of the `w` x `h` canvas `rgba`,
/// blending transparent pixels over what is already there.
pub fn blit(rgba: &mut [u8], w: i32, h: i32, rect: (i32, i32, i32, i32), image: &DecodedImage) {
    blit_rect(rgba, (w, h), rect, (0, 0, w, h), image);
}

/// As [`blit`], painting only the canvas rows `clip.0..clip.1`: the picture is cropped there,
/// not scaled to what is left of `rect`.
pub fn blit_clipped(
    rgba: &mut [u8],
    w: i32,
    h: i32,
    rect: (i32, i32, i32, i32),
    clip: (i32, i32),
    image: &DecodedImage,
) {
    let top = clip.0.max(0);
    blit_rect(rgba, (w, h), rect, (0, top, w, clip.1.max(0) - top), image);
}

/// Source pixel overlaps in units of 1/(2 * dst) pixels, normalized at compositing.
fn axis_weights(offset: i32, src: u32, dst: i32) -> impl Iterator<Item = (usize, f64)> + Clone {
    let (src, dst) = (u64::from(src), dst as u64);
    let step = 2 * dst;
    let start = if src >= dst {
        2 * offset as u64 * src
    } else {
        // A one-pixel box around the projected center gives linear interpolation.
        ((2 * offset as u64 + 1) * src)
            .saturating_sub(dst)
            .min((src - 1) * step)
    };
    let end = start + 2 * src.max(dst);
    (start / step..end.div_ceil(step)).map(move |i| {
        let overlap = end.min((i + 1) * step) - start.max(i * step);
        (i as usize, overlap as f64)
    })
}

/// Both rectangles are (left, top, width, height). Only the full destination sets the sample phase.
pub(crate) fn blit_rect(
    rgba: &mut [u8],
    size: (i32, i32),
    dest_px: (i32, i32, i32, i32),
    clip_px: (i32, i32, i32, i32),
    image: &DecodedImage,
) {
    let (left, top, dw, dh) = dest_px;
    let (cx, cy, cw, ch) = clip_px;
    let x0 = left.max(cx).max(0);
    let y0 = top.max(cy).max(0);
    let x1 = left
        .saturating_add(dw)
        .min(cx.saturating_add(cw))
        .min(size.0);
    let y1 = top
        .saturating_add(dh)
        .min(cy.saturating_add(ch))
        .min(size.1);
    if x0 >= x1 || y0 >= y1 || image.width == 0 || image.height == 0 {
        return;
    }
    for y in y0..y1 {
        let rows = axis_weights(y - top, image.height, dh);
        for x in x0..x1 {
            let cols = axis_weights(x - left, image.width, dw);
            let mut rgb = [0.0; 3];
            let mut alpha = 0.0;
            let mut total = 0.0;
            for (sy, wy) in rows.clone() {
                for (sx, wx) in cols.clone() {
                    let pos = (sy * image.width as usize + sx) * 4;
                    let src = &image.rgba[pos..pos + 4];
                    let weight = wx * wy;
                    let a = weight * f64::from(src[3]);
                    total += weight * 255.0;
                    alpha += a;
                    for ch in 0..3 {
                        rgb[ch] += a * f64::from(src[ch]);
                    }
                }
            }
            let pos = (y as usize * size.0 as usize + x as usize) * 4;
            let dst = &mut rgba[pos..pos + 4];
            for ch in 0..3 {
                dst[ch] = ((rgb[ch] + f64::from(dst[ch]) * (total - alpha)) / total).round() as u8;
            }
            dst[3] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_keeps_source_phase() {
        let black = [0, 0, 0, 255];
        let white = [255; 4];
        let checker = DecodedImage {
            width: 2,
            height: 2,
            rgba: [black, white, white, black].concat(),
        };
        let mut pixels = [0; 16];
        blit(&mut pixels, 2, 2, (0, 0, 2, 2), &checker);
        assert_eq!(pixels.as_slice(), checker.rgba);
        blit(&mut pixels, 4, 1, (0, 0, 4, 4), &checker);
        assert_eq!(
            pixels[..],
            [black, [64, 64, 64, 255], [191, 191, 191, 255], white].concat()
        );
        blit(&mut pixels, 1, 1, (0, 0, 1, 1), &checker);
        assert_eq!(pixels[..4], [128, 128, 128, 255]);

        // A fractional box takes two thirds of the edge pixel and one third of the center.
        let stripe = DecodedImage {
            width: 3,
            height: 1,
            rgba: [black, white, black].concat(),
        };
        blit(&mut pixels, 2, 1, (0, 0, 2, 1), &stripe);
        assert_eq!(pixels[..8], [85, 85, 85, 255].repeat(2));

        let edge = DecodedImage {
            width: 2,
            height: 1,
            rgba: [black, [255, 0, 0, 0]].concat(),
        };
        let mut blue = [0, 0, 255, 255].repeat(4);
        blit(&mut blue, 4, 1, (0, 0, 4, 1), &edge);
        assert_eq!(blue[4..12], [0, 0, 64, 255, 0, 0, 191, 255]);

        let mut full = [0; 7 * 5 * 4];
        blit(&mut full, 7, 5, (0, 0, 7, 5), &checker);
        let mut clipped = [0; 6 * 4 * 4];
        blit_rect(&mut clipped, (6, 4), (-1, -1, 7, 5), (1, 1, 4, 2), &checker);
        let mut expected = [0; 6 * 4 * 4];
        for y in 1..3 {
            let dst = (y * 6 + 1) * 4;
            let src = ((y + 1) * 7 + 2) * 4;
            expected[dst..dst + 16].copy_from_slice(&full[src..src + 16]);
        }
        assert_eq!(clipped, expected);
    }

    #[test]
    fn page_break_inside_interpolated_rows_matches_continuous_image() {
        let red = [255, 0, 0, 255];
        let blue = [0, 0, 255, 255];
        let image = DecodedImage {
            width: 1,
            height: 4,
            rgba: [red, red, blue, blue].concat(),
        };
        let mut full = [0; 1600 * 4];
        blit(&mut full, 1, 1600, (0, 0, 1, 1600), &image);
        assert_eq!(full[799 * 4..801 * 4], [128, 0, 127, 255, 127, 0, 128, 255]);

        for (start, height) in [(0, 931), (931, 669)] {
            let mut page = [0; 940 * 4];
            let rect = (0, 4 - start, 1, 1600);
            blit_clipped(&mut page, 1, 940, rect, (4, 4 + height), &image);
            let offset = start as usize * 4;
            let len = height as usize * 4;
            assert_eq!(page[..16], [0; 16]);
            assert_eq!(page[16..16 + len], full[offset..offset + len]);
            assert_eq!(page[16 + len..20 + len], [0; 4]);
        }
    }
}
