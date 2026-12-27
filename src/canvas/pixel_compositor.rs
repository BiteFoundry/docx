//! Five independent cell-aligned images. Paint base surfaces, rebuild overlays
//! back to front, emit images, then let the cell renderer paint heavy dialogs.
use super::{
    chrome_contract::CanvasLayoutRects,
    pixel_ui::{PixelSurface, Rgba, StudioPalette},
};
use anyhow::Result;
use bitefoundry_media::{PixelLayerTracker, TerminalImageProtocol as Protocol, KITTY_BAND_ID_BASE};
use bitefoundry_pixel_ui::{PixelCompositor as Compositor, PixelRegion as Region, RegionSpec};
use bytemuck::TransparentWrapper;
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
}

/// Keep the canvas resize API while borrowing the compositor's region in place.
#[derive(Default, TransparentWrapper)]
#[repr(transparent)]
pub struct PixelRegion(Region);

impl PixelRegion {
    pub fn resize(&mut self, rect: Rect, cell: (u16, u16), background: [u8; 4]) {
        // Oversized regions remain empty until the next successful resize.
        let _ = self.0.resize(rect, cell, background);
    }
}

impl std::ops::Deref for PixelRegion {
    type Target = Region;

    fn deref(&self) -> &Region {
        &self.0
    }
}

impl std::ops::DerefMut for PixelRegion {
    fn deref_mut(&mut self) -> &mut Region {
        &mut self.0
    }
}

pub struct PixelCompositor(Compositor<5>);

impl Default for PixelCompositor {
    fn default() -> Self {
        // A caller can resize and emit individual regions before the first canvas layout.
        let mut inner = Compositor::default();
        let regions = RegionId::ALL.map(|id| RegionSpec {
            rect: Rect::ZERO,
            background: [0; 4],
            kitty_base: id.kitty_base(),
        });
        let _ = inner.layout(regions, (0, 0));
        Self(inner)
    }
}

impl PixelCompositor {
    pub fn layout(&mut self, l: &CanvasLayoutRects, cell: (u16, u16), p: &StudioPalette) -> bool {
        let regions = RegionId::ALL.map(|id| {
            let (rect, background) = match id {
                RegionId::Top => (
                    Rect::new(
                        0,
                        0,
                        l.tab_bar.width,
                        l.tab_bar.height + l.ribbon.height + l.banner.height,
                    ),
                    if l.ribbon.is_empty() {
                        p.chrome_bg
                    } else {
                        p.chrome_bar
                    },
                ),
                RegionId::Left => (
                    Rect::new(0, l.rail.y, l.doc.x, l.rail.height),
                    p.chrome_rail,
                ),
                RegionId::Ruler => (l.ruler, p.ruler_bg),
                RegionId::Doc => (l.doc, p.desk_bg),
                RegionId::Status => (l.status, p.chrome_bg),
            };
            RegionSpec {
                rect,
                background,
                kitty_base: id.kitty_base(),
            }
        });
        self.0.layout(regions, cell)
    }

    pub fn region(&self, id: RegionId) -> &PixelRegion {
        PixelRegion::wrap_ref(self.0.region(id as usize))
    }

    pub fn region_mut(&mut self, id: RegionId) -> &mut PixelRegion {
        PixelRegion::wrap_mut(self.0.region_mut(id as usize))
    }

    pub fn piece_count(&self) -> u32 {
        self.0.piece_count() as u32
    }

    pub fn placed_bands(&self, id: RegionId) -> u16 {
        self.0.placed_bands(id as usize)
    }

    pub fn tmux_passthrough(&self) -> bool {
        self.0.tmux_passthrough()
    }

    pub fn set_tmux_passthrough(&mut self, enabled: bool) {
        self.0.set_tmux_passthrough(enabled);
    }

    pub fn delete_all_kitty(&mut self, out: &mut impl Write) -> std::io::Result<()> {
        self.0.delete_all_kitty(out)
    }

    pub fn reset_overlays(&mut self) {
        self.0.reset_overlays();
    }

    /// False when the shared compositor skipped the card: over its RGBA limit, or across
    /// regions of different cell sizes.
    pub fn composite_overlay(&mut self, area: Rect, draw: impl FnOnce(PixelSurface<'_>)) -> bool {
        self.seed_cell(area);
        self.0.composite_overlay(area, draw)
    }

    /// [`Self::composite_overlay`] after every region is dimmed with `scrim`, which is left
    /// undone when it returns false.
    pub fn composite_overlay_scrim(
        &mut self,
        area: Rect,
        scrim: Rgba,
        draw: impl FnOnce(PixelSurface<'_>),
    ) -> bool {
        self.seed_cell(area);
        self.0.composite_overlay_scrim(area, scrim, draw)
    }

    fn seed_cell(&mut self, area: Rect) {
        // The shared compositor takes its cell size from slot zero. A standalone
        // region can be resized before the top bar exists.
        if self.region(RegionId::Top).rect.is_empty() {
            if let Some(cell) = RegionId::ALL
                .into_iter()
                .map(|id| self.region(id))
                .find(|r| r.rect.intersects(area))
                .map(|r| r.cell)
            {
                self.region_mut(RegionId::Top).cell = cell;
            }
        }
    }

    pub fn emit(
        &mut self,
        out: &mut impl Write,
        protocol: Protocol,
        tracker: &mut PixelLayerTracker,
        cuts: &[Rect],
    ) -> Result<()> {
        self.0.emit(out, protocol, tracker, cuts)
    }
}

#[test]
fn standalone_doc_overlay_uses_its_own_cell_size() {
    let mut pixels = PixelCompositor::default();
    let doc = Rect::new(3, 5, 2, 1);
    pixels
        .region_mut(RegionId::Doc)
        .resize(doc, (8, 16), [255; 4]);
    pixels.composite_overlay(doc, |mut card| {
        assert_eq!((card.width(), card.height()), (16, 16));
        card.clear([0, 0, 0, 255]);
    });
    let region = pixels.region(RegionId::Doc);
    assert_eq!(region.present_rgba(), [0, 0, 0, 255].repeat(256));
    assert_eq!(region.base_rgba, [255; 1024]);
}
