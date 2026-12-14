//! Studio drawing primitives. Rectangles in pixels use [x, y, width, height].
pub use bitefoundry_pixel_ui::{
    blend_glyph_mask, cell_pixels, snapped_glyph, ui_font_px, DrawCtx, PixelOverlayRect,
    PixelSurface, PxRect, Rgba, StudioPalette, UiFontRole,
};

pub type PixelHitCollector<'a> =
    bitefoundry_pixel_ui::PixelHitCollector<'a, super::chrome_contract::ChromeHit>;

#[cfg(test)]
mod tests {
    use super::*;
    use cosmic_text::{
        Attrs, Buffer, CacheKey, CacheKeyFlags, FontSystem, Hinting, Metrics, PhysicalGlyph,
        Shaping, SubpixelBin, SwashCache, SwashContent, SwashImage, Weight, Wrap,
    };

    const BLACK: Rgba = [0, 0, 0, 255];
    const WHITE: Rgba = [255; 4];

    #[test]
    fn snapped_mask_and_transfer() {
        for (dst, ink, expected) in [
            (WHITE, BLACK, [255, 198, 119, 46, 0]),
            (BLACK, WHITE, [0, 52, 128, 204, 255]),
        ] {
            for (c, value) in [0, 64, 128, 192, 255].into_iter().zip(expected) {
                let [r, g, b, a] = blend_glyph_mask(dst, ink, c);
                assert_eq!([r, r, 255], [g, b, a]);
                assert!(r.abs_diff(value) <= 1, "coverage {c}: {r} vs {value}");
            }
            assert_eq!(blend_glyph_mask(dst, ink, 0), dst);
            assert_eq!(blend_glyph_mask(dst, ink, 255), ink);
        }
        // Probe both private transfer tables through the red channel. For 255 -> 18,
        // red drops from 19 to 18 exactly above weight 65535 - 16. At alpha 156,
        // 255 -> 4 drops from 168 to 167 only at the full weight of 65535.
        for (dst, mut ink) in [
            (WHITE, [18, 0, 0, 255]),
            ([255, 0, 0, 255], [18, 255, 255, 255]),
        ] {
            for c in 0..255 {
                assert!(blend_glyph_mask(dst, ink, c)[0] >= 19, "coverage {c}");
            }
            ink[0] = 4;
            ink[3] = 156;
            assert_eq!(blend_glyph_mask(dst, ink, 255)[0], 167);
        }
        let bg = [17, 38, 174, 255];
        assert_eq!(blend_glyph_mask(bg, [231, 10, 19, 0], 128), bg);
        assert_eq!(
            blend_glyph_mask(WHITE, [0, 0, 0, 128], 255),
            [187, 187, 187, 255]
        );

        let mut pixels = [WHITE; 12];
        let mut surf = PixelSurface::new(pixels.as_flattened_mut(), 3, 4);
        let mut fonts = FontSystem::new();
        let mut ctx = DrawCtx {
            surf: &mut surf,
            palette: &StudioPalette::LIGHT,
            fonts: &mut fonts,
            swash: &mut SwashCache::new(),
        };
        let mut buffer = Buffer::new_empty(Metrics::new(10., 12.));
        buffer.set_hinting(Hinting::Enabled);
        buffer.set_wrap(Wrap::None);
        buffer.set_text("I", &Attrs::new(), Shaping::Advanced, None);
        buffer.shape_until_scroll(ctx.fonts, false);
        assert_eq!(
            ctx.measure_text("I", 10., Attrs::new()),
            buffer.layout_runs().next().unwrap().line_w
        );
        assert_eq!(buffer.hinting(), Hinting::Enabled);
        let mut g = buffer.layout_runs().next().unwrap().glyphs[0].clone();
        g.x = 1.25;
        g.y = 1.5;
        g.x_offset = 0.125;
        g.y_offset = 0.125;
        g.font_weight = Weight::BOLD;
        g.cache_key_flags = CacheKeyFlags::FAKE_ITALIC;
        let glyph = snapped_glyph(&g, [-0.6, 3.3], 1.5);
        let key = glyph.cache_key;
        assert_eq!((glyph.x, glyph.y), (3, 4));
        assert_eq!(
            (key.x_bin, key.y_bin),
            (SubpixelBin::Zero, SubpixelBin::Zero)
        );
        assert_eq!(key.font_size_bits, 15_f32.to_bits());
        assert_eq!((key.font_id, key.glyph_id), (g.font_id, g.glyph_id));
        assert_eq!(
            (key.font_weight, key.flags),
            (Weight::BOLD, CacheKeyFlags::FAKE_ITALIC)
        );

        let mut image = SwashImage::new();
        image.placement.left = -2;
        image.placement.top = 4;
        image.placement.width = 1;
        image.placement.height = 4;
        image.data = vec![255; 4];
        ctx.surf
            .blend_glyph_image(ctx.fonts, &glyph, &image, BLACK, false, [0, 0, 3, 4]);
        assert_eq!(pixels.as_slice(), [WHITE, BLACK, WHITE].repeat(4));
        assert_eq!(
            bold_row(&mut fonts, key, SwashContent::Color),
            [BLACK, BLACK, BLACK, BLACK, WHITE]
        );

        // Widen the original four samples on a regular, non-variable face.
        let regular = fonts
            .db()
            .faces()
            .filter(|face| face.weight.0 == 400)
            .map(|face| face.id)
            .collect::<Vec<_>>();
        let id = regular
            .into_iter()
            .find(|&id| {
                fonts.get_font(id, Weight::BOLD).is_some_and(|font| {
                    font.as_swash()
                        .variations()
                        .find_by_tag(u32::from_be_bytes(*b"wght"))
                        .is_none()
                })
            })
            .unwrap();
        assert_eq!(
            bold_row(
                &mut fonts,
                CacheKey { font_id: id, ..key },
                SwashContent::Mask
            ),
            [255, 136, 32, 255, 128].map(|c| blend_glyph_mask(WHITE, BLACK, c))
        );
    }

    fn bold_row(fonts: &mut FontSystem, cache_key: CacheKey, content: SwashContent) -> [Rgba; 5] {
        let mut pixels = [WHITE; 5];
        let mut image = SwashImage::new();
        image.content = content;
        image.placement.width = 4;
        image.placement.height = 1;
        image.data = if content == SwashContent::Mask {
            vec![255, 64, 0, 255]
        } else {
            BLACK.repeat(4)
        };
        let glyph = PhysicalGlyph {
            cache_key,
            x: 0,
            y: 0,
        };
        PixelSurface::new(pixels.as_flattened_mut(), 5, 1).blend_glyph_image(
            fonts,
            &glyph,
            &image,
            BLACK,
            true,
            [0, 0, 5, 1],
        );
        pixels
    }

    #[test]
    #[cfg(windows)]
    fn synthetic_bold_respects_face_and_weight_axis() {
        let dir = std::path::PathBuf::from(std::env::var_os("WINDIR").unwrap()).join("Fonts");
        for (file, widen) in [
            ("arial.ttf", true),
            ("arialbd.ttf", false),
            ("SegUIVar.ttf", false),
        ] {
            let mut db = cosmic_text::fontdb::Database::new();
            let path = dir.join(file);
            // Segoe UI Variable ships with Windows 11.
            if file == "SegUIVar.ttf" && !path.exists() {
                continue;
            }
            db.load_font_file(path).unwrap();
            let id = db.faces().next().unwrap().id;
            let mut fonts = FontSystem::new_with_locale_and_db("en-US".into(), db);
            let (key, ..) =
                CacheKey::new(id, 1, 15., (0., 0.), Weight::BOLD, CacheKeyFlags::empty());
            let coverage = if widen {
                [255, 136, 32, 255, 128]
            } else {
                [255, 64, 0, 255, 0]
            };
            assert_eq!(
                bold_row(&mut fonts, key, SwashContent::Mask),
                coverage.map(|c| blend_glyph_mask(WHITE, BLACK, c)),
                "{file}"
            );
            assert_eq!(
                bold_row(&mut fonts, key, SwashContent::Color),
                [BLACK, BLACK, BLACK, BLACK, WHITE]
            );
        }
    }

    #[test]
    fn ui_sizes_and_sixel_text_bounds() {
        use UiFontRole::*;
        for (cell, expected) in [
            ((8, 16), [13, 11, 10]),
            ((10, 20), [16, 14, 12]),
            ((15, 30), [24, 21, 18]),
        ] {
            assert_eq!(
                [Primary, Secondary, ScaleBadge].map(|role| ui_font_px(cell, role, cell.1.into())),
                expected
            );
        }
        assert_eq!(ui_font_px((15, 30), Primary, 13), 10);
        assert_eq!(ui_font_px((8, 16), Secondary, -1), 0);
        assert_eq!(ui_font_px((8, 16), Primary, 0), 0);

        let mut pixels = [WHITE; 48 * 24];
        let mut surf = PixelSurface::new(pixels.as_flattened_mut(), 48, 24);
        surf.set_tail_bands(vec![(0, 16, 18, 22)]);
        // Compare each unaffected span with the same text outside the tail band.
        let mut ctx = DrawCtx {
            surf: &mut surf,
            palette: &StudioPalette::LIGHT,
            fonts: &mut FontSystem::new(),
            swash: &mut SwashCache::new(),
        };
        for x in [0., 16.] {
            ctx.draw_text("I", [x, 22., 16., 2.], 13., BLACK, Attrs::new());
            ctx.draw_text("I", [x, 0., 16., 16.], 13., BLACK, Attrs::new());
        }
        let rows = pixels.as_chunks::<48>().0;
        for band in [&rows[22..24], &rows[..16]] {
            assert!(band.iter().any(|r| r[..16] != [WHITE; 16]));
            assert!(band.iter().all(|r| r[..16] == r[16..32]));
        }

        let mut pixels = [WHITE; 48 * 24];
        let mut surf = PixelSurface::new(pixels.as_flattened_mut(), 48, 24);
        surf.set_tail_bands(vec![(0, 16, 18, 22)]);
        let mut ctx = DrawCtx {
            surf: &mut surf,
            palette: &StudioPalette::LIGHT,
            fonts: &mut FontSystem::new(),
            swash: &mut SwashCache::new(),
        };
        assert_eq!(ctx.measure_text("I", 0., Attrs::new()), 0.);
        ctx.draw_text("I", [0., 0., 16., 22.], 0., BLACK, Attrs::new());
        for (x, h) in [(0., 22.), (16., 18.), (32., 22.)] {
            ctx.draw_text("I", [x, 0., 16., h], 13., BLACK, Attrs::new());
        }
        let rows = pixels.as_chunks::<48>().0;
        assert!(rows.iter().all(|r| r[..16] == r[16..32]));
        assert!(rows.iter().any(|r| r[..16] != r[32..]));
        assert!(rows[18..].iter().all(|r| r[..16] == [WHITE; 16]));
    }
}
