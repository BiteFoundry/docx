//! Bounded data-only undo / redo history: runs, alignment, spacing, indent, heading, table structure, image
//! handles and caret. Never `cosmic-text` buffers, and pixels only by shared reference.

use std::collections::VecDeque;
use std::sync::Arc;

use bitefoundry_docx::{
    DocxSnapshot, ListSpec, ParagraphAlign, ParagraphBorders, ParagraphIndent, ParagraphSpacing,
    StyledRunInput, TabStop, VMerge,
};

use super::image::ImageItem;
use super::layout::{BlockId, SavedBaseline, StyleLook};

pub const UNDO_LIMIT: usize = 200;

/// The paragraph style and the box of one paragraph, in the body or in a table cell.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UndoPara {
    pub style_id: Option<String>,
    pub tabs: Vec<TabStop>,
    pub borders: Option<ParagraphBorders>,
    pub shading: Option<String>,
    pub look: StyleLook,
}

/// Editable data of one block, enough to rebuild it without its `cosmic-text` buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoBlockData {
    Paragraph {
        id: BlockId,
        runs: Vec<StyledRunInput>,
        align: ParagraphAlign,
        spacing: Option<ParagraphSpacing>,
        indent: Option<ParagraphIndent>,
        heading_level: Option<u8>,
        /// Cloning an image copies its handle, not its bytes or pixels.
        images: Vec<ImageItem>,
        list: Option<ListSpec>,
        page_break_before: bool,
        props: Box<UndoPara>,
    },
    Table {
        id: BlockId,
        grid_cols_dxa: Vec<u32>,
        col_ids: Vec<BlockId>,
        has_merged_cells: bool,
        rows: Vec<UndoRow>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoRow {
    pub id: BlockId,
    pub cells: Vec<UndoCell>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoCell {
    pub id: BlockId,
    pub grid_span: u16,
    pub v_merge: Option<VMerge>,
    /// The cell's paragraphs, never empty.
    pub paras: Vec<UndoCellPara>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoCellPara {
    pub id: BlockId,
    pub heading_level: Option<u8>,
    pub runs: Vec<StyledRunInput>,
    pub align: ParagraphAlign,
    /// The handles of the images the paragraph shows, as in a body paragraph.
    pub images: Vec<ImageItem>,
    pub props: UndoPara,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoSnapshot {
    pub blocks: Vec<UndoBlockData>,
    /// Active caret as `(paragraph or table cell, byte offset in its text)`.
    pub caret: (BlockId, usize),
    /// In-memory working `.docx` package state for semantic edits (shared via `Arc`).
    pub working_doc: Option<Arc<DocxSnapshot>>,
    /// Monotonic epoch incremented on every semantic edit applied to the working `.docx`.
    pub working_epoch: u64,
    /// Saved baseline matching `working_epoch`, so undo/redo across structural merges stays exact.
    pub baseline: Option<Arc<SavedBaseline>>,
}

#[derive(Debug, Default)]
pub struct UndoStack {
    undo: VecDeque<UndoSnapshot>,
    redo: Vec<UndoSnapshot>,
}

impl UndoStack {
    /// Records the state before an edit; a new edit discards the redo branch.
    pub fn record(&mut self, before: UndoSnapshot) {
        if self.undo.len() == UNDO_LIMIT {
            self.undo.pop_front();
        }
        self.undo.push_back(before);
        self.redo.clear();
    }

    /// Returns the state to restore, keeping `current` for redo.
    pub fn undo(&mut self, current: UndoSnapshot) -> Option<UndoSnapshot> {
        let previous = self.undo.pop_back()?;
        self.redo.push(current);
        Some(previous)
    }

    pub fn redo(&mut self, current: UndoSnapshot) -> Option<UndoSnapshot> {
        let next = self.redo.pop()?;
        self.undo.push_back(current);
        Some(next)
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
    pub fn redo_len(&self) -> usize {
        self.redo.len()
    }

    pub fn len(&self) -> usize {
        self.undo.len()
    }

    pub fn is_empty(&self) -> bool {
        self.undo.is_empty()
    }
}
