//! Reusable single/multi-line text-input primitive (PR #17).
//!
//! Extracted from the PR #9/#10 canvas editor so the Properties
//! fields get the exact same cursor/selection/grapheme/IME-marked
//! behaviour instead of a second, weaker buffer. The canvas session
//! (`TextEditSession`) derefs to this type; each Properties field
//! owns one. Document mutation is *not* done here: callers render
//! `buffer`, validate on commit, and apply once (one undo entry).
//!
//! All cursor/anchor/marked offsets are byte offsets on grapheme
//! boundaries; platform IME ranges are UTF-16 (converted here).

use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone)]
pub(crate) struct BufferSnapshot {
    buffer: String,
    cursor: usize,
    anchor: usize,
    marked: Option<Range<usize>>,
}

#[derive(Default)]
pub(crate) struct TextInput {
    pub(crate) buffer: String,
    /// Cursor and selection anchor as byte offsets on char boundaries.
    pub(crate) cursor: usize,
    pub(crate) anchor: usize,
    /// IME composition (preedit) range in buffer bytes, if composing.
    /// Marked text lives in the buffer (rendered underlined) but is
    /// not final: cancel removes it, commit/unmark keeps it.
    pub(crate) marked: Option<Range<usize>>,
    /// Session-local undo/redo of buffer edits (Ctrl+Z mid-edit must
    /// not touch document history). One entry per edit operation;
    /// composition updates coalesce into the entry that started it.
    pub(crate) undo_stack: Vec<BufferSnapshot>,
    pub(crate) redo_stack: Vec<BufferSnapshot>,
}

impl TextInput {
    pub(crate) fn new(buffer: String) -> Self {
        let end = buffer.len();
        Self {
            buffer,
            cursor: end,
            anchor: end,
            marked: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }
    /// Reset to a fresh value, cursor at end (or all selected, the
    /// Figma behaviour when a Properties field gains focus).
    pub(crate) fn reset(&mut self, buffer: String, select_all: bool) {
        *self = Self::new(buffer);
        if select_all {
            self.anchor = 0;
        }
    }
    pub(crate) fn selection_range(&self) -> (usize, usize) {
        if self.anchor <= self.cursor {
            (self.anchor, self.cursor)
        } else {
            (self.cursor, self.anchor)
        }
    }
    pub(crate) fn selected_text(&self) -> String {
        let (a, b) = self.selection_range();
        self.buffer[a..b].to_string()
    }
    pub(crate) fn delete_selection(&mut self) -> bool {
        let (a, b) = self.selection_range();
        if a == b {
            return false;
        }
        self.buffer.replace_range(a..b, "");
        self.cursor = a;
        self.anchor = a;
        true
    }
    pub(crate) fn insert(&mut self, text: &str) {
        self.delete_selection();
        self.buffer.insert_str(self.cursor, text);
        self.cursor += text.len();
        self.anchor = self.cursor;
    }
    pub(crate) fn move_cursor(&mut self, to: usize, extend: bool) {
        self.cursor = self.snap_boundary(to);
        if !extend {
            self.anchor = self.cursor;
        }
    }
    pub(crate) fn select_all(&mut self) {
        self.anchor = 0;
        self.cursor = self.buffer.len();
    }
    /// Grapheme-cluster boundaries: emoji ZWJ sequences, flags,
    /// skin tones and combining marks move/delete as one unit.
    pub(crate) fn prev_boundary(&self, from: usize) -> usize {
        self.buffer[..from.min(self.buffer.len())]
            .grapheme_indices(true)
            .next_back()
            .map(|(i, _)| i)
            .unwrap_or(0)
    }
    pub(crate) fn next_boundary(&self, from: usize) -> usize {
        let from = from.min(self.buffer.len());
        self.buffer[from..]
            .grapheme_indices(true)
            .nth(1)
            .map(|(i, _)| from + i)
            .unwrap_or(self.buffer.len())
    }
    pub(crate) fn snap_boundary(&self, at: usize) -> usize {
        let at = at.min(self.buffer.len());
        if at == 0 || at == self.buffer.len() {
            return at;
        }
        let mut prev = 0;
        for (i, _) in self.buffer.grapheme_indices(true) {
            if i > at {
                break;
            }
            prev = i;
        }
        prev
    }
    fn snapshot_buffer(&self) -> BufferSnapshot {
        BufferSnapshot {
            buffer: self.buffer.clone(),
            cursor: self.cursor,
            anchor: self.anchor,
            marked: self.marked.clone(),
        }
    }
    fn restore_buffer(&mut self, snap: BufferSnapshot) {
        self.buffer = snap.buffer;
        self.cursor = snap.cursor;
        self.anchor = snap.anchor;
        self.marked = snap.marked;
    }
    /// Record pre-edit state for session undo. Call before mutating.
    pub(crate) fn push_undo(&mut self) {
        self.undo_stack.push(self.snapshot_buffer());
        if self.undo_stack.len() > 100 {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }
    pub(crate) fn session_undo(&mut self) -> bool {
        let Some(snap) = self.undo_stack.pop() else {
            return false;
        };
        let current = self.snapshot_buffer();
        self.redo_stack.push(current);
        self.restore_buffer(snap);
        true
    }
    pub(crate) fn session_redo(&mut self) -> bool {
        let Some(snap) = self.redo_stack.pop() else {
            return false;
        };
        let current = self.snapshot_buffer();
        self.undo_stack.push(current);
        self.restore_buffer(snap);
        true
    }
    /// Backspace: selection, else previous grapheme. Records undo.
    pub(crate) fn backspace(&mut self) {
        self.push_undo();
        if !self.delete_selection() && self.cursor > 0 {
            let prev = self.prev_boundary(self.cursor);
            self.buffer.replace_range(prev..self.cursor, "");
            self.cursor = prev;
            self.anchor = prev;
        }
        self.marked = None;
    }
    /// Forward delete: selection, else next grapheme. Records undo.
    pub(crate) fn delete_forward(&mut self) {
        self.push_undo();
        if !self.delete_selection() && self.cursor < self.buffer.len() {
            let next = self.next_boundary(self.cursor);
            self.buffer.replace_range(self.cursor..next, "");
        }
        self.marked = None;
    }
    /// Escape during composition: drop only the preedit.
    pub(crate) fn cancel_composition(&mut self) -> bool {
        let Some(marked) = self.marked.take() else {
            return false;
        };
        self.buffer.replace_range(marked.clone(), "");
        self.cursor = marked.start;
        self.anchor = marked.start;
        true
    }

    // -- platform IME (UTF-16 ranges) --------------------------------
    /// Byte range for a UTF-16 range (Astra PR26 P2s): endpoints
    /// normalised in UTF-16 first, lower floored / upper ceiled to
    /// char boundaries, then expanded outward to graphemes — a
    /// range touching part of a surrogate pair/combining sequence
    /// covers the whole grapheme. A collapsed range stays a pure
    /// insertion point (snapped to a grapheme boundary), never
    /// expands to delete the grapheme it sits inside.
    fn expand_range_utf16(&self, range_utf16: Range<usize>) -> Range<usize> {
        let (lo16, hi16) = (
            range_utf16.start.min(range_utf16.end),
            range_utf16.start.max(range_utf16.end),
        );
        if lo16 == hi16 {
            let at = self.snap_boundary(utf16_to_byte(&self.buffer, lo16));
            return at..at;
        }
        let start = self.snap_boundary(utf16_to_byte(&self.buffer, lo16));
        let hi = utf16_to_byte_ceil(&self.buffer, hi16);
        let mut end = self.snap_boundary(hi);
        if end < hi {
            end = self.next_boundary(end);
        }
        start..end
    }
    pub(crate) fn text_for_range_utf16(&self, range_utf16: Range<usize>) -> (String, Range<usize>) {
        let r = self.expand_range_utf16(range_utf16);
        let (start, end) = (r.start, r.end);
        (
            self.buffer[start..end].to_string(),
            range_to_utf16(&self.buffer, start..end),
        )
    }
    pub(crate) fn selected_range_utf16(&self) -> (Range<usize>, bool) {
        let (a, b) = self.selection_range();
        (
            range_to_utf16(&self.buffer, a..b),
            self.cursor < self.anchor,
        )
    }
    pub(crate) fn marked_range_utf16(&self) -> Option<Range<usize>> {
        self.marked.clone().map(|r| range_to_utf16(&self.buffer, r))
    }
    pub(crate) fn length_utf16(&self) -> usize {
        byte_to_utf16(&self.buffer, self.buffer.len())
    }
    pub(crate) fn set_selected_range_utf16(&mut self, range_utf16: Range<usize>) {
        let a = self.snap_boundary(utf16_to_byte(&self.buffer, range_utf16.start));
        let b = self.snap_boundary(utf16_to_byte(&self.buffer, range_utf16.end));
        self.anchor = a;
        self.cursor = b;
    }
    fn target_range(&self, range_utf16: Option<Range<usize>>) -> Range<usize> {
        match range_utf16 {
            Some(r) => self.expand_range_utf16(r),
            // No explicit range: replace composition if present,
            // else the selection (platform commit semantics).
            None => self.marked.clone().unwrap_or_else(|| {
                let (a, b) = self.selection_range();
                a..b
            }),
        }
    }
    pub(crate) fn replace_range_utf16(&mut self, range_utf16: Option<Range<usize>>, text: &str) {
        let target = self.target_range(range_utf16);
        self.push_undo();
        self.buffer.replace_range(target.clone(), text);
        self.cursor = target.start + text.len();
        self.anchor = self.cursor;
        self.marked = None;
    }
    pub(crate) fn replace_and_mark_utf16(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
    ) {
        let was_composing = self.marked.is_some();
        let target = self.target_range(range_utf16);
        // Composition updates coalesce: only the first preedit of a
        // composition records a session-undo entry.
        if !was_composing {
            self.push_undo();
        }
        self.buffer.replace_range(target.clone(), new_text);
        let marked_end = target.start + new_text.len();
        self.marked = if new_text.is_empty() {
            None
        } else {
            Some(target.start..marked_end)
        };
        match new_selected_range {
            // Relative to the marked text start, in UTF-16 units.
            Some(sel) => {
                let a = utf16_to_byte(new_text, sel.start) + target.start;
                let b = utf16_to_byte(new_text, sel.end) + target.start;
                self.anchor = self.snap_boundary(a.min(marked_end));
                self.cursor = self.snap_boundary(b.min(marked_end));
            }
            None => {
                self.cursor = marked_end;
                self.anchor = marked_end;
            }
        }
    }
}

/// UTF-16 offset (platform IME/clipboard convention) -> byte offset.
pub(crate) fn utf16_to_byte(text: &str, utf16: usize) -> usize {
    let mut units = 0usize;
    for (i, ch) in text.char_indices() {
        // Offset inside a surrogate pair maps to that char's start,
        // so range expansion can cover the whole grapheme.
        if units + ch.len_utf16() > utf16 {
            return i;
        }
        units += ch.len_utf16();
    }
    text.len()
}
/// UTF-16 offset -> byte offset rounded up: an offset inside a
/// surrogate pair maps to that char's end (range upper endpoint).
pub(crate) fn utf16_to_byte_ceil(text: &str, utf16: usize) -> usize {
    if utf16 == 0 {
        return 0;
    }
    let mut units = 0usize;
    for (i, ch) in text.char_indices() {
        units += ch.len_utf16();
        if units >= utf16 {
            return i + ch.len_utf8();
        }
    }
    text.len()
}
pub(crate) fn byte_to_utf16(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())]
        .chars()
        .map(|c| c.len_utf16())
        .sum()
}
pub(crate) fn range_to_utf16(text: &str, range: Range<usize>) -> Range<usize> {
    byte_to_utf16(text, range.start)..byte_to_utf16(text, range.end)
}

#[cfg(test)]
mod tests {
    use super::utf16_to_byte_ceil;

    #[test]
    fn utf16_ceil_zero_is_zero() {
        assert_eq!(utf16_to_byte_ceil("a😀b", 0), 0);
        assert_eq!(utf16_to_byte_ceil("", 0), 0);
        // Inside the surrogate pair (units 1..3) rounds to its end.
        assert_eq!(utf16_to_byte_ceil("a😀b", 2), 5);
    }
}
