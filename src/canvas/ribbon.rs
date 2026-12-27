//! Cell-only canvas controls. The event loop owns dispatch and the document.
use super::chrome_contract::{
    CanvasLayoutRects, ChromeHit, OverflowEntry, RailItem, RibbonCommand, RibbonTab, StatusControl,
    ZoomMode,
};
use super::layout::{MarkupView, DEFAULT_HALF_PT};
use bitefoundry_docx::{ListKind, ParagraphAlign};
use bitefoundry_runtime::sanitize_terminal_inline;
use bitefoundry_theme::{SemanticStyles, TerminalColorTier};
use bitefoundry_tui_chrome::{
    frame::{fill_surface, FrameStyles},
    is_actionable_key, middle_truncate, truncate_width,
};
use bitefoundry_tui_mouse::HitMap;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
};
use unicode_width::UnicodeWidthStr;
use RibbonCommand::*;
use RibbonTab as Tab;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FocusContext {
    #[default]
    Body,
    Table,
    Picture,
    Chart,
    Textbox,
    Equation,
    HeaderFooter,
}

impl FocusContext {
    pub(super) fn tabs(self) -> &'static [Tab] {
        match self {
            Self::Body => &[],
            Self::Table => &[Tab::TableLayout, Tab::TableDesign],
            Self::Picture => &[Tab::Picture],
            Self::Chart | Self::Textbox | Self::Equation => &[Tab::Object],
            Self::HeaderFooter => &[Tab::HeaderFooter],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TriState {
    #[default]
    Off,
    On,
    Mixed,
}

#[derive(Clone, Debug)]
pub struct RibbonSnapshot {
    pub title: String,
    pub dirty: bool,
    pub untitled: bool,
    pub can_undo: bool,
    pub can_redo: bool,
    pub printing: bool,
    pub has_selection: bool,
    pub in_table: bool,
    pub focus_context: FocusContext,
    pub active_style: String,
    pub font_name: String,
    pub font_size_half_pt: u16,
    pub bold: TriState,
    pub italic: TriState,
    pub underline: TriState,
    pub strike: TriState,
    pub double_strike: TriState,
    pub subscript: TriState,
    pub superscript: TriState,
    pub underline_style: Option<String>,
    pub text_color: Option<String>,
    pub highlight: Option<String>,
    pub align: Option<ParagraphAlign>,
    pub list_kind: Option<ListKind>,
    pub line_spacing: Option<String>,
    pub format_painter: bool,
    pub markup: MarkupView,
    pub track_session: bool,
    pub track_file: bool,
    pub hangul: bool,
    pub show_resolved: bool,
    pub focus_mode: bool,
    pub paginated: bool,
    pub zoom_mode: ZoomMode,
    pub zoom_pct: u16,
    pub page_cur: usize,
    pub page_total: usize,
    pub words: usize,
    pub chars: usize,
    pub show_ruler: bool,
    pub show_invisibles: bool,
    pub compact_toolbar: bool,
    pub dark_paper: bool,
    pub lock_badge: Option<String>,
    pub disabled_commands: Vec<(RibbonCommand, String)>,
    pub active_rail: Option<RailItem>,
    pub legacy_ctrl_equals_subscript: bool,
    pub status_notice: Option<String>,
    /// The notice of the row under the bars.
    pub banner: Option<String>,
    pub unread_comments: usize,
    pub unread_revisions: usize,
}

impl Default for RibbonSnapshot {
    fn default() -> Self {
        Self {
            focus_mode: false,
            show_resolved: true,
            title: "Untitled".into(),
            dirty: false,
            untitled: true,
            can_undo: false,
            can_redo: false,
            printing: false,
            has_selection: false,
            in_table: false,
            focus_context: FocusContext::Body,
            active_style: "Normal".into(),
            font_name: "Font".into(),
            font_size_half_pt: DEFAULT_HALF_PT,
            bold: TriState::Off,
            italic: TriState::Off,
            underline: TriState::Off,
            strike: TriState::Off,
            double_strike: TriState::Off,
            subscript: TriState::Off,
            superscript: TriState::Off,
            underline_style: None,
            text_color: None,
            highlight: None,
            align: Some(ParagraphAlign::Left),
            list_kind: None,
            line_spacing: None,
            format_painter: false,
            markup: MarkupView::Simple,
            track_session: false,
            track_file: false,
            hangul: false,
            paginated: true,
            zoom_mode: ZoomMode::default(),
            zoom_pct: 100,
            page_cur: 1,
            page_total: 1,
            words: 0,
            chars: 0,
            show_ruler: true,
            show_invisibles: false,
            compact_toolbar: true,
            dark_paper: false,
            lock_badge: None,
            disabled_commands: vec![],
            active_rail: None,
            legacy_ctrl_equals_subscript: false,
            status_notice: None,
            banner: None,
            unread_comments: 0,
            unread_revisions: 0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct CommandMeta {
    pub code: &'static str,
    pub group: &'static str,
    pub label: &'static str,
    pub short_label: &'static str,
    pub shortcut: &'static str,
    pub has_dropdown: bool,
    pub description: &'static str,
}

pub(super) const PRIMARY: &[Tab] = &[Tab::Home, Tab::Insert, Tab::Layout, Tab::Review, Tab::View];

pub(super) fn tab_label(tab: Tab, compact: bool) -> &'static str {
    match tab {
        Tab::Home => "Home",
        Tab::Insert => "Insert",
        Tab::Layout => "Layout",
        Tab::Review => "Review",
        Tab::View => "View",
        Tab::TableLayout if compact => "Table",
        Tab::TableDesign if compact => "Design",
        Tab::TableLayout => "Table Layout",
        Tab::TableDesign => "Table Design",
        Tab::Picture => "Picture",
        Tab::Object => "Object",
        Tab::HeaderFooter if compact => "H/F",
        Tab::HeaderFooter => "Header & Footer",
    }
}

// Generate both the ordered controls and an exhaustive lookup from the same rows.
macro_rules! catalog {
    ($($section:ident { $($cmd:ident: $code:literal, $group:literal, $label:literal, $short:literal, $key:literal, $split:literal, $desc:literal;)* })*) => {
        $(const $section: &[RibbonCommand] = &[$($cmd,)*];)*
        pub(super) const CATALOG: &[RibbonCommand] = &[$($($cmd,)*)*];
        pub fn command_meta(cmd: RibbonCommand, legacy_ctrl_equals: bool) -> CommandMeta {
            let mut meta = match cmd {
                SelectTab(tab) => CommandMeta { code: "Q02", group: "Tabs", label: tab_label(tab, false),
                    short_label: tab_label(tab, true), shortcut: "", has_dropdown: false,
                    description: "Select tab or double-click to pin or collapse" },
                $($($cmd => CommandMeta {code: $code, group: $group, label: $label, short_label: $short,
                    shortcut: $key, has_dropdown: $split, description: $desc },)*)*
            };
            if legacy_ctrl_equals {
                match cmd {
                    Subscript => meta.shortcut = "Ctrl+= / Alt+,",
                    ZoomIn => meta.shortcut = "Alt+=",
                    _ => {}
                }
            }
            meta
        }
    }
}

catalog! {
    CHROME {
        FileMenu: "Q01", "File", "File", "File", "", false, "Open the file menu";
        Title: "Q03", "File", "Document title", "Title", "", false, "Open files or right-click for path and properties";
        CopyPath: "Q03", "File", "Copy Path", "Path", "", false, "Copy the document path";
        Overflow: "Q07", "Ribbon", "More", "»", "", false, "Show hidden controls";
        CollapseToggle: "Q07", "Ribbon", "Collapse", "^", "", false, "Hide the ribbon";
        PinToggle: "Q07", "Ribbon", "Pin", "Pin", "", false, "Keep the ribbon open";
        CommandPalette: "Q08", "Ribbon", "Find Command", "Commands", "F9 / Ctrl+Shift+P", false, "Search commands by name or shortcut";
    }
    QUICK {
        OpenFile: "Q03", "File", "Open", "Open", "Ctrl+O", false, "Browse or search for a document";
        Save: "Q04", "File", "Save", "Save", "Ctrl+S", false, "Save the current document";
        Undo: "Q05", "History", "Undo", "<", "Ctrl+Z", false, "Undo the last edit";
        Redo: "Q05", "History", "Redo", ">", "Ctrl+Y / Ctrl+Shift+Z", false, "Repeat the undone edit";
        Print: "Q06", "Quick access", "Print", "Print", "Alt+Shift+P", false, "Print the current draft";
        TextViewer: "V08", "Quick access", "Text Viewer", "Text", "F6", false, "Switch to text mode";
        Help: "V09", "Quick access", "Help", "?", "F1", false, "Show controls and shortcuts";
    }
    FILE {
        NewDocument: "F01", "New", "New Document", "New", "", false, "Start a blank document";
        NewFromTemplate: "F01", "New", "From Template", "Template", "", false, "Create a document from a template";
        RecentFiles: "F02", "Open", "Recent Files", "Recent", "", false, "Reopen a recent document";
        BrowseFiles: "F02", "Open", "Browse", "Browse", "", false, "Explore folders";
        SearchFiles: "F02", "Open", "Search Files", "Search", "", false, "Find an indexed document";
        ParentFolder: "F02", "Open", "Parent Folder", "Up", "", false, "Go up one folder";
        SaveAs: "F03", "Save", "Save As", "Save As", "Ctrl+Shift+S", false, "Continue editing at a new path";
        SaveCopy: "F03", "Save", "Save a Copy", "Copy", "", false, "Write a copy and keep editing here";
        Reload: "F04", "Document", "Reload from Disk", "Reload", "F10", false, "Read the saved document again";
        Close: "F04", "Document", "Close", "Close", "", false, "Close the current document";
        Quit: "F04", "Document", "Quit", "Quit", "Ctrl+Q", false, "Exit the workspace";
        ExportPdf: "F05", "Output", "Export PDF", "PDF", "Ctrl+P", false, "Choose pages and markup to export";
        PrintPreview: "F06", "Output", "Print Preview", "Preview", "", false, "Preview the printed pages";
        ImportMarkdown: "F07", "Convert", "Import Markdown", "Import", "", false, "Create a document from Markdown";
        ExportMarkdown: "F07", "Convert", "Export Markdown", "MD", "", false, "Save the draft as Markdown";
        ExportRtf: "F07", "Convert", "Export RTF", "RTF", "", false, "Save the draft as rich text";
        Properties: "F08", "Info", "Document Properties", "Info", "", false, "View or edit title, author and keywords";
        Protection: "F09", "Info", "Protection", "Protect", "", false, "Choose editing restrictions";
        Unprotect: "F09", "Info", "Remove Protection", "Unlock", "", false, "Remove document restrictions";
        Inspect: "F10", "Info", "Inspect Document", "Inspect", "", false, "Check metadata, comments and revisions";
        Sanitize: "F10", "Info", "Clean Copy", "Clean", "", false, "Save a copy with selected private data removed";
        Fill: "F11", "Templates", "Fill Template", "Fill", "", false, "Supply values for template fields";
        Merge: "F11", "Templates", "Mail Merge", "Merge", "", false, "Preview and merge data records";
        Preferences: "F12", "Settings", "Preferences", "Settings", "", false, "Set theme, ruler and zoom shortcuts";
    }
    HOME {
        Paste: "H01", "Clipboard", "Paste", "Paste", "Ctrl+V", true, "Paste with source formatting";
        FontPicker: "H04", "Font", "Font Picker", "Font", "F5 / Ctrl+Shift+F", true, "Choose a font family";
        FontSize: "H05", "Font", "Font Size", "Size", "", true, "Set the size in points";
        Bold: "H06", "Font", "Bold", "B", "Ctrl+B", false, "Toggle bold";
        Italic: "H06", "Font", "Italic", "I", "Ctrl+I", false, "Toggle italic";
        Underline: "H06", "Font", "Underline", "U", "Ctrl+U", true, "Toggle underline or choose a pattern";
        Strikethrough: "H06", "Font", "Strikethrough", "S", "Ctrl+Shift+X / Alt+S", false, "Toggle a single strike";
        TextColor: "H09", "Color", "Text Color", "A", "Alt+K / Ctrl+Shift+C", true, "Apply or choose a text color";
        Highlight: "H09", "Color", "Highlight", "Mark", "Alt+H", true, "Apply or choose a highlight";
        AlignLeft: "H12", "Paragraph", "Align Left", "L", "Ctrl+L", false, "Align to the left margin";
        AlignCenter: "H12", "Paragraph", "Center", "C", "Ctrl+E", false, "Center the paragraph";
        AlignRight: "H12", "Paragraph", "Align Right", "R", "Ctrl+R", false, "Align to the right margin";
        Justify: "H12", "Paragraph", "Justify", "J", "Ctrl+J", false, "Align both edges";
        ListPicker: "H13", "Paragraph", "List", "List", "", true, "Choose list type and level";
        StylePicker: "H19", "Styles", "Style Picker", "Style", "F7", true, "Preview and apply styles";
        LineSpacing: "H16", "Paragraph", "Line Spacing", "Lines", "Alt+L", true, "Set space between lines";
        Find: "H21", "Editing", "Find", "Find", "Ctrl+F", false, "Search the document";
        Replace: "H21", "Editing", "Find & Replace", "Replace", "Ctrl+H", false, "Replace matching text";
        GoTo: "H21", "Editing", "Go To", "Go", "", false, "Jump to a page, section or bookmark";
        Cut: "H02", "Clipboard", "Cut", "Cut", "Ctrl+X", false, "Move the selection to the clipboard";
        Copy: "H02", "Clipboard", "Copy", "Copy", "Ctrl+C", false, "Copy the selection";
        FormatPainter: "H03", "Clipboard", "Format Painter", "Brush", "Alt+F", false, "Copy formatting to another range";
        PasteText: "H01", "Clipboard", "Paste Text", "Text", "Ctrl+Shift+V", false, "Paste without formatting";
        PasteMatchDestination: "H01", "Clipboard", "Match Destination", "Match", "", false, "Paste using the current style";
        EastAsianFont: "H04", "Font", "East Asian Font", "EA", "", true, "Choose a font for East Asian text";
        GrowFont: "H05", "Font", "Grow Font", "A+", "Ctrl+] / F4", false, "Increase size by one point";
        ShrinkFont: "H05", "Font", "Shrink Font", "A-", "Ctrl+[ / F3", false, "Decrease size by one point";
        UnderlineStyle: "H07", "Font", "Underline Style", "U style", "", true, "Pick an underline pattern";
        DoubleStrike: "H07", "Font", "Double Strike", "SS", "", false, "Toggle two strike lines";
        Subscript: "H08", "Font", "Subscript", "x₂", "Alt+,", false, "Lower text below the baseline";
        Superscript: "H08", "Font", "Superscript", "x²", "Alt+. / Ctrl+Shift+=", false, "Raise text above the baseline";
        ClearHighlight: "H09", "Color", "Clear Highlight", "Clear", "", false, "Remove highlighting";
        TextShading: "H09", "Color", "Text Shading", "Shade", "", true, "Choose a text background";
        LetterSpacing: "H10", "Font", "Letter Spacing", "Spacing", "", false, "Adjust space between letters";
        AllCaps: "H10", "Font", "All Caps", "ABC", "", false, "Show uppercase letters";
        SmallCaps: "H10", "Font", "Small Caps", "Caps", "", false, "Show lowercase letters as small capitals";
        ChangeCase: "H10", "Font", "Change Case", "Aa", "", false, "Convert the selected text";
        ClearFormatting: "H11", "Font", "Clear Formatting", "Reset", "Ctrl+Space", false, "Reset character formatting";
        Bullets: "H13", "Lists", "Bullets", "•", "Alt+U", false, "Toggle a bulleted list";
        Numbering: "H13", "Lists", "Numbering", "1.", "Alt+1", false, "Toggle a numbered list";
        ListLevel: "H13", "Lists", "List Level", "Level", "", false, "Change nesting level";
        RestartList: "H14", "Lists", "Restart Numbering", "Restart", "", false, "Choose a new starting number";
        ContinueList: "H14", "Lists", "Continue Numbering", "Continue", "", false, "Resume the previous list";
        Outdent: "H15", "Paragraph", "Outdent", "<", "Alt+[", false, "Decrease paragraph indent";
        Indent: "H15", "Paragraph", "Indent", ">", "Alt+]", false, "Increase paragraph indent";
        FirstLine: "H15", "Paragraph", "First Line", "First", "", false, "Set the first line indent";
        ParagraphSpacing: "H16", "Paragraph", "Paragraph Spacing", "Space", "", false, "Set space before and after";
        ParagraphBox: "H17", "Paragraph", "Paragraph Box / Tabs", "Box", "Alt+B", false, "Edit borders, shading and tabs";
        ParagraphBorders: "H17", "Paragraph", "Paragraph Borders", "Border", "", false, "Choose sides and line style";
        ParagraphShading: "H17", "Paragraph", "Paragraph Shading", "Fill", "", false, "Choose paragraph fill";
        Tabs: "H17", "Paragraph", "Tabs", "Tabs", "", false, "Set tab stops and leaders";
        ShowInvisibles: "V07", "Paragraph", "Show Invisibles", "¶", "F8", false, "Show spaces, tabs and paragraph marks";
        Sort: "H18", "Paragraph", "Sort", "A-Z", "", false, "Reorder paragraphs";
        NewStyle: "H20", "Styles", "New Style", "New", "", false, "Create a style from the selection";
        UpsertStyle: "H20", "Styles", "Edit Style", "Edit", "", false, "Create or update a style definition";
        Defaults: "H20", "Styles", "Document Defaults", "Defaults", "", false, "Set default font and spacing";
        SelectAll: "H22", "Editing", "Select All", "All", "Ctrl+A", false, "Select the current story";
        SelectObject: "H22", "Editing", "Select Object", "Object", "", false, "Choose an object in the document";
    }
    INSERT {
        PageBreak: "I01", "Pages", "Page Break", "Break", "Ctrl+Enter / Alt+P", false, "Toggle a break before this paragraph";
        InsertTable: "I02", "Tables", "Table", "Table", "Alt+T", true, "Choose rows and columns";
        InsertImage: "I03", "Pictures", "Image", "Image", "Alt+I", false, "Place an image after the paragraph";
        InlineImage: "I03", "Pictures", "Inline Image", "Inline", "", false, "Place an image at the cursor";
        InsertTextbox: "I05", "Objects", "Textbox", "Box", "", false, "Insert an anchored text box";
        InsertChart: "I05", "Objects", "Chart", "Chart", "", false, "Create a chart";
        InsertEquation: "I06", "Objects", "Equation", "Math", "Alt+Q", false, "Insert a mathematical expression";
        Symbol: "I06", "Objects", "Symbol", "Symbol", "", false, "Choose a character";
        Hyperlink: "I07", "Links", "Hyperlink", "Link", "Ctrl+K", false, "Link text to a location";
        AddBookmark: "I08", "Links", "Bookmark", "Mark", "", false, "Name the current position";
        InsertField: "I09", "Fields", "Field", "Field", "", false, "Insert a field";
        HeaderFooter: "I10", "Stories", "Header / Footer", "H/F", "Alt+E", false, "Choose a section and story";
        PageNumber: "I10", "Stories", "Page Number", "Page", "", true, "Insert a page number";
        Footnote: "I11", "Notes", "Footnote", "Foot", "Alt+N", false, "Add a note at the foot of the page";
        Endnote: "I11", "Notes", "Endnote", "End", "", false, "Add a note at the end";
        Notes: "I11", "Notes", "Notes", "Notes", "Alt+Shift+N", false, "Browse footnotes and endnotes";
        InsertToc: "I12", "References", "Contents", "TOC", "", false, "Create a table of contents";
        UpdateToc: "I12", "References", "Update Contents", "Update", "", false, "Refresh headings and page numbers";
        Caption: "I13", "References", "Caption", "Caption", "", false, "Label a figure or table";
        InsertSdt: "I15", "Forms", "Insert Control", "Control", "", false, "Choose a content control";
        NextControl: "I15", "Forms", "Next Control", "Next", "Tab", false, "Move to the next control";
        SetSdtValue: "I15", "Forms", "Content Controls", "Value", "Alt+4", false, "Set the selected control value";
        SaveSnippet: "I16", "Reuse", "Save Snippet", "Save", "", false, "Store the selection for reuse";
        InsertSnippet: "I16", "Reuse", "Insert Snippet", "Snippet", "", false, "Insert a saved passage";
        CoverPage: "I01", "Pages", "Cover Page", "Cover", "", false, "Choose a cover design";
        BlankPage: "I01", "Pages", "Blank Page", "Blank", "", false, "Insert an empty page";
        TextToTable: "I02", "Tables", "Text to Table", "Convert", "", false, "Convert delimited text to a table";
        PasteImage: "I04", "Pictures", "Paste Image", "Paste", "", false, "Insert a picture from the clipboard";
        RemoveLink: "I07", "Links", "Remove Link", "Unlink", "", false, "Keep the text and remove its link";
        GoToBookmark: "I08", "Links", "Go to Bookmark", "Jump", "", false, "Jump to a named range";
        DeleteBookmark: "I08", "Links", "Delete Bookmark", "Delete", "", false, "Remove a bookmark";
        CrossReference: "I08", "Links", "Cross-reference", "Ref", "", false, "Refer to a bookmark";
        DateTime: "I09", "Fields", "Date and Time", "Date", "", false, "Insert a date or time";
        RefreshFields: "I09", "Fields", "Refresh Fields", "Refresh", "", false, "Update cached field results";
        Header: "I10", "Stories", "Header", "Header", "", false, "Edit the page header";
        Footer: "I10", "Stories", "Footer", "Footer", "", false, "Edit the page footer";
        EditNote: "I11", "Notes", "Edit Note", "Edit", "", false, "Edit the selected note";
        DeleteNote: "I11", "Notes", "Delete Note", "Delete", "", false, "Delete a note and its reference";
        ReturnToReference: "I11", "Notes", "Return to Reference", "Return", "", false, "Jump back to the note anchor";
    }
    LAYOUT {
        PageSetup: "L01", "Page", "Page Setup", "Setup", "Alt+G", false, "Edit section and page settings";
        Margins: "L01", "Page", "Margins", "Margins", "", true, "Choose margins and gutter";
        PaperSize: "L02", "Page", "Paper Size", "Size", "", true, "Choose paper dimensions";
        Orientation: "L02", "Page", "Orientation", "Orient", "", true, "Choose portrait or landscape";
        Columns: "L03", "Page", "Columns", "Cols", "", true, "Arrange text in columns";
        InsertSection: "L04", "Section", "Section Break", "Break", "", true, "Choose a section break";
        DeleteSection: "L04", "Section", "Delete Break", "Delete", "", false, "Remove a section break";
        LineNumbers: "L05", "Section", "Line Numbers", "Lines", "", false, "Set line numbering";
        VerticalAlign: "L05", "Section", "Vertical Align", "Align", "", false, "Align text on the page";
        PageDecorations: "L06", "Design", "Page Decorations", "Decor", "", false, "Edit page background and borders";
        PageBorders: "L06", "Design", "Page Borders", "Border", "", false, "Choose border sides and weight";
        PageColor: "L06", "Design", "Page Color", "Color", "", true, "Set the document background";
        Watermark: "L07", "Design", "Watermark", "Mark", "Alt+2", false, "Add or remove a watermark";
        ParagraphFlow: "L08", "Paragraph", "Paragraph Flow", "Flow", "", false, "Set pagination and keep options";
        Indents: "L09", "Paragraph", "Indents", "Indent", "", false, "Set paragraph indents";
        DocumentDesign: "L10", "Design", "Document Design", "Design", "", false, "Choose document styles";
        ObjectPosition: "L11", "Arrange", "Position", "Pos", "", false, "Set object position";
        WrapText: "L11", "Arrange", "Wrap Text", "Wrap", "", false, "Choose how text flows around the object";
        BringForward: "L11", "Arrange", "Bring Forward", "Front", "", false, "Move ahead one layer";
        SendBackward: "L11", "Arrange", "Send Backward", "Back", "", false, "Move back one layer";
        AlignObjects: "L11", "Arrange", "Align Objects", "Align", "", false, "Align selected objects";
        GroupObjects: "L11", "Arrange", "Group Objects", "Group", "", false, "Combine selected objects";
    }
    REVIEW {
        Comments: "R01", "Comments", "Comments", "Notes", "Alt+C", false, "Open the comments drawer";
        AddComment: "R01", "Comments", "Add Comment", "+C", "Alt+Shift+C", false, "Comment on the selection or paragraph";
        TrackChanges: "R04", "Tracking", "Track Changes", "TRK", "Ctrl+Shift+E", false, "Track changes for this session";
        TrackFile: "R04", "Tracking", "File Tracking", "File TRK", "", false, "Change tracking in the document";
        MarkupMenu: "R05", "Tracking", "Markup", "Markup", "Alt+M", true, "Choose which changes to display";
        Revisions: "R06", "Revisions", "Revisions", "Rev", "Alt+R", false, "Browse changes";
        PreviousRevision: "R06", "Revisions", "Previous Revision", "Prev", "", false, "Visit the previous change";
        NextRevision: "R06", "Revisions", "Next Revision", "Next", "", false, "Visit the next change";
        Accept: "R07", "Revisions", "Accept", "Accept", "Alt+Shift+A", true, "Keep the selected change";
        Reject: "R07", "Revisions", "Reject", "Reject", "Alt+Shift+R", true, "Undo the selected change";
        AcceptNext: "R07", "Revisions", "Accept and Next", "Keep >", "", false, "Keep and move to the next change";
        RejectNext: "R07", "Revisions", "Reject and Next", "Undo >", "", false, "Reject and move to the next change";
        AcceptAll: "R08", "Revisions", "Accept All", "Keep all", "Alt+Shift+Y", false, "Keep all changes in the document";
        RejectAll: "R08", "Revisions", "Reject All", "Undo all", "Alt+Shift+X", false, "Reject all changes in the document";
        Compare: "R09", "Compare", "Compare", "Diff", "", false, "Compare two documents";
        Combine: "R09", "Compare", "Combine", "Merge", "", false, "Combine reviewed copies";
        RestrictEditing: "R12", "Protection", "Restrict Editing", "Protect", "", false, "Manage editing permissions";
        ReplyComment: "R02", "Comments", "Reply", "Reply", "", false, "Respond to a comment";
        EditComment: "R02", "Comments", "Edit Comment", "Edit", "", false, "Revise the selected comment";
        ResolveComment: "R02", "Comments", "Resolve", "Done", "", false, "Mark this thread resolved";
        ReopenComment: "R02", "Comments", "Reopen", "Reopen", "", false, "Reopen this thread";
        DeleteComment: "R02", "Comments", "Delete Comment", "Delete", "", false, "Remove the selected comment";
        PreviousComment: "R03", "Comments", "Previous Comment", "Prev", "", false, "Jump to the previous thread";
        NextComment: "R03", "Comments", "Next Comment", "Next", "", false, "Jump to the next thread";
        ShowResolved: "R03", "Comments", "Show Resolved", "Resolved", "", false, "Include resolved threads";
        SimpleMarkup: "R05", "Tracking", "Simple Markup", "Simple", "", false, "Show change bars";
        AllMarkup: "R05", "Tracking", "All Markup", "All", "", false, "Show insertions and deletions";
        NoMarkup: "R05", "Tracking", "No Markup", "Final", "", false, "Show the final text";
        OriginalMarkup: "R05", "Tracking", "Original", "Original", "", false, "Show the text before changes";
        FilterRevisions: "R06", "Revisions", "Filter Revisions", "Filter", "", false, "Filter by author or change type";
    }
    VIEW {
        ToggleView: "V01", "View", "Print View", "View", "Alt+V", false, "Switch between page and web views";
        ViewPaginated: "V01", "View", "Page", "Page", "", false, "Show printed pages";
        ViewContinuous: "V01", "View", "Web", "Web", "", false, "Show a continuous document";
        PageJump: "V02", "Pages", "Go to Page", "Page", "", false, "Enter a page number";
        PageList: "V02", "Pages", "Page List", "Pages", "", false, "Pick a page";
        PreviousPage: "V02", "Pages", "Previous Page", "Prev", "", false, "Go back one page";
        NextPage: "V02", "Pages", "Next Page", "Next", "", false, "Advance one page";
        Stats: "V03", "Statistics", "Stats", "Stats", "Ctrl+Shift+G / Alt+W", false, "Compare selection and document counts";
        HangulToggle: "V04", "Input", "Hangul 2-beolsik", "한", "F2 / Shift+Space", false, "Switch between Korean and English";
        ZoomOut: "V05", "Zoom", "Zoom Out", "-", "Ctrl+- / Alt+-", false, "Zoom out one step";
        ZoomMenu: "V05", "Zoom", "Zoom", "Zoom", "", true, "Choose a percentage";
        ZoomIn: "V05", "Zoom", "Zoom In", "+", "Ctrl+= / Alt+=", false, "Zoom in one step";
        ZoomReset: "V05", "Zoom", "Zoom 100%", "100%", "Ctrl+0 / Alt+0", false, "Restore actual size";
        FitWidth: "V06", "Zoom", "Fit Width", "Width", "", false, "Fit the page width";
        FitPage: "V06", "Zoom", "Fit Page", "Page", "", false, "Show one whole page";
        RepeatFit: "V06", "Zoom", "Fit", "Fit", "", false, "Repeat the last fit";
        ShowRuler: "V07", "Show", "Ruler", "Ruler", "", false, "Toggle the ruler";
        RulerUnit: "V07", "Show", "Units", "Unit", "", false, "Choose centimeters or inches";
        MiniBar: "V07", "Show", "Mini Bar", "Mini", "", false, "Toggle selection tools";
        CompactToolbar: "V07", "Show", "Compact Toolbar", "Compact", "", false, "Switch between compact toolbar and full ribbon";
        DarkPaper: "V08", "Display", "Dark Paper", "Dark", "Alt+D", false, "Toggle dark paper";
        Theme: "V08", "Display", "Theme", "Theme", "", true, "Choose an application theme";
        KeyTips: "V09", "Help", "KeyTips", "Tips", "F12", false, "Navigate the ribbon by keyboard";
        Files: "V10", "Drawers", "Files", "Files", "Ctrl+O", false, "Browse files";
        Outline: "V10", "Drawers", "Outline", "Outline", "Alt+O", false, "Navigate by heading";
        Bookmarks: "V11", "Drawers", "Bookmarks", "Marks", "", false, "Browse named positions";
        DrawerWidth: "V12", "Drawers", "Drawer Width", "Width", "", false, "Adjust the docked drawer";
        DrawerClose: "V12", "Drawers", "Close Drawer", "Close", "Esc", false, "Hide the drawer";
        FocusMode: "V13", "Display", "Focus Mode", "Focus", "", false, "Hide editing tools";
        ReadMode: "V13", "Display", "Read Mode", "Read", "", false, "Pause editing";
        CollapseHeading: "V14", "Outline", "Collapse Heading", "Fold", "", false, "Fold the heading contents";
        MoveHeading: "V14", "Outline", "Move Heading", "Move", "", false, "Move a section with its heading";
        ScrollVertical: "V15", "Scroll", "Scroll Vertically", "Up/Down", "PgUp / PgDn", false, "Move by a viewport";
        ScrollHorizontal: "V15", "Scroll", "Scroll Horizontally", "Side", "Alt+Left / Right", false, "Move across the page";
        ScrollHome: "V15", "Scroll", "Scroll Home", "Home", "Ctrl+Home", false, "Return to the origin";
    }
    TABLE_LAYOUT {
        SelectCell: "T01", "Selection", "Select Cell", "Select", "Alt+T", false, "Select a cell or expand selection";
        RowAbove: "T02", "Insert", "Insert Above", "Above", "", false, "Insert a row above";
        RowBelow: "T02", "Insert", "Insert Below", "Below", "Alt+T R", false, "Insert a row below";
        ColumnLeft: "T02", "Insert", "Insert Left", "Left", "", false, "Insert a column to the left";
        ColumnRight: "T02", "Insert", "Insert Right", "Right", "Alt+T C", false, "Insert a column to the right";
        DeleteRow: "T03", "Delete", "Delete Row", "Delete", "Alt+T D", true, "Delete selected rows";
        MergeCells: "T04", "Cells", "Merge Cells", "Merge", "Alt+T M", false, "Merge a rectangular selection";
        SplitCells: "T04", "Cells", "Split Cells", "Split", "Alt+T P", false, "Restore merged cells";
        ColumnWidth: "T05", "Size", "Column Width", "Width", "", false, "Set column width";
        RowHeight: "T05", "Size", "Row Height", "Height", "", false, "Set row height and sizing mode";
        DistributeRows: "T05", "Size", "Distribute Rows", "Rows", "", false, "Make row heights equal";
        DistributeColumns: "T05", "Size", "Distribute Columns", "Cols", "", false, "Make columns equally wide";
        AutoFitContents: "T06", "Table", "AutoFit Contents", "Fit", "", false, "Fit columns to their contents";
        AutoFitWindow: "T06", "Table", "Fit Window", "Window", "", false, "Fit the table to the text area";
        FixedWidth: "T06", "Table", "Fixed Width", "Fixed", "", false, "Use fixed column widths";
        TableProperties: "T06", "Table", "Table Properties", "Props", "", false, "Set width, alignment and indent";
        RepeatHeader: "T07", "Rows", "Repeat Header", "Repeat", "", false, "Repeat heading rows on each page";
        AllowRowSplit: "T07", "Rows", "Allow Row Split", "Split", "", false, "Let a row span pages";
        CellAlign: "T08", "Cells", "Cell Alignment", "Align", "Alt+T V", false, "Align text within cells";
        CellDirection: "T08", "Cells", "Cell Direction", "Dir", "", false, "Set cell text direction";
        CellMargins: "T08", "Cells", "Cell Margins", "Margins", "", false, "Adjust cell padding";
        CellNoWrap: "T08", "Cells", "No Wrap", "Wrap", "", false, "Keep cell text on one line";
        TableToText: "T11", "Data", "Table to Text", "Text", "", false, "Convert cells to delimited text";
        SortTable: "T11", "Data", "Sort Table", "Sort", "", false, "Order rows by column";
        SelectRow: "T01", "Selection", "Select Row", "Row", "", false, "Select the current row";
        SelectColumn: "T01", "Selection", "Select Column", "Column", "", false, "Select the current column";
        SelectTable: "T01", "Selection", "Select Table", "Table", "", false, "Select the entire table";
        Gridlines: "T01", "Selection", "Gridlines", "Grid", "", false, "Toggle nonprinting gridlines";
        DeleteColumn: "T03", "Delete", "Delete Column", "Column", "Alt+T X", false, "Delete selected columns";
        DeleteTable: "T03", "Delete", "Delete Table", "Table", "", false, "Remove the table";
    }
    TABLE_DESIGN {
        TableStyle: "T09", "Style", "Table Style", "Style", "", false, "Choose a table style";
        FirstRow: "T09", "Style", "First Row", "Top", "", false, "Emphasize the top row";
        LastRow: "T09", "Style", "Last Row", "Bottom", "", false, "Emphasize the bottom row";
        FirstColumn: "T09", "Style", "First Column", "Left", "", false, "Emphasize the left column";
        LastColumn: "T09", "Style", "Last Column", "Right", "", false, "Emphasize the right column";
        BandedRows: "T09", "Style", "Banded Rows", "Rows", "", false, "Alternate row shading";
        BandedColumns: "T09", "Style", "Banded Columns", "Cols", "", false, "Alternate column shading";
        CellFill: "T10", "Borders", "Cell Fill", "Fill", "Alt+T H", false, "Choose cell shading";
        CellBorders: "T10", "Borders", "Cell Borders", "Borders", "", false, "Apply borders to selected cells";
        BorderPen: "T10", "Borders", "Border Pen", "Pen", "", false, "Draw table borders";
        BorderEraser: "T10", "Borders", "Eraser", "Erase", "", false, "Remove table borders";
    }
    PICTURE {
        ImageSize: "P01", "Size", "Image Size", "Size", "Ctrl+Left / Right", false, "Set picture dimensions";
        LockAspect: "P01", "Size", "Lock Aspect", "Lock", "", false, "Preserve picture proportions";
        ResetImageSize: "P01", "Size", "Reset Size", "Reset", "", false, "Restore original dimensions";
        ReplaceImage: "P02", "Picture", "Replace Image", "Replace", "", false, "Choose another image and description";
        DeleteImage: "P04", "Picture", "Delete Image", "Delete", "Delete / Backspace", false, "Remove the selected picture";
    }
    OBJECT {
        UpdateChart: "O01", "Chart", "Update Chart", "Data", "", false, "Edit chart data";
        ChartTitle: "O01", "Chart", "Chart Title", "Title", "", false, "Edit the chart title";
        ChartSource: "O01", "Chart", "Chart Source", "Source", "", false, "Inspect the chart source";
        EditTextbox: "O03", "Textbox", "Edit Textbox", "Textbox", "", false, "Edit text inside the box";
        EditEquation: "O04", "Equation", "Edit Equation", "Math", "", false, "Edit the equation source";
        DeleteTextbox: "O05", "Delete", "Delete Textbox", "Del box", "Delete", false, "Remove the selected text box";
        DeleteEquation: "O05", "Delete", "Delete Equation", "Del math", "Delete", false, "Remove the selected equation";
        DeleteChart: "O05", "Delete", "Delete Chart", "Del chart", "Delete", false, "Remove the selected chart";
        DeleteObject: "O05", "Delete", "Delete Object", "Delete", "Delete", false, "Remove the selected object";
    }
    STORY {
        SwitchStory: "S01", "Navigate", "Header / Footer", "Switch", "Alt+E", false, "Switch between header and footer";
        PreviousSection: "S01", "Navigate", "Previous Section", "Prev", "", false, "Edit the previous section";
        NextSection: "S01", "Navigate", "Next Section", "Next", "", false, "Edit the next section";
        DefaultSlot: "S02", "Pages", "Default", "Default", "", false, "Edit default pages";
        FirstSlot: "S02", "Pages", "First Page", "First", "", false, "Edit the first page";
        EvenSlot: "S02", "Pages", "Even Pages", "Even", "", false, "Edit even pages";
        DifferentFirst: "S02", "Pages", "Different First", "Diff 1", "", false, "Use a separate first page";
        DifferentEven: "S02", "Pages", "Different Even", "Diff 2", "", false, "Separate odd and even pages";
        LinkPrevious: "S03", "Inheritance", "Link Previous", "Link", "", false, "Inherit the previous section";
        UnlinkPrevious: "S03", "Inheritance", "Unlink", "Unlink", "", false, "Edit independently";
        RemoveStory: "S03", "Inheritance", "Remove", "Remove", "", false, "Clear this header or footer";
        PageCount: "S04", "Fields", "Page Count", "Count", "", false, "Insert the total number of pages";
        PageNumberFormat: "S04", "Fields", "Number Format", "Format", "", false, "Set numbering format and start";
        StoryDate: "S05", "Insert", "Date", "Date", "", false, "Insert the date";
        StoryProperty: "S05", "Insert", "Property", "Prop", "", false, "Insert a document property";
        StoryImage: "S05", "Insert", "Image", "Image", "", false, "Insert a picture in this story";
        StoryTable: "S05", "Insert", "Table", "Table", "", false, "Insert a table in this story";
        StoryPosition: "S05", "Insert", "Position", "Pos", "", false, "Adjust distance from the page edge";
        CloseStory: "S06", "Navigate", "Close", "Close", "Esc", false, "Return to the document body";
    }
}

fn primary_commands(tab: Tab) -> &'static [RibbonCommand] {
    match tab {
        Tab::Home => HOME,
        Tab::Insert => INSERT,
        Tab::Layout => LAYOUT,
        Tab::Review => REVIEW,
        Tab::View => VIEW,
        Tab::TableLayout => TABLE_LAYOUT,
        Tab::TableDesign => TABLE_DESIGN,
        Tab::Picture => PICTURE,
        Tab::Object => OBJECT,
        Tab::HeaderFooter => STORY,
    }
}

pub(super) fn tab_commands(tab: Tab) -> impl Iterator<Item = RibbonCommand> {
    let shared = match tab {
        Tab::Insert => &["I16"][..],
        Tab::Layout => &["L09"],
        Tab::Review => &["R10"],
        Tab::View => &["V04", "V07", "V08", "V09", "V10", "V11"],
        Tab::Picture => &["P04"],
        Tab::HeaderFooter => &["S04"],
        _ => &[],
    };
    let main = primary_commands(tab);
    main.iter()
        .chain(
            shared
                .iter()
                .flat_map(|code| aliases(code))
                .filter(|c| !main.contains(c)),
        )
        .copied()
}

impl RibbonSnapshot {
    pub(super) fn context(&self) -> FocusContext {
        if self.focus_context == FocusContext::Body && self.in_table {
            FocusContext::Table
        } else {
            self.focus_context
        }
    }

    pub fn disabled_reason(&self, cmd: RibbonCommand) -> Option<&str> {
        if let Some((_, reason)) = self.disabled_commands.iter().find(|(c, _)| *c == cmd) {
            return Some(reason);
        }
        match cmd {
            Undo if !self.can_undo => Some("Nothing to undo"),
            Redo if !self.can_redo => Some("Nothing to redo"),
            CopyPath | Reload if self.untitled => Some("Save the document first"),
            Print if self.printing => Some("Printing in progress"),
            Copy | Cut | ChangeCase | SaveSnippet | TextToTable if !self.has_selection => {
                Some("Select content first")
            }
            GrowFont if self.font_size_half_pt >= 144 => Some("Maximum font size"),
            ShrinkFont if self.font_size_half_pt <= 16 => Some("Minimum font size"),
            ZoomOut if self.zoom_pct <= 50 => Some("Minimum zoom"),
            ZoomIn if self.zoom_pct >= 200 => Some("Maximum zoom"),
            PreviousPage if self.page_cur <= 1 => Some("First page"),
            NextPage if self.page_cur >= self.page_total => Some("Last page"),
            DrawerClose | DrawerWidth if self.active_rail.is_none() => Some("Open a drawer first"),
            RestartList | ContinueList
                if matches!(self.list_kind, None | Some(ListKind::Bullet)) =>
            {
                Some("Select a numbered list")
            }
            UpdateChart | ChartTitle | ChartSource | DeleteChart
                if self.context() != FocusContext::Chart =>
            {
                Some("Select a chart")
            }
            EditTextbox | DeleteTextbox if self.context() != FocusContext::Textbox => {
                Some("Select a text box")
            }
            EditEquation | DeleteEquation if self.context() != FocusContext::Equation => {
                Some("Select an equation")
            }
            _ => None,
        }
    }

    pub(super) fn checked(&self, cmd: RibbonCommand) -> TriState {
        let on = match cmd {
            Bold => return self.bold,
            Italic => return self.italic,
            Underline => return self.underline,
            Strikethrough => return self.strike,
            DoubleStrike => return self.double_strike,
            Subscript => return self.subscript,
            Superscript => return self.superscript,
            Save => self.dirty,
            FormatPainter => self.format_painter,
            AlignLeft => self.align == Some(ParagraphAlign::Left),
            AlignRight => self.align == Some(ParagraphAlign::Right),
            AlignCenter => self.align == Some(ParagraphAlign::Center),
            Justify => self.align == Some(ParagraphAlign::Justify),
            Bullets => self.list_kind == Some(ListKind::Bullet),
            Numbering => self.list_kind.is_some() && self.list_kind != Some(ListKind::Bullet),
            ListPicker => self.list_kind.is_some(),
            TrackChanges => self.track_session,
            TrackFile => self.track_file,
            SimpleMarkup => self.markup == MarkupView::Simple,
            AllMarkup => self.markup == MarkupView::All,
            NoMarkup => self.markup == MarkupView::NoMarkup,
            OriginalMarkup => self.markup == MarkupView::Original,
            HangulToggle => self.hangul,
            ShowResolved => self.show_resolved,
            FocusMode => self.focus_mode,
            ViewPaginated | ToggleView => self.paginated,
            ViewContinuous => !self.paginated,
            ShowRuler => self.show_ruler,
            ShowInvisibles => self.show_invisibles,
            CompactToolbar => self.compact_toolbar,
            DarkPaper => self.dark_paper,
            FitWidth => self.zoom_mode == ZoomMode::FitWidth,
            FitPage => self.zoom_mode == ZoomMode::FitPage,
            Protection | RestrictEditing => self.lock_badge.is_some(),
            Files | OpenFile => self.active_rail == Some(RailItem::Files),
            Outline => self.active_rail == Some(RailItem::Outline),
            Comments => self.active_rail == Some(RailItem::Comments),
            Revisions => self.active_rail == Some(RailItem::Revisions),
            Notes => self.active_rail == Some(RailItem::Notes),
            Bookmarks => self.active_rail == Some(RailItem::Bookmarks),
            Stats => self.active_rail == Some(RailItem::Stats),
            _ => false,
        };
        if on {
            TriState::On
        } else {
            TriState::Off
        }
    }

    pub(super) fn meta(&self, cmd: RibbonCommand) -> CommandMeta {
        command_meta(cmd, self.legacy_ctrl_equals_subscript)
    }

    pub(super) fn entry(&self, command: RibbonCommand) -> OverflowEntry {
        let m = self.meta(command);
        OverflowEntry {
            command,
            label: m.label.into(),
            shortcut: (!m.shortcut.is_empty()).then(|| m.shortcut.into()),
            enabled: self.disabled_reason(command).is_none(),
            active: self.checked(command) == TriState::On,
            has_dropdown: m.has_dropdown,
            group: m.group,
        }
    }

    pub fn tooltip(&self, cmd: RibbonCommand) -> String {
        if let Some(reason) = self.disabled_reason(cmd) {
            return reason.into();
        }
        let m = self.meta(cmd);
        let value = match cmd {
            TextColor => self.text_color.as_deref(),
            Highlight => self.highlight.as_deref(),
            Underline | UnderlineStyle => self.underline_style.as_deref(),
            LineSpacing => self.line_spacing.as_deref(),
            FontPicker => Some(self.font_name.as_str()),
            StylePicker => Some(self.active_style.as_str()),
            Title if self.dirty => return "Unsaved changes".into(),
            _ => None,
        };
        [m.label, m.shortcut, value.unwrap_or(""), m.description]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

pub fn title_menu_entries(snap: &RibbonSnapshot) -> Vec<OverflowEntry> {
    vec![snap.entry(CopyPath), snap.entry(Properties)]
}

pub fn file_menu_entries(snap: &RibbonSnapshot) -> Vec<OverflowEntry> {
    let mut entries = Vec::new();
    for &cmd in FILE {
        let item = snap.entry(cmd);
        if let Some(extra) = match cmd {
            RecentFiles => Some(OpenFile),
            SaveAs => Some(Save),
            ImportMarkdown => Some(Print),
            _ => None,
        } {
            let mut entry = snap.entry(extra);
            entry.group = if extra == Print { "Output" } else { item.group };
            entries.push(entry);
        }
        entries.push(item);
    }
    entries
}

#[derive(Debug, Clone)]
pub struct RibbonState {
    pub active_tab: Tab,
    pub last_normal_tab: Tab,
    pub last_table_tab: Tab,
    pub expanded: bool,
    pub pinned: bool,
    pub transient_open: bool,
    pub keytips: Option<KeyTipState>,
    pub overflow: Vec<OverflowEntry>,
}

impl Default for RibbonState {
    fn default() -> Self {
        Self {
            active_tab: Tab::Home,
            last_normal_tab: Tab::Home,
            last_table_tab: Tab::TableLayout,
            expanded: true,
            pinned: true,
            transient_open: false,
            keytips: None,
            overflow: vec![],
        }
    }
}

impl RibbonState {
    pub fn select_tab(&mut self, tab: Tab) {
        self.active_tab = tab;
        if PRIMARY.contains(&tab) {
            self.last_normal_tab = tab;
        }
        if FocusContext::Table.tabs().contains(&tab) {
            self.last_table_tab = tab;
        }
        self.expanded = true;
        self.transient_open = !self.pinned;
    }
    pub fn set_pinned(&mut self, pinned: bool) {
        self.pinned = pinned;
        self.expanded = pinned;
        self.transient_open = false;
    }
    pub fn double_click_tab(&mut self, tab: Tab) {
        self.select_tab(tab);
        self.set_pinned(!self.pinned);
    }
    pub fn close_transient(&mut self) {
        if self.transient_open {
            self.set_pinned(false)
        }
    }
    pub fn sync_focus_context(&mut self, ctx: FocusContext, explicit_click: bool) {
        if !PRIMARY.contains(&self.active_tab) && !ctx.tabs().contains(&self.active_tab) {
            self.active_tab = self.last_normal_tab;
            self.close_transient();
        }
        if explicit_click {
            if ctx == FocusContext::Table {
                self.select_tab(self.last_table_tab)
            } else if let Some(&tab) = ctx.tabs().first() {
                self.select_tab(tab)
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyTipOutcome {
    Active,
    Execute(RibbonCommand),
    OpenFileMenu,
    OpenOverflow,
    Closed,
}

#[derive(Clone, Debug)]
pub struct KeyTipState {
    pub focused: RibbonCommand,
    pub prefix: String,
    choices: Vec<RibbonCommand>,
}

impl KeyTipState {
    pub(super) fn choices(&self) -> &[RibbonCommand] {
        &self.choices
    }
}

// Additional rows that point at controls shared with other tabs.
fn aliases(code: &str) -> &'static [RibbonCommand] {
    match code {
        "Q06" => &[TextViewer, Help],
        "F02" => &[OpenFile],
        "F03" => &[Save],
        "F06" => &[Print],
        "H18" => &[ShowInvisibles],
        "I16" => &[AddComment],
        "L09" => &[ParagraphSpacing, Tabs],
        "R10" => &[Stats],
        "V04" => &[MarkupMenu, TrackChanges],
        "V07" => &[ShowInvisibles],
        "V08" => &[TextViewer],
        "V09" => &[Help, CommandPalette],
        "V10" => &[Comments, Revisions],
        "V11" => &[Notes, Stats],
        "P04" => &[ObjectPosition, WrapText, Caption],
        "S04" => &[PageNumber],
        _ => &[],
    }
}

impl RibbonState {
    /// Route F12 and subsequent keys here while KeyTips are active.
    pub fn handle_keytip(&mut self, key: KeyEvent, snap: &RibbonSnapshot) -> KeyTipOutcome {
        use KeyTipOutcome::*;
        if !is_actionable_key(key) {
            return if self.keytips.is_some() {
                Active
            } else {
                Closed
            };
        }
        let Some(mut tips) = self.keytips.take() else {
            if key.code != KeyCode::F(12) {
                return Closed;
            }
            self.keytips = Some(KeyTipState {
                focused: SelectTab(self.active_tab),
                prefix: String::new(),
                choices: vec![],
            });
            return Active;
        };
        let tabs = PRIMARY
            .iter()
            .chain(snap.context().tabs())
            .copied()
            .map(SelectTab);
        let mut execute = None;
        match key.code {
            KeyCode::F(12) => return Closed,
            KeyCode::Esc if tips.prefix.is_empty() => return Closed,
            KeyCode::Esc => {
                tips.prefix.clear();
                tips.choices.clear();
                tips.focused = SelectTab(self.active_tab);
            }
            KeyCode::Enter | KeyCode::Char(' ') => execute = Some(tips.focused),
            KeyCode::Down if matches!(tips.focused, SelectTab(_)) => {
                if let SelectTab(tab) = tips.focused {
                    self.select_tab(tab);
                    tips.focused = tab_commands(tab).next().unwrap();
                    tips.prefix.clear();
                    tips.choices.clear();
                }
            }
            KeyCode::Down if snap.meta(tips.focused).has_dropdown => {
                execute = Some(if tips.focused == Underline {
                    UnderlineStyle
                } else {
                    tips.focused
                });
            }
            KeyCode::Up if tips.choices.is_empty() => {
                tips.focused = SelectTab(self.active_tab);
                tips.prefix.clear();
            }
            KeyCode::Left
            | KeyCode::Right
            | KeyCode::Up
            | KeyCode::Down
            | KeyCode::Tab
            | KeyCode::BackTab => {
                let group = matches!(key.code, KeyCode::Tab | KeyCode::BackTab);
                let back = matches!(key.code, KeyCode::Left | KeyCode::Up | KeyCode::BackTab)
                    || (key.code == KeyCode::Tab && key.modifiers.contains(KeyModifiers::SHIFT));
                let mut row = vec![FileMenu];
                row.extend(tabs);
                row.extend(QUICK);
                row.extend(tab_commands(self.active_tab).filter(|c| !QUICK.contains(c)));
                if !self.overflow.is_empty() {
                    row.push(Overflow)
                }
                row.push(if self.pinned {
                    CollapseToggle
                } else {
                    PinToggle
                });
                let items = if tips.choices.is_empty() {
                    tips.prefix.clear();
                    &row
                } else {
                    &tips.choices
                };
                let mut i = items
                    .iter()
                    .position(|c| *c == tips.focused)
                    .unwrap_or_default();
                for _ in 0..items.len() {
                    i = if back {
                        (i + items.len() - 1) % items.len()
                    } else {
                        (i + 1) % items.len()
                    };
                    if !group
                        || !tips.choices.is_empty()
                        || snap.meta(items[i]).group != snap.meta(tips.focused).group
                    {
                        break;
                    }
                }
                tips.focused = items[i];
            }
            KeyCode::Char(ch) if ch.is_ascii_alphanumeric() => {
                if ch.is_ascii_alphabetic() {
                    tips.prefix.clear();
                    tips.choices.clear();
                }
                tips.prefix.push(ch.to_ascii_uppercase());
                let mut matches = CHROME
                    .iter()
                    .chain(QUICK)
                    .chain(FILE)
                    .copied()
                    .chain(tabs)
                    .chain(
                        PRIMARY
                            .iter()
                            .chain(snap.context().tabs())
                            .copied()
                            .flat_map(primary_commands)
                            .copied(),
                    )
                    .filter(|&c| snap.meta(c).code.starts_with(&tips.prefix))
                    .collect::<Vec<_>>();
                // Context aliases only apply when the contextual row exists.
                if !matches.is_empty() || tips.prefix == "R10" {
                    for &c in aliases(&tips.prefix) {
                        if !matches.contains(&c) {
                            matches.push(c);
                        }
                    }
                }
                if let Some(&first) = matches.first() {
                    tips.focused = first;
                    if tips.prefix.len() == 3 {
                        if matches.len() == 1 {
                            execute = Some(first)
                        } else {
                            tips.choices = matches;
                        }
                    }
                } else {
                    tips.prefix.clear();
                    tips.choices.clear();
                    tips.focused = SelectTab(self.active_tab);
                }
            }
            _ => {}
        }
        if let Some(cmd) = execute.filter(|&cmd| snap.disabled_reason(cmd).is_none()) {
            match cmd {
                FileMenu => return OpenFileMenu,
                Overflow if !self.overflow.is_empty() => return OpenOverflow,
                Overflow => {}
                SelectTab(tab) => {
                    self.select_tab(tab);
                    tips.focused = tab_commands(tab).next().unwrap();
                    tips.prefix.clear();
                    tips.choices.clear();
                }
                _ => return Execute(cmd),
            }
        }
        self.keytips = Some(tips);
        Active
    }
}

pub struct ChromeRenderCtx<'a> {
    pub buf: &'a mut Buffer,
    pub hits: &'a mut HitMap<ChromeHit>,
    pub layout: CanvasLayoutRects,
    pub styles: SemanticStyles,
    pub frame: FrameStyles,
    pub hover: Option<&'a ChromeHit>,
}

impl<'a> ChromeRenderCtx<'a> {
    pub fn new(
        buf: &'a mut Buffer,
        hits: &'a mut HitMap<ChromeHit>,
        layout: CanvasLayoutRects,
        styles: &SemanticStyles,
        tier: TerminalColorTier,
        hover: Option<&'a ChromeHit>,
    ) -> Self {
        let styles = styles.adapt_to_tier(tier);
        let frame = FrameStyles::from_semantic(&styles);
        Self {
            buf,
            hits,
            layout,
            styles,
            frame,
            hover,
        }
    }
    pub(super) fn paint(&mut self, rect: Rect, text: &str, mut style: Style, hit: ChromeHit) {
        if rect.is_empty() {
            return;
        }
        if self.hover == Some(&hit) {
            style = style
                .patch(self.frame.hover)
                .add_modifier(Modifier::UNDERLINED);
        }
        fill_surface(self.buf, rect, style);
        self.buf
            .set_stringn(rect.x, rect.y, text, rect.width as usize, style);
        self.hits.push(rect, hit);
    }
    fn pill(&self, snap: &RibbonSnapshot, cmd: RibbonCommand, focus: bool) -> Style {
        let mut style = if snap.disabled_reason(cmd).is_some() {
            self.frame.muted.add_modifier(Modifier::DIM)
        } else if snap.checked(cmd) == TriState::On {
            self.frame.active_pill.add_modifier(Modifier::BOLD)
        } else {
            self.styles.surface_pill_style(false)
        };
        if focus {
            style = style.add_modifier(Modifier::REVERSED | Modifier::UNDERLINED)
        }
        style
    }
}

fn take(row: &mut Rect, n: u16) -> Rect {
    let width = n.min(row.width);
    let rect = Rect::new(row.x, row.y, width, row.height);
    row.x += width;
    row.width -= width;
    rect
}

fn cells(s: &str) -> u16 {
    s.width() as u16
}

fn status_command(control: StatusControl) -> RibbonCommand {
    match control {
        StatusControl::PageJump => PageJump,
        StatusControl::Stats => Stats,
        StatusControl::MarkupMenu => MarkupMenu,
        StatusControl::TrackToggle => TrackChanges,
        StatusControl::HangulToggle => HangulToggle,
        StatusControl::ViewPaginated => ViewPaginated,
        StatusControl::ViewContinuous => ViewContinuous,
        StatusControl::ZoomOut => ZoomOut,
        StatusControl::ZoomMenu | StatusControl::ZoomSlider => ZoomMenu,
        StatusControl::ZoomIn => ZoomIn,
        StatusControl::FitWidth => FitWidth,
        StatusControl::FitPage => FitPage,
    }
}

pub(super) fn hover_command(hit: &ChromeHit) -> Option<RibbonCommand> {
    Some(match *hit {
        ChromeHit::FileMenu => FileMenu,
        ChromeHit::Tab(t) => SelectTab(t),
        ChromeHit::Title => Title,
        ChromeHit::Qat(c)
        | ChromeHit::Button(c)
        | ChromeHit::SplitArrow(c)
        | ChromeHit::MiniBar(c) => c,
        ChromeHit::Overflow => Overflow,
        ChromeHit::CollapseToggle => CollapseToggle,
        ChromeHit::PinToggle => PinToggle,
        ChromeHit::Status(c) => status_command(c),
        ChromeHit::Rail(item) => match item {
            RailItem::Files => Files,
            RailItem::Outline => Outline,
            RailItem::Comments => Comments,
            RailItem::Revisions => Revisions,
            RailItem::Notes => Notes,
            RailItem::Bookmarks => Bookmarks,
            RailItem::Stats => Stats,
        },
        ChromeHit::DrawerClose => DrawerClose,
        ChromeHit::DrawerDivider => DrawerWidth,
        _ => return None,
    })
}

fn render_tabs(ctx: &mut ChromeRenderCtx<'_>, state: &mut RibbonState, snap: &RibbonSnapshot) {
    let mut row = ctx.layout.tab_bar;
    let width = row.width;
    let focused = state.keytips.as_ref().map(|t| t.focused);
    let compact = width < 100;
    let context = snap.context();
    fill_surface(ctx.buf, row, ctx.frame.bar);
    let file = if width < 60 { "F▾" } else { " File ▾ " };
    ctx.paint(
        take(&mut row, cells(file)),
        file,
        ctx.pill(snap, FileMenu, focused == Some(FileMenu)),
        ChromeHit::FileMenu,
    );
    for &tab in PRIMARY.iter().chain(context.tabs()) {
        if width < 60 && tab != state.active_tab {
            continue;
        }
        let active = state.active_tab == tab;
        let label = tab_label(tab, width < 120);
        let text = if compact {
            format!(" {label}")
        } else {
            format!(" {label} ")
        };
        let mut style = if active {
            ctx.frame
                .active_pill
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else if context.tabs().contains(&tab) {
            ctx.frame.accent
        } else {
            ctx.frame.bar
        };
        if focused == Some(SelectTab(tab)) {
            style = style.add_modifier(Modifier::REVERSED)
        }
        ctx.paint(
            take(&mut row, cells(&text)),
            &text,
            style,
            ChromeHit::Tab(tab),
        );
    }
    let mut quick_overflow = false;
    let title_space = if state.keytips.is_some() {
        24
    } else if compact {
        12
    } else {
        9
    };
    for &cmd in QUICK {
        let m = snap.meta(cmd);
        let label = if compact || matches!(cmd, TextViewer | Help) {
            m.short_label
        } else {
            m.label
        };
        let text = format!(" {label} ");
        let reserve = if cmd == Save {
            0
        } else if cmd == OpenFile {
            title_space + 6
        } else {
            title_space
        };
        if (compact && matches!(cmd, Print | TextViewer)) || row.width < cells(&text) + reserve {
            state.overflow.push(snap.entry(cmd));
            quick_overflow = true;
            continue;
        }
        ctx.paint(
            take(&mut row, cells(&text)),
            &text,
            ctx.pill(snap, cmd, focused == Some(cmd)),
            ChromeHit::Qat(cmd),
        );
    }
    if quick_overflow && row.width >= 3 {
        ctx.paint(
            take(&mut row, 3),
            " » ",
            ctx.frame.pill,
            ChromeHit::Overflow,
        );
    }
    if !state.expanded && row.width >= 3 {
        ctx.paint(
            take(&mut row, 3),
            " v ",
            ctx.frame.pill,
            ChromeHit::PinToggle,
        );
    }
    let hint = if let Some(tips) = &state.keytips {
        let m = snap.meta(tips.focused);
        let code = if tips.prefix.len() == 3 {
            &tips.prefix
        } else {
            m.code
        };
        let hint = if let Some(reason) = snap.disabled_reason(tips.focused) {
            format!("{} · {reason}", m.label)
        } else {
            snap.tooltip(tips.focused)
        };
        let arrows = if tips.choices().is_empty() {
            ""
        } else {
            "↔ "
        };
        Some(format!("{code} {arrows}{hint}"))
    } else {
        ctx.hover
            .and_then(hover_command)
            .map(|c| snap.tooltip(c))
            .or_else(|| snap.status_notice.clone())
    };
    let text = if let Some(hint) = hint {
        truncate_width(&sanitize_terminal_inline(&hint), row.width as usize)
    } else {
        let dirty = if snap.dirty { "*" } else { "" };
        let title = if let Some(badge) = &snap.lock_badge {
            format!("{badge} {}", snap.title)
        } else {
            snap.title.clone()
        };
        format!(
            "{}{dirty}",
            middle_truncate(
                &sanitize_terminal_inline(&title),
                row.width.saturating_sub(cells(dirty)) as usize
            )
        )
    };
    let gap = row.width.saturating_sub(cells(&text));
    take(&mut row, gap);
    ctx.paint(row, &text, ctx.frame.title, ChromeHit::Title);
}

fn button_label(snap: &RibbonSnapshot, cmd: RibbonCommand, width: u16) -> String {
    let m = snap.meta(cmd);
    let compact = width < 100;
    let label = match cmd {
        FontPicker => truncate_width(
            &sanitize_terminal_inline(&snap.font_name),
            if compact { 5 } else { 14 },
        ),
        FontSize => format!("{}", f32::from(snap.font_size_half_pt) / 2.),
        StylePicker if !compact => {
            truncate_width(&sanitize_terminal_inline(&snap.active_style), 10)
        }
        ZoomMenu => format!("{}%", snap.zoom_pct),
        Bold | Italic | Underline | Strikethrough | TextColor | ZoomIn | ZoomOut => {
            m.short_label.into()
        }
        _ if width < 144 => m.short_label.into(),
        _ => m.label.into(),
    };
    let mark = match snap.checked(cmd) {
        TriState::Mixed => "—",
        TriState::On => "✓",
        TriState::Off => " ",
    };
    format!("{mark}{label}")
}

pub fn render_top_chrome(
    ctx: &mut ChromeRenderCtx<'_>,
    state: &mut RibbonState,
    snap: &RibbonSnapshot,
) {
    state.overflow.clear();
    render_tabs(ctx, state, snap);
    let mut row = ctx.layout.ribbon;
    if !state.expanded || row.is_empty() {
        return;
    }
    let width = row.width;
    fill_surface(ctx.buf, row, ctx.frame.bar);
    let (label, hit) = if state.pinned {
        (" ^ ", ChromeHit::CollapseToggle)
    } else {
        ("Pin", ChromeHit::PinToggle)
    };
    let mut edge = Rect::new(
        row.right().saturating_sub(3).max(row.x),
        row.y,
        3.min(width),
        1,
    );
    let focus = state.keytips.as_ref().map(|tips| tips.focused);
    let control = if state.pinned {
        CollapseToggle
    } else {
        PinToggle
    };
    ctx.paint(
        edge,
        label,
        ctx.pill(snap, control, focus == Some(control)),
        hit,
    );
    row.width -= edge.width;
    let buttons = tab_commands(state.active_tab)
        .map(|cmd| {
            let label = button_label(snap, cmd, width);
            let meta = snap.meta(cmd);
            let size = cells(&label) + 1 + u16::from(meta.has_dropdown);
            (cmd, label, meta, size)
        })
        .collect::<Vec<_>>();
    let mut group = "";
    let gap = |prev: &str, next: &str| u16::from(width >= 100 && !prev.is_empty() && prev != next);
    let total = buttons
        .iter()
        .map(|(_, _, m, n)| {
            let len = n + gap(group, m.group);
            group = m.group;
            len
        })
        .sum::<u16>();
    if total > row.width || !state.overflow.is_empty() {
        edge.width = 3.min(row.width);
        row.width -= edge.width;
        edge.x = row.right();
        ctx.paint(
            edge,
            " » ",
            ctx.pill(snap, Overflow, focus == Some(Overflow)),
            ChromeHit::Overflow,
        );
    }
    group = "";
    let quick_count = state.overflow.len();
    let mut spilled = false;
    for (cmd, mut label, m, size) in buttons {
        let sep = gap(group, m.group);
        if spilled || size + sep > row.width {
            spilled = true;
            if !state.overflow[..quick_count]
                .iter()
                .any(|entry| entry.command == cmd)
            {
                state.overflow.push(snap.entry(cmd));
            }
            continue;
        }
        if sep > 0 {
            let r = take(&mut row, sep);
            ctx.buf.set_string(r.x, r.y, "│", ctx.frame.rule);
        }
        group = m.group;
        let style = ctx.pill(snap, cmd, focus == Some(cmd));
        if !m.has_dropdown {
            label.push(' ')
        }
        ctx.paint(
            take(&mut row, cells(&label)),
            &label,
            style,
            ChromeHit::Button(cmd),
        );
        if m.has_dropdown {
            ctx.paint(take(&mut row, 2), "▾ ", style, ChromeHit::SplitArrow(cmd));
        }
    }
}

pub fn render_status_bar(ctx: &mut ChromeRenderCtx<'_>, snap: &RibbonSnapshot) {
    use StatusControl as S;
    let mut row = ctx.layout.status;
    fill_surface(ctx.buf, row, ctx.frame.bar);
    let markup = match snap.markup {
        MarkupView::Simple => "Simple",
        MarkupView::All => "All",
        MarkupView::NoMarkup => "Final",
        MarkupView::Original => "Original",
    };
    let page = format!("{}/{}", snap.page_cur, snap.page_total);
    let stats = format!("{} words / {} chars", snap.words, snap.chars);
    let zoom = format!("{}%▾", snap.zoom_pct);
    let track = if snap.track_session { "TRK ON" } else { "TRK" };
    let input = if snap.hangul { "한" } else { "EN" };
    let mut items = [
        (S::PageJump, format!("Page {page}"), format!("P{page}")),
        (S::Stats, stats, format!("{}w/{}c", snap.words, snap.chars)),
        (
            S::MarkupMenu,
            format!("Markup {markup} ▾"),
            format!("{markup}▾"),
        ),
        (
            S::TrackToggle,
            track.into(),
            if snap.track_session { "TRK+" } else { track }.into(),
        ),
        (S::HangulToggle, input.into(), input.into()),
        (S::ViewPaginated, "Page".into(), "P".into()),
        (S::ViewContinuous, "Web".into(), "W".into()),
        (S::ZoomOut, "-".into(), "-".into()),
        (S::ZoomMenu, zoom.clone(), zoom),
        (S::ZoomIn, "+".into(), "+".into()),
        (S::FitWidth, "Fit Width".into(), "FW".into()),
        (S::FitPage, "Fit Page".into(), "FP".into()),
    ];
    let full = items.iter().map(|(_, s, _)| cells(s) + 2).sum::<u16>();
    // Keep space between view and zoom for the current action or button hint.
    if row.width < 100 || row.width < full.saturating_add(24) {
        for (_, s, short) in &mut items {
            *s = std::mem::take(short)
        }
    }
    let mut remaining = items.iter().map(|(_, s, _)| cells(s) + 2).sum::<u16>();
    for control in [
        S::Stats,
        S::PageJump,
        S::MarkupMenu,
        S::ViewContinuous,
        S::ViewPaginated,
        S::TrackToggle,
        S::HangulToggle,
        S::FitPage,
        S::FitWidth,
    ] {
        if remaining <= row.width {
            break;
        }
        let (_, s, _) = items.iter_mut().find(|x| x.0 == control).unwrap();
        let old = cells(s);
        let limit = old.saturating_sub(remaining - row.width);
        if limit >= 3 {
            *s = truncate_width(s, limit as usize);
            remaining -= old - cells(s);
        } else {
            s.clear();
            remaining -= old + 2;
        }
    }
    for (control, label, _) in items {
        if label.is_empty() {
            continue;
        }
        if control == S::ZoomOut {
            let space = row.width.saturating_sub(remaining);
            take(&mut row, space);
        }
        let cmd = status_command(control);
        let text = format!(" {label} ");
        remaining -= cells(&text);
        ctx.paint(
            take(&mut row, cells(&text)),
            &text,
            ctx.pill(snap, cmd, false),
            ChromeHit::Status(control),
        );
    }
}
