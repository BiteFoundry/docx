//! Inline images: decoded once into shared RGBA pixels, then scaled onto the canvas at paint time.

use std::fmt;
use std::sync::Arc;

use bitefoundry_docx::DocEdit;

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

/// Decodes PNG, JPEG, GIF (first frame), BMP or WebP bytes; also returns the file extension of the format found.
pub fn decode(bytes: &[u8]) -> Result<(Arc<DecodedImage>, &'static str), String> {
    let format = image::guess_format(bytes).map_err(|err| err.to_string())?;
    let rgba = image::load_from_memory_with_format(bytes, format)
        .map_err(|err| err.to_string())?
        .into_rgba8();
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
                (MAX_INSERT_EMU, (h * MAX_INSERT_EMU / w).max(1))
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
        let fitted = w.min(text_w.max(1) as u64);
        (fitted as i32, (h * fitted / w).max(1) as i32)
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

/// Draws `image` scaled (nearest neighbour) into `rect` of the `w` x `h` canvas `rgba`,
/// blending transparent pixels over what is already there.
pub fn blit(rgba: &mut [u8], w: i32, h: i32, rect: (i32, i32, i32, i32), image: &DecodedImage) {
    blit_clipped(rgba, w, h, rect, (0, h), image);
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
    let (x, y, rw, rh) = rect;
    if rw <= 0 || rh <= 0 || image.width == 0 || image.height == 0 {
        return;
    }
    for py in y.max(clip.0).max(0)..(y + rh).min(clip.1).min(h) {
        let sy = ((py - y) as u64 * u64::from(image.height) / rh as u64) as usize;
        let src_row = sy * image.width as usize * 4;
        let dst_row = py as usize * w as usize * 4;
        for px in x.max(0)..(x + rw).min(w) {
            let sx = ((px - x) as u64 * u64::from(image.width) / rw as u64) as usize;
            let src = &image.rgba[src_row + sx * 4..src_row + sx * 4 + 4];
            let dst = &mut rgba[dst_row + px as usize * 4..dst_row + px as usize * 4 + 4];
            let a = u32::from(src[3]);
            for ch in 0..3 {
                dst[ch] = ((u32::from(src[ch]) * a + u32::from(dst[ch]) * (255 - a)) / 255) as u8;
            }
        }
    }
}
