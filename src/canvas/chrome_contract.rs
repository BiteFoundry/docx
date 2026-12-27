//! Geometry and command identities shared by the canvas and its cell widgets.
use ratatui::layout::Rect;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToolbarMode {
    #[default]
    Compact,
    FullRibbon,
}

pub(super) fn default_drawer_width(w: u16) -> u16 {
    match w {
        80..100 => 26,
        144.. => 28,
        _ => 24,
    }
}

pub fn is_drawer_overlay(w: u16, h: u16, rail_w: u16, drawer_w: u16) -> bool {
    w < 100 || h < 18 || w.saturating_sub(rail_w) < drawer_w.saturating_add(53)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CanvasLayoutRects {
    pub tab_bar: Rect,
    pub ribbon: Rect,
    /// One row under the bars for a notice, see [`Self::with_banner`].
    pub banner: Rect,
    pub ruler: Rect,
    pub rail: Rect,
    pub drawer: Rect,
    pub drawer_divider: Rect,
    pub drawer_overlay: bool,
    pub doc: Rect,
    pub v_scroll: Rect,
    pub h_scroll: Rect,
    pub corner: Rect,
    pub status: Rect,
}

impl CanvasLayoutRects {
    /// All scroll controls and the docked divider lie inside their owning region.
    pub fn compute_pixel(
        w: u16,
        h: u16,
        ribbon_expanded: bool,
        show_ruler: bool,
        drawer_open: bool,
        drawer_width: Option<u16>,
    ) -> Self {
        let bar = 1 + u16::from(h >= 22);
        let status = (1 + u16::from(h >= 30)).min(h);
        let bottom = h - status;
        let top = (bar * (1 + u16::from(ribbon_expanded))).min(bottom);
        let rail_w = (4 + u16::from(w >= 100)).min(w.saturating_sub(1));
        let mut layout = Self {
            tab_bar: Rect::new(0, 0, w, bar.min(top)),
            rail: Rect::new(0, top, rail_w, bottom - top),
            status: Rect::new(0, bottom, w, status),
            ..Self::default()
        };
        if top > bar {
            layout.ribbon = Rect::new(0, bar, w, top - bar);
        }
        let mut left = rail_w;
        if drawer_open {
            let width = drawer_width
                .unwrap_or_else(|| default_drawer_width(w))
                .min(w - left);
            layout.drawer = Rect::new(left, top, width, bottom - top);
            layout.drawer_overlay = is_drawer_overlay(w, h, rail_w, width);
            if !layout.drawer_overlay && width > 0 {
                left += width;
                layout.drawer_divider = Rect::new(left - 1, top, 1, bottom - top);
            }
        }
        let mut y = top;
        if show_ruler && h >= 18 {
            layout.ruler = Rect::new(left, y, w - left, 1 + u16::from(h >= 30));
            y = layout.ruler.bottom();
        }
        layout.doc = Rect::new(left, y, w - left, bottom - y);
        if !layout.doc.is_empty() {
            layout.v_scroll = Rect::new(w - 1, y, 1, bottom - y);
            layout.h_scroll = Rect::new(left, bottom - 1, w - left, 1);
            layout.corner = Rect::new(w - 1, bottom - 1, 1, 1);
        }
        layout
    }

    /// The same with a row for a notice under the bars, as long as the pages keep one.
    pub fn with_banner(mut self) -> Self {
        if self.doc.height < 2 {
            return self;
        }
        self.banner = Rect::new(0, self.rail.y, self.tab_bar.width, 1);
        self.ruler.y += 1;
        for below in [
            &mut self.rail,
            &mut self.drawer,
            &mut self.drawer_divider,
            &mut self.doc,
            &mut self.v_scroll,
        ] {
            below.y += 1;
            below.height = below.height.saturating_sub(1);
        }
        self
    }

    pub fn compute(
        w: u16,
        h: u16,
        ribbon_expanded: bool,
        show_ruler: bool,
        drawer_open: bool,
        drawer_width: Option<u16>,
    ) -> Self {
        let (rail_w, default_width) = match w {
            0..100 => (3, 24),
            100..144 => (4, 28),
            _ => (5, 32),
        };
        let right = w.saturating_sub(1);
        let bottom = h.saturating_sub(2);
        let rail_w = rail_w.min(right);
        let top = (1 + u16::from(ribbon_expanded)).min(bottom);
        let row = |y| Rect::new(0, y, w, 1);
        let mut layout = Self {
            tab_bar: row(0),
            status: row(h.saturating_sub(1)),
            rail: Rect::new(0, top, rail_w, bottom - top),
            corner: Rect::new(right, bottom, 1, 1),
            ..Self::default()
        };
        if ribbon_expanded && top > 1 {
            layout.ribbon = row(1);
        }
        let mut left = rail_w;
        if drawer_open {
            let width = drawer_width.unwrap_or(default_width).min(right - left);
            layout.drawer = Rect::new(left, top, width, bottom - top);
            layout.drawer_overlay = right - left < width.saturating_add(53);
            if !layout.drawer_overlay {
                layout.drawer_divider = Rect::new(left + width, top, 1, bottom - top);
                left += width + 1;
            }
        }
        let width = right - left;
        let mut y = top;
        if show_ruler && h >= 18 {
            layout.ruler = Rect::new(left, y, width, 1);
            y += 1;
        }
        layout.doc = Rect::new(left, y, width, bottom - y);
        layout.v_scroll = Rect::new(right, y, 1, bottom - y);
        layout.h_scroll = Rect::new(left, bottom, width, 1);
        layout
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZoomMode {
    Manual(u16),
    FitWidth,
    FitPage,
}
impl Default for ZoomMode {
    fn default() -> Self {
        Self::Manual(100)
    }
}

/// All screen coordinates here are local to the document viewport.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CanvasProjection {
    pub scale: f64,
    pub origin: [f64; 2],
    pub scroll: [f64; 2],
    pub limit: [f64; 2],
    pub doc_size: [f64; 2],
    pub viewport_px: [f64; 2],
}

impl CanvasProjection {
    const PAD: f64 = 16.;
    pub fn density(cell: (u16, u16)) -> f64 {
        (f64::from(cell.0) / 10.0)
            .min(f64::from(cell.1) / 20.0)
            .max(1.0)
    }
    pub fn manual_scale(pct: u16, cell: (u16, u16)) -> f64 {
        Self::density(cell) * f64::from(pct.clamp(50, 200)) / 100.0
    }
    pub fn new(viewport_px: [f64; 2], doc_size: [f64; 2], scale: f64, scroll: [f64; 2]) -> Self {
        let origin = [
            ((viewport_px[0] - scale * doc_size[0]) / 2.0)
                .max(Self::PAD)
                .round(),
            Self::PAD,
        ];
        let limit = std::array::from_fn(|i| {
            (scale * doc_size[i] + 2. * Self::PAD - viewport_px[i]).max(0.)
        });
        let scroll = std::array::from_fn(|i| scroll[i].clamp(0., limit[i]));
        Self {
            scale,
            origin,
            scroll,
            limit,
            doc_size,
            viewport_px,
        }
    }
    pub fn screen(&self, doc: [f64; 2]) -> [f64; 2] {
        std::array::from_fn(|i| self.origin[i] + self.scale * doc[i] - self.scroll[i])
    }
    /// Round shared edges so adjacent rectangles meet at the same pixel.
    pub fn project_rect(&self, rect: (i32, i32, i32, i32)) -> (i32, i32, i32, i32) {
        let (x, y, w, h) = rect;
        let [x, y, w, h] = [x, y, w, h].map(f64::from);
        let [x0, y0] = self.screen([x, y]).map(|v| v.round() as i32);
        let [x1, y1] = self.screen([x + w, y + h]).map(|v| v.round() as i32);
        (x0, y0, x1 - x0, y1 - y0)
    }
    pub fn doc(&self, screen: [f64; 2]) -> [f64; 2] {
        std::array::from_fn(|i| (screen[i] + self.scroll[i] - self.origin[i]) / self.scale)
    }
    pub fn zoom_preserving_anchor(&self, new_scale: f64, anchor_screen: [f64; 2]) -> Self {
        let anchor = self.doc(anchor_screen);
        let mut next = Self::new(self.viewport_px, self.doc_size, new_scale, [0.; 2]);
        let projected = next.screen(anchor);
        next.scroll =
            std::array::from_fn(|i| (projected[i] - anchor_screen[i]).clamp(0., next.limit[i]));
        next
    }
    pub fn fit_width_scale(viewport_px: [f64; 2], doc_w: f64) -> f64 {
        (viewport_px[0] - 2. * Self::PAD).max(1.) / doc_w
    }
    pub fn fit_page_scale(viewport_px: [f64; 2], page_size: [f64; 2]) -> f64 {
        Self::fit_width_scale(viewport_px, page_size[0])
            .min((viewport_px[1] - 2. * Self::PAD).max(1.) / page_size[1])
    }
    pub fn display_pct(scale: f64) -> u16 {
        (scale * 100.).floor() as u16
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RulerUnit {
    #[default]
    Cm,
    Inch,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RibbonTab {
    Home,
    Insert,
    Layout,
    Review,
    View,
    TableLayout,
    TableDesign,
    Picture,
    Object,
    HeaderFooter,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RailItem {
    Files,
    Outline,
    Comments,
    Revisions,
    Notes,
    Bookmarks,
    Stats,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusControl {
    PageJump,
    Stats,
    MarkupMenu,
    TrackToggle,
    HangulToggle,
    ViewPaginated,
    ViewContinuous,
    ZoomOut,
    ZoomSlider,
    ZoomMenu,
    ZoomIn,
    FitWidth,
    FitPage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RibbonCommand {
    // Quick access and file
    FileMenu,
    SelectTab(RibbonTab),
    Title,
    CopyPath,
    OpenFile,
    Save,
    Undo,
    Redo,
    Print,
    TextViewer,
    Help,
    Overflow,
    CollapseToggle,
    PinToggle,
    CommandPalette,
    NewDocument,
    NewFromTemplate,
    RecentFiles,
    BrowseFiles,
    SearchFiles,
    ParentFolder,
    SaveAs,
    SaveCopy,
    Reload,
    Close,
    Quit,
    ExportPdf,
    PrintPreview,
    ImportMarkdown,
    ExportMarkdown,
    ExportRtf,
    Properties,
    Protection,
    Unprotect,
    Inspect,
    Sanitize,
    Fill,
    Merge,
    Preferences,

    // Home
    Paste,
    PasteText,
    PasteMatchDestination,
    Cut,
    Copy,
    FormatPainter,
    FontPicker,
    EastAsianFont,
    FontSize,
    GrowFont,
    ShrinkFont,
    Bold,
    Italic,
    Underline,
    Strikethrough,
    UnderlineStyle,
    DoubleStrike,
    Subscript,
    Superscript,
    TextColor,
    Highlight,
    ClearHighlight,
    TextShading,
    LetterSpacing,
    AllCaps,
    SmallCaps,
    ChangeCase,
    ClearFormatting,
    AlignLeft,
    AlignCenter,
    AlignRight,
    Justify,
    Bullets,
    Numbering,
    ListPicker,
    ListLevel,
    RestartList,
    ContinueList,
    Outdent,
    Indent,
    FirstLine,
    LineSpacing,
    ParagraphSpacing,
    ParagraphBox,
    ParagraphBorders,
    ParagraphShading,
    Tabs,
    ShowInvisibles,
    Sort,
    StylePicker,
    NewStyle,
    UpsertStyle,
    Defaults,
    Find,
    Replace,
    GoTo,
    SelectAll,
    SelectObject,

    // Insert
    CoverPage,
    BlankPage,
    PageBreak,
    InsertTable,
    TextToTable,
    InsertImage,
    InlineImage,
    PasteImage,
    InsertTextbox,
    InsertChart,
    InsertEquation,
    Symbol,
    Hyperlink,
    RemoveLink,
    AddBookmark,
    GoToBookmark,
    DeleteBookmark,
    CrossReference,
    InsertField,
    DateTime,
    RefreshFields,
    HeaderFooter,
    Header,
    Footer,
    PageNumber,
    Footnote,
    Endnote,
    Notes,
    EditNote,
    DeleteNote,
    ReturnToReference,
    InsertToc,
    UpdateToc,
    Caption,
    InsertSdt,
    NextControl,
    SetSdtValue,
    AddComment,
    SaveSnippet,
    InsertSnippet,

    // Layout
    PageSetup,
    Margins,
    PaperSize,
    Orientation,
    Columns,
    InsertSection,
    DeleteSection,
    LineNumbers,
    VerticalAlign,
    PageDecorations,
    PageBorders,
    PageColor,
    Watermark,
    ParagraphFlow,
    Indents,
    DocumentDesign,
    ObjectPosition,
    WrapText,
    BringForward,
    SendBackward,
    AlignObjects,
    GroupObjects,

    // Review
    Comments,
    ReplyComment,
    EditComment,
    ResolveComment,
    ReopenComment,
    DeleteComment,
    PreviousComment,
    NextComment,
    ShowResolved,
    TrackChanges,
    TrackFile,
    MarkupMenu,
    SimpleMarkup,
    AllMarkup,
    NoMarkup,
    OriginalMarkup,
    Revisions,
    PreviousRevision,
    NextRevision,
    FilterRevisions,
    Accept,
    Reject,
    AcceptNext,
    RejectNext,
    AcceptAll,
    RejectAll,
    Compare,
    Combine,
    Stats,
    RestrictEditing,

    // View
    ToggleView,
    ViewPaginated,
    ViewContinuous,
    PageJump,
    PageList,
    PreviousPage,
    NextPage,
    HangulToggle,
    ZoomOut,
    ZoomMenu,
    ZoomIn,
    ZoomReset,
    FitWidth,
    FitPage,
    RepeatFit,
    ShowRuler,
    RulerUnit,
    MiniBar,
    CompactToolbar,
    DarkPaper,
    Theme,
    KeyTips,
    Files,
    Outline,
    Bookmarks,
    DrawerWidth,
    DrawerClose,
    FocusMode,
    ReadMode,
    CollapseHeading,
    MoveHeading,
    ScrollVertical,
    ScrollHorizontal,
    ScrollHome,

    // Table layout and design
    SelectCell,
    SelectRow,
    SelectColumn,
    SelectTable,
    Gridlines,
    RowAbove,
    RowBelow,
    ColumnLeft,
    ColumnRight,
    DeleteRow,
    DeleteColumn,
    DeleteTable,
    MergeCells,
    SplitCells,
    ColumnWidth,
    RowHeight,
    DistributeRows,
    DistributeColumns,
    AutoFitContents,
    AutoFitWindow,
    FixedWidth,
    TableProperties,
    RepeatHeader,
    AllowRowSplit,
    CellAlign,
    CellDirection,
    CellMargins,
    CellNoWrap,
    TableStyle,
    FirstRow,
    LastRow,
    FirstColumn,
    LastColumn,
    BandedRows,
    BandedColumns,
    CellFill,
    CellBorders,
    BorderPen,
    BorderEraser,
    SortTable,
    TableToText,

    // Pictures, objects and stories
    ImageSize,
    LockAspect,
    ResetImageSize,
    ReplaceImage,
    DeleteImage,
    UpdateChart,
    ChartTitle,
    ChartSource,
    EditTextbox,
    DeleteTextbox,
    EditEquation,
    DeleteEquation,
    DeleteChart,
    DeleteObject,
    SwitchStory,
    PreviousSection,
    NextSection,
    DefaultSlot,
    FirstSlot,
    EvenSlot,
    DifferentFirst,
    DifferentEven,
    LinkPrevious,
    UnlinkPrevious,
    RemoveStory,
    PageCount,
    PageNumberFormat,
    StoryDate,
    StoryProperty,
    StoryImage,
    StoryTable,
    StoryPosition,
    CloseStory,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverflowEntry {
    pub command: RibbonCommand,
    pub label: String,
    pub shortcut: Option<String>,
    pub enabled: bool,
    pub active: bool,
    pub has_dropdown: bool,
    pub group: &'static str,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChromeHit {
    FileMenu,
    Tab(RibbonTab),
    Qat(RibbonCommand),
    Title,
    Button(RibbonCommand),
    SplitArrow(RibbonCommand),
    Overflow,
    CollapseToggle,
    PinToggle,
    ToolbarModeToggle,
    Status(StatusControl),
    Rail(RailItem),
    DrawerClose,
    DrawerDivider,
    DrawerItem(usize),
    DrawerAction(String),
    VScroll,
    HScroll,
    ScrollCorner,
    RulerUnitToggle,
    RulerTabAlign,
    RulerTrack,
    PopoverItem(usize),
    MiniBar(RibbonCommand),
    FindControl(&'static str),
}

#[cfg(test)]
mod tests {
    use super::CanvasProjection;

    #[test]
    fn density_uses_the_smaller_cell_ratio_with_a_floor_of_one() {
        for cell in [(8, 16), (9, 19), (10, 20)] {
            assert_eq!(CanvasProjection::density(cell), 1.0);
        }
        for cell in [(15, 30), (15, 40), (20, 30)] {
            assert_eq!(CanvasProjection::density(cell), 1.5);
        }
    }

    #[test]
    fn manual_scale_clamps_the_percentage_before_applying_density() {
        for (pct, expected) in [(25, 0.75), (100, 1.5), (125, 1.875), (250, 3.0)] {
            assert_eq!(CanvasProjection::manual_scale(pct, (15, 30)), expected);
        }
    }

    #[test]
    fn odd_document_width_centres_on_a_whole_pixel() {
        let p = CanvasProjection::new([1000., 600.], [795., 900.], 1., [0.; 2]);
        assert_eq!(p.origin, [103., 16.]);
    }

    #[test]
    fn projected_rectangles_share_horizontal_and_vertical_edges() {
        let p = CanvasProjection::new([400.; 2], [800.; 2], 1.25, [0.25; 2]);
        let (x, y, w, h) = p.project_rect((3, 3, 2, 2));
        assert_eq!((x, y, w, h), (20, 20, 2, 2));
        assert_eq!(x + w, p.project_rect((5, 3, 2, 2)).0);
        assert_eq!(y + h, p.project_rect((3, 5, 2, 2)).1);
    }

    #[test]
    fn fractional_coordinates_round_trip_at_the_scroll_limit() {
        let p = CanvasProjection::new([608., 304.], [794., 1123.], 1.25, [2000.; 2]);
        assert_eq!(p.scroll, [416.5, 1131.75]);
        let doc = [400.25, 925.5];
        let screen = [99.8125, 41.125];
        assert_eq!(p.screen(doc), screen);
        assert_eq!(p.doc(screen), doc);
    }
}
