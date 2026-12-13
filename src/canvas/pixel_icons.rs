//! Studio line icons on a 16-unit grid.
use super::pixel_ui::{PixelSurface, Rgba};
use tiny_skia::{PathBuilder, Transform};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconId {
    OpenFile,
    Undo,
    Redo,
    Save,
    Print,
    Search,
    Lock,
    Pin,
    ChevronDown,
    ChevronUp,
    More,
    Bold,
    Italic,
    Underline,
    Strike,
    TextColor,
    Highlight,
    AlignLeft,
    AlignCenter,
    AlignRight,
    Justify,
    LineSpacing,
    Table,
    AddComment,
    Files,
    Outline,
    Comments,
    Revisions,
    Notes,
    Bookmarks,
    Stats,
    Page,
    Web,
    Minus,
    Plus,
    FitWidth,
    Check,
    Close,
}

fn line(p: &mut PathBuilder, points: &[(f32, f32)]) {
    p.move_to(points[0].0, points[0].1);
    for &(x, y) in &points[1..] {
        p.line_to(x, y);
    }
}

pub fn draw_icon(
    surf: &mut PixelSurface<'_>,
    icon: IconId,
    x: f32,
    y: f32,
    size_px: f32,
    color: Rgba,
) {
    use IconId::*;
    let mut p = PathBuilder::new();
    let mut path = |points: &[(f32, f32)]| line(&mut p, points);
    match icon {
        OpenFile | Files => {
            path(&[
                (2., 13.),
                (2., 3.),
                (6., 3.),
                (8., 5.),
                (13., 5.),
                (13., 7.),
            ]);
            if icon == OpenFile {
                path(&[(2., 13.), (4., 7.), (15., 7.), (13., 13.), (2., 13.)]);
            } else {
                path(&[(13., 7.), (13., 13.), (2., 13.)]);
            }
        }
        Undo | Redo => {
            let flip = |u| if icon == Undo { u } else { 16. - u };
            path(&[(flip(6.), 2.5), (flip(2.), 6.5), (flip(6.), 10.5)]);
            path(&[(flip(2.), 6.5), (flip(9.), 6.5)]);
            p.quad_to(flip(14.), 6.5, flip(14.), 13.);
        }
        Save => {
            path(&[
                (3., 2.),
                (11., 2.),
                (14., 5.),
                (14., 14.),
                (2., 14.),
                (2., 2.),
                (3., 2.),
            ]);
            path(&[(5., 2.), (5., 6.), (10., 6.), (10., 2.)]);
            path(&[(5., 14.), (5., 9.), (11., 9.), (11., 14.)]);
        }
        Print => {
            path(&[(4., 5.), (4., 2.), (12., 2.), (12., 5.)]);
            path(&[
                (4., 11.),
                (1.5, 11.),
                (1.5, 5.),
                (14.5, 5.),
                (14.5, 11.),
                (12., 11.),
            ]);
            path(&[(4., 9.), (12., 9.), (12., 14.), (4., 14.), (4., 9.)]);
        }
        Search => {
            path(&[(10., 10.), (14., 14.)]);
            p.push_circle(6.8, 6.8, 4.5);
        }
        Lock => {
            path(&[(3., 7.), (13., 7.), (13., 14.), (3., 14.), (3., 7.)]);
            path(&[(8., 10.), (8., 11.)]);
            p.move_to(5., 7.);
            p.cubic_to(5., 0., 11., 0., 11., 7.);
        }
        Pin => {
            path(&[
                (5., 2.),
                (11., 2.),
                (10., 7.),
                (13., 10.),
                (3., 10.),
                (6., 7.),
                (5., 2.),
            ]);
            path(&[(8., 10.), (8., 14.)]);
        }
        ChevronDown => path(&[(4., 6.), (8., 10.), (12., 6.)]),
        ChevronUp => path(&[(4., 10.), (8., 6.), (12., 10.)]),
        More => {
            for u in [3., 8., 13.] {
                p.push_circle(u, 8., 0.65);
            }
        }
        Bold => {
            path(&[(4., 13.), (4., 3.), (9., 3.)]);
            p.cubic_to(12.5, 3., 12.5, 7.6, 9., 7.6);
            p.line_to(4., 7.6);
            p.line_to(9.5, 7.6);
            p.cubic_to(13.5, 7.6, 13.5, 13., 9.5, 13.);
            p.close();
        }
        Italic => {
            path(&[(6., 3.), (12., 3.)]);
            path(&[(4., 13.), (10., 13.)]);
            path(&[(9.5, 3.), (6.5, 13.)]);
        }
        Underline => {
            path(&[(3., 14.), (13., 14.)]);
            path(&[(4., 2.), (4., 7.)]);
            p.cubic_to(4., 12.5, 12., 12.5, 12., 7.);
            p.line_to(12., 2.);
        }
        Strike => {
            path(&[(2., 8.), (14., 8.)]);
            p.move_to(11.5, 4.5);
            p.cubic_to(10., 1., 3., 2., 5., 6.);
            p.cubic_to(6., 8., 11., 8., 11., 11.);
            p.cubic_to(11., 14., 5., 14., 4., 11.5);
        }
        TextColor => {
            path(&[(3., 12.), (8., 2.), (13., 12.)]);
            path(&[(5., 9.), (11., 9.)]);
            path(&[(2., 14.), (14., 14.)]);
        }
        Highlight => {
            path(&[
                (3., 12.),
                (3., 8.),
                (10., 1.5),
                (14., 5.5),
                (7., 12.),
                (3., 12.),
            ]);
            path(&[(2., 14.), (12., 14.)]);
        }
        AlignLeft | AlignRight | AlignCenter | Justify => {
            for v in [3., 6.5, 10., 13.5] {
                let gap = if v == 3. || v == 10. || icon == Justify {
                    0.
                } else {
                    4.
                };
                let from = 2.
                    + match icon {
                        AlignCenter => gap / 2.,
                        AlignRight => gap,
                        _ => 0.,
                    };
                path(&[(from, v), (from + 12. - gap, v)]);
            }
        }
        LineSpacing => {
            for v in [4., 8., 12.] {
                path(&[(8., v), (14., v)]);
            }
            path(&[(4., 3.), (4., 13.)]);
            path(&[(2., 5.), (4., 3.), (6., 5.)]);
            path(&[(2., 11.), (4., 13.), (6., 11.)]);
        }
        Table => {
            path(&[(2., 3.), (14., 3.), (14., 13.), (2., 13.), (2., 3.)]);
            for v in [6.3, 9.7] {
                path(&[(2., v), (14., v)]);
            }
            for u in [6., 10.] {
                path(&[(u, 3.), (u, 13.)]);
            }
        }
        AddComment | Comments => {
            path(&[
                (2., 3.),
                (14., 3.),
                (14., 11.),
                (8., 11.),
                (4., 14.),
                (4., 11.),
                (2., 11.),
                (2., 3.),
            ]);
            if icon == AddComment {
                path(&[(6., 7.), (10., 7.)]);
                path(&[(8., 5.), (8., 9.)]);
            }
        }
        Outline => {
            for v in [4., 8., 12.] {
                path(&[(2., v), (3., v)]);
                path(&[(6., v), (14., v)]);
            }
        }
        Revisions => {
            path(&[(2., 4.), (14., 4.)]);
            path(&[(2., 8.), (7., 8.)]);
            path(&[(2., 12.), (8., 12.)]);
            path(&[(9., 14.), (14., 9.)]);
            p.push_circle(12., 8., 2.);
        }
        Notes => {
            path(&[
                (2., 2.),
                (14., 2.),
                (14., 10.),
                (10., 14.),
                (2., 14.),
                (2., 2.),
            ]);
            path(&[(10., 14.), (10., 10.), (14., 10.)]);
            path(&[(5., 6.), (11., 6.)]);
        }
        Bookmarks => path(&[
            (4., 2.),
            (12., 2.),
            (12., 14.),
            (8., 11.),
            (4., 14.),
            (4., 2.),
        ]),
        Stats => {
            path(&[(2., 2.), (2., 14.), (14., 14.)]);
            for (u, v) in [(5., 9.), (9., 4.), (13., 7.)] {
                path(&[(u, 11.), (u, v)]);
            }
        }
        Page => {
            path(&[
                (3., 2.),
                (10., 2.),
                (13., 5.),
                (13., 14.),
                (3., 14.),
                (3., 2.),
            ]);
            path(&[(10., 2.), (10., 5.), (13., 5.)]);
        }
        Web => {
            path(&[(2., 8.), (14., 8.)]);
            p.push_circle(8., 8., 6.);
            p.move_to(8., 2.);
            p.cubic_to(4., 4., 4., 12., 8., 14.);
            p.cubic_to(12., 12., 12., 4., 8., 2.);
        }
        Minus | Plus => {
            path(&[(3., 8.), (13., 8.)]);
            if icon == Plus {
                path(&[(8., 3.), (8., 13.)]);
            }
        }
        FitWidth => {
            for u in [2., 14.] {
                path(&[(u, 3.), (u, 13.)]);
            }
            path(&[(4., 8.), (12., 8.)]);
            path(&[(6., 6.), (4., 8.), (6., 10.)]);
            path(&[(10., 6.), (12., 8.), (10., 10.)]);
        }
        Check => path(&[(2.5, 8.), (6.5, 12.), (13.5, 4.)]),
        Close => {
            path(&[(4., 4.), (12., 12.)]);
            path(&[(4., 12.), (12., 4.)]);
        }
    }
    let s = size_px / 16.;
    let transform = Transform::from_row(s, 0., 0., s, x, y);
    if let Some(path) = p.finish().and_then(|p| p.transform(transform)) {
        surf.stroke_path(
            &path,
            (s * if icon == Bold { 1.9 } else { 1.45 }).max(1.),
            color,
        );
    }
}
