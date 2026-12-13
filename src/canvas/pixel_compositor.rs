//! Five independent cell-aligned images. Paint base surfaces, rebuild overlays
//! back to front, emit images, then let the cell renderer paint heavy dialogs.
use super::{
    chrome_contract::CanvasLayoutRects,
    outside_popup,
    pixel_ui::{PixelSurface, Rgba},
    KITTY_OVERLAY_ID_BASE,
};
use anyhow::Result;
use bitefoundry_media::{
    compute_dirty_sixel_strip, compute_sixel_safe_pixel_height,
    delete_kitty_image_with_passthrough as delete, emit_sixel_strip_with_passthrough,
    encode_iterm2_rgba, encode_kitty_band_rgba, write_tmux_passthrough, CanvasBandGeom,
    PixelLayerTracker, TerminalImageProtocol as Protocol, KITTY_BAND_ID_BASE, KITTY_BAND_ROWS,
};
use ratatui::layout::Rect;
use std::io::Write;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegionId {
    Top,
    Left,
    Ruler,
    Doc,
    Status,
}

impl RegionId {
    pub const ALL: [Self; 5] = [Self::Top, Self::Left, Self::Ruler, Self::Doc, Self::Status];
    pub fn kitty_base(self) -> u32 {
        match self {
            Self::Doc => KITTY_BAND_ID_BASE,
            Self::Top => 15000,
            Self::Left => 15200,
            Self::Ruler => 15400,
            Self::Status => 15600,
        }
    }
    fn band(self, n: u16) -> u32 {
        let id = self.kitty_base() + u32::from(n);
        // Continue past the reserved ranges without limiting terminal height.
        if (self == Self::Doc && id >= KITTY_OVERLAY_ID_BASE) || (self != Self::Doc && n >= 200) {
            15800 + 6 * u32::from(n) + self as u32
        } else {
            id
        }
    }
}

fn piece_id(n: u32) -> u32 {
    if n < 700 {
        KITTY_OVERLAY_ID_BASE + n
    } else {
        15800 + 6 * n + 5
    }
}

type CellSize = (u16, u16);

#[derive(Default)]
pub struct PixelRegion {
    pub rect: Rect,
    pub cell: CellSize,
    pub background: Rgba,
    pub base_rgba: Vec<u8>,
    present_rgba: Vec<u8>,
    prev_rgba: Vec<u8>,
    previous: (Rect, CellSize),
    bands: u16,
}

fn dimensions(r: Rect, (cw, ch): CellSize) -> (u32, u32) {
    (
        u32::from(r.width) * u32::from(cw),
        u32::from(r.height) * u32::from(ch),
    )
}

const MAX_SURFACE_RGBA_BYTES: usize = 128 * 1024 * 1024;

fn surface_bytes((w, h): (u32, u32)) -> Option<usize> {
    (w as usize)
        .checked_mul(h as usize)?
        .checked_mul(4)
        .filter(|n| *n <= MAX_SURFACE_RGBA_BYTES)
}

impl PixelRegion {
    pub fn resize(&mut self, rect: Rect, cell: CellSize, background: Rgba) {
        let (w, h) = dimensions(rect, cell);
        self.present_rgba.clear();
        let Some(bytes) = surface_bytes((w, h)) else {
            self.rect = Rect::ZERO;
            self.base_rgba.clear();
            return;
        };
        if (w, h) != dimensions(self.rect, self.cell) || background != self.background {
            self.base_rgba.resize(bytes, 0);
            if !rect.is_empty() {
                PixelSurface::new(&mut self.base_rgba, w, h).clear(background);
            }
        }
        self.background = background;
        self.rect = rect;
        self.cell = cell;
    }
    pub fn surface(&mut self) -> PixelSurface<'_> {
        let (w, h) = dimensions(self.rect, self.cell);
        self.present_rgba.clear();
        PixelSurface::new(&mut self.base_rgba, w, h)
    }
    /// Keep hairlines and thumbs above this exclusive lower edge.
    pub fn safe_height(&self, protocol: Protocol) -> u32 {
        if protocol == Protocol::Sixel {
            compute_sixel_safe_pixel_height(self.rect.height, self.cell.1)
        } else {
            dimensions(self.rect, self.cell).1
        }
    }
    pub fn present_rgba(&self) -> &[u8] {
        if self.present_rgba.is_empty() {
            &self.base_rgba
        } else {
            &self.present_rgba
        }
    }
    /// Start a region-local overlay without a second, card-sized temporary.
    pub(super) fn overlay_rgba(&mut self) -> &mut [u8] {
        if self.present_rgba.is_empty() {
            self.present_rgba.clone_from(&self.base_rgba);
        }
        &mut self.present_rgba
    }
    pub fn placed_bands(&self) -> u16 {
        self.bands
    }

    fn emit_normal(
        &mut self,
        out: &mut impl Write,
        protocol: Protocol,
        id: RegionId,
        tracker: &mut PixelLayerTracker,
        passthrough: bool,
    ) -> Result<()> {
        let r = self.rect;
        let rgba = if self.present_rgba.is_empty() {
            &self.base_rgba
        } else {
            &self.present_rgba
        };
        if protocol == Protocol::Sixel {
            return sixel(
                out,
                r,
                self.cell,
                self.background,
                rgba,
                &mut self.prev_rgba,
                passthrough,
            );
        }
        if *rgba == self.prev_rgba {
            return Ok(());
        }
        if protocol == Protocol::Kitty {
            let row_bytes = rgba.len() / usize::from(r.height);
            for row in (0..r.height).step_by(KITTY_BAND_ROWS.into()) {
                let n = row / KITTY_BAND_ROWS;
                let band = Rect::new(
                    r.x,
                    r.y + row,
                    r.width,
                    (r.height - row).min(KITTY_BAND_ROWS),
                );
                let range =
                    usize::from(row) * row_bytes..usize::from(row + band.height) * row_bytes;
                if self.prev_rgba.get(range.clone()) != Some(&rgba[range.clone()]) {
                    image(
                        out,
                        band,
                        self.cell,
                        &rgba[range],
                        Some(id.band(n)),
                        tracker,
                        passthrough,
                    )?;
                    self.bands = self.bands.max(n + 1);
                }
            }
        } else {
            image(out, r, self.cell, rgba, None, tracker, passthrough)?;
        }
        self.prev_rgba.clone_from(rgba);
        Ok(())
    }
}

#[derive(Default)]
pub struct PixelCompositor {
    regions: [PixelRegion; 5],
    cuts: Vec<Rect>,
    pieces: u32,
    protocol: Option<Protocol>,
    pub(super) tmux_passthrough: bool,
}

impl PixelCompositor {
    pub fn set_tmux_passthrough(&mut self, enabled: bool) {
        self.tmux_passthrough = enabled;
    }

    pub fn delete_all_kitty(&mut self, out: &mut impl Write) -> std::io::Result<()> {
        for id in RegionId::ALL {
            let r = &mut self.regions[id as usize];
            for n in 0..r.bands {
                delete(out, id.band(n), self.tmux_passthrough)?;
            }
            r.bands = 0;
            r.prev_rgba.clear();
        }
        for n in 0..self.pieces {
            delete(out, piece_id(n), self.tmux_passthrough)?;
        }
        self.pieces = 0;
        Ok(())
    }

    pub fn region(&self, id: RegionId) -> &PixelRegion {
        &self.regions[id as usize]
    }
    pub fn region_mut(&mut self, id: RegionId) -> &mut PixelRegion {
        &mut self.regions[id as usize]
    }
    pub fn piece_count(&self) -> u32 {
        self.pieces
    }

    pub fn layout(
        &mut self,
        l: &CanvasLayoutRects,
        cell: CellSize,
        p: &super::pixel_ui::StudioPalette,
    ) -> bool {
        use RegionId::*;
        let top = Rect::new(0, 0, l.tab_bar.width, l.tab_bar.height + l.ribbon.height);
        let left = Rect::new(0, l.rail.y, l.doc.x, l.rail.height);
        for (id, r, bg) in [
            (
                Top,
                top,
                if l.ribbon.is_empty() {
                    p.chrome_bg
                } else {
                    p.chrome_bar
                },
            ),
            (Left, left, p.chrome_rail),
            (Ruler, l.ruler, p.ruler_bg),
            (Doc, l.doc, p.desk_bg),
            (Status, l.status, p.chrome_bg),
        ] {
            let region = self.region_mut(id);
            region.resize(r, cell, bg);
            if region.rect != r {
                return false;
            }
        }
        true
    }

    pub fn reset_overlays(&mut self) {
        for region in &mut self.regions {
            region.present_rgba.clear();
        }
    }

    /// Draw once in card-local coordinates, seeded with the opaque pixels beneath it.
    /// Include shadow padding in the cell bounds. Only intersected regions need a copy.
    pub fn composite_overlay(&mut self, area: Rect, draw: impl FnOnce(PixelSurface<'_>)) {
        let Some(first) = self.regions.iter().find(|r| r.rect.intersects(area)) else {
            return;
        };
        if area.is_empty() {
            return;
        }
        let (w, h) = dimensions(area, first.cell);
        let Some(bytes) = surface_bytes((w, h)) else {
            return;
        };
        let mut card = vec![0; bytes];
        for region in &mut self.regions {
            let clip = region.rect.intersection(area);
            if clip.is_empty() {
                continue;
            }
            let rect = region.rect;
            let cell = region.cell;
            copy_rows(region.overlay_rgba(), rect, &mut card, area, clip, cell);
        }
        draw(PixelSurface::new(&mut card, w, h));
        for region in &mut self.regions {
            let clip = region.rect.intersection(area);
            if !clip.is_empty() {
                copy_rows(
                    &card,
                    area,
                    &mut region.present_rgba,
                    region.rect,
                    clip,
                    region.cell,
                );
            }
        }
    }

    /// Clear obsolete placements before writing any new image. A moved cut
    /// invalidates both sides, even when the underlying pixels are identical.
    pub fn emit(
        &mut self,
        out: &mut impl Write,
        protocol: Protocol,
        tracker: &mut PixelLayerTracker,
        cuts: &[Rect],
    ) -> Result<()> {
        let passthrough = self.tmux_passthrough;
        let switched = self.protocol != Some(protocol);
        let changed = |r: &PixelRegion| switched || r.previous != (r.rect, r.cell);
        let recut = cuts != self.cuts || self.regions.iter().any(changed);
        if recut {
            for n in 0..self.pieces {
                delete(out, piece_id(n), passthrough)?;
            }
            self.pieces = 0;
        }
        for id in RegionId::ALL {
            let r = &mut self.regions[id as usize];
            let (old, _) = r.previous;
            if changed(r)
                || recut
                    && (cuts.iter().any(|c| r.rect.intersects(*c))
                        || self.cuts.iter().any(|c| old.intersects(*c)))
            {
                for n in 0..r.bands {
                    delete(out, id.band(n), passthrough)?;
                }
                r.bands = 0;
                if self.protocol.is_some_and(|p| p != Protocol::Kitty) {
                    for row in old.rows() {
                        write!(out, "\x1b[{};{}H\x1b[{}X", row.y + 1, row.x + 1, row.width)?;
                    }
                }
                r.prev_rgba.clear();
            }
        }
        let mut next = 0;
        for id in RegionId::ALL {
            let r = &mut self.regions[id as usize];
            r.previous = (r.rect, r.cell);
            if r.rect.is_empty() {
                continue;
            }
            if !cuts.iter().any(|c| r.rect.intersects(*c)) {
                r.emit_normal(out, protocol, id, tracker, passthrough)?;
                continue;
            }
            let mut pieces = vec![r.rect];
            for &cut in cuts {
                pieces = pieces
                    .into_iter()
                    .flat_map(|p| outside_popup(p, cut))
                    .filter(|p| !p.is_empty())
                    .collect();
            }
            let dirty = r.present_rgba() != r.prev_rgba;
            for piece in pieces {
                if dirty {
                    let Some(bytes) = surface_bytes(dimensions(piece, r.cell)) else {
                        continue;
                    };
                    let mut data = vec![0; bytes];
                    copy_rows(r.present_rgba(), r.rect, &mut data, piece, piece, r.cell);
                    if protocol == Protocol::Sixel {
                        let bg = r.background;
                        let mut prev = Vec::new();
                        sixel(out, piece, r.cell, bg, &data, &mut prev, passthrough)?;
                    } else {
                        let kitty = (protocol == Protocol::Kitty).then(|| piece_id(next));
                        image(out, piece, r.cell, &data, kitty, tracker, passthrough)?;
                    }
                }
                if protocol == Protocol::Kitty {
                    next += 1;
                }
            }
            if dirty {
                r.prev_rgba.clone_from(if r.present_rgba.is_empty() {
                    &r.base_rgba
                } else {
                    &r.present_rgba
                });
            }
        }
        self.pieces = next;
        self.cuts.clear();
        self.cuts.extend_from_slice(cuts);
        self.protocol = Some(protocol);
        Ok(())
    }
}

fn copy_rows(src: &[u8], from: Rect, dst: &mut [u8], to: Rect, clip: Rect, cell: CellSize) {
    let (w, h) = dimensions(clip, cell);
    let len = w as usize * 4;
    let offset = |r: Rect, row: u32| {
        let x = u32::from(clip.x - r.x) * u32::from(cell.0);
        let y = u32::from(clip.y - r.y) * u32::from(cell.1) + row;
        (y as usize * dimensions(r, cell).0 as usize + x as usize) * 4
    };
    for row in 0..h {
        let (s, d) = (offset(from, row), offset(to, row));
        dst[d..d + len].copy_from_slice(&src[s..s + len]);
    }
}

fn image(
    out: &mut impl Write,
    r: Rect,
    cell: CellSize,
    rgba: &[u8],
    kitty: Option<u32>,
    tracker: &mut PixelLayerTracker,
    passthrough: bool,
) -> Result<()> {
    let (w, h) = dimensions(r, cell);
    let payload = if let Some(id) = kitty {
        tracker.mark_kitty_used();
        encode_kitty_band_rgba(rgba, w, h, r.width, r.height, id)?
    } else {
        let osc = encode_iterm2_rgba(rgba, w, h, r.width, r.height)?;
        // Keep a single image for ordinary regions. An oversized OSC needs
        // independent, cell-aligned PNGs, each with its own absolute CUP.
        let limit = if passthrough { 512 * 1024 } else { 1024 * 1024 };
        if osc.len() > limit && r.height > 1 {
            let rows = r.height / 2;
            let (top, bottom) =
                rgba.split_at(rgba.len() / usize::from(r.height) * usize::from(rows));
            let first = Rect { height: rows, ..r };
            image(out, first, cell, top, None, tracker, passthrough)?;
            return image(
                out,
                Rect {
                    y: r.y + rows,
                    height: r.height - rows,
                    ..r
                },
                cell,
                bottom,
                None,
                tracker,
                passthrough,
            );
        }
        if passthrough && osc.len() > limit {
            anyhow::ensure!(r.width > 1, "iTerm2 cell exceeds tmux payload limit");
            let left = r.width / 2;
            for (x, width) in [(r.x, left), (r.x + left, r.width - left)] {
                let tile = Rect { x, width, ..r };
                let mut data = vec![0; rgba.len() / usize::from(r.width) * usize::from(width)];
                copy_rows(rgba, r, &mut data, tile, tile, cell);
                image(out, tile, cell, &data, None, tracker, true)?;
            }
            return Ok(());
        }
        osc
    };
    for (i, chunk) in payload.split_inclusive("\x1b\\").enumerate() {
        if !passthrough || i == 0 {
            write!(out, "\x1b[{};{}H", r.y + 1, r.x + 1)?;
        }
        write_tmux_passthrough(out, chunk.as_bytes(), passthrough)?;
    }
    Ok(())
}

fn sixel(
    out: &mut impl Write,
    r: Rect,
    cell: CellSize,
    [red, green, blue, _]: Rgba,
    rgba: &[u8],
    prev: &mut Vec<u8>,
    passthrough: bool,
) -> Result<()> {
    let geom = CanvasBandGeom {
        origin_col: r.x,
        origin_row: r.y,
        cols: r.width,
        rows: r.height,
        px_w: dimensions(r, cell).0,
        cell_h: cell.1,
    };
    if let Some(strip) = compute_dirty_sixel_strip(rgba, prev, geom)? {
        if strip.px_h < u32::from(strip.rows) * u32::from(cell.1) {
            write!(
                out,
                "\x1b[{};{}H\x1b[48;2;{red};{green};{blue}m\x1b[{}X\x1b[0m",
                r.bottom(),
                r.x + 1,
                r.width
            )?;
        }
        emit_sixel_strip_with_passthrough(out, rgba, prev, geom, strip, passthrough)?;
    }
    Ok(())
}
