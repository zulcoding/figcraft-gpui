//! Inline (on-canvas) text editing session.
//!
//! Kit evaluation (PR #9): GPUI Kit ships a full `component::input`
//! entity (`Input`/`InputState`) suited to chrome fields, but it owns
//! its own focus/blur/commit lifecycle and fixed field chrome, which
//! fights the canvas overlay (zoom-scaled font, click-outside commit,
//! Escape cancel, single undo transaction spanning node creation).
//! So the canvas editor is a small buffer here. PR #10 feeds it
//! through the native `EntityInputHandler` path (registered during
//! canvas paint while editing): platform IME composition arrives as
//! marked text, committed text via `replace_text_in_range`, and
//! plain keystrokes are inserted by the platform through the same
//! handler — the key handler below must therefore NOT insert
//! `key_char` itself and must let plain characters propagate, or
//! every character would land twice. Control keys stop propagation.
//!
//! The document is not mutated while editing: the overlay renders
//! `buffer`, commit applies it once, cancel drops it. That is what
//! makes one editing session exactly one undo entry.

#[allow(unused_imports)]
use crate::*;
use gpui::{ClipboardItem, EntityInputHandler, TestSupportExt, TextRun, UTF16Selection};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

pub(crate) struct TextEditSession {
    pub(crate) id: u64,
    pub(crate) original: String,
    pub(crate) buffer: String,
    /// Cursor and selection anchor as byte offsets on char boundaries.
    pub(crate) cursor: usize,
    pub(crate) anchor: usize,
    /// Node was created by this session (T tool): cancel removes it,
    /// commit's undo snapshot predates its creation.
    pub(crate) is_new: bool,
    /// Document before the session (before creation when `is_new`).
    pub(crate) snapshot: Document,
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

#[derive(Clone)]
pub(crate) struct BufferSnapshot {
    buffer: String,
    cursor: usize,
    anchor: usize,
    marked: Option<Range<usize>>,
}

impl TextEditSession {
    pub(crate) fn selection_range(&self) -> (usize, usize) {
        if self.anchor <= self.cursor {
            (self.anchor, self.cursor)
        } else {
            (self.cursor, self.anchor)
        }
    }
    fn delete_selection(&mut self) -> bool {
        let (a, b) = self.selection_range();
        if a == b {
            return false;
        }
        self.buffer.replace_range(a..b, "");
        self.cursor = a;
        self.anchor = a;
        true
    }
    fn insert(&mut self, text: &str) {
        self.delete_selection();
        self.buffer.insert_str(self.cursor, text);
        self.cursor += text.len();
        self.anchor = self.cursor;
    }
    fn move_cursor(&mut self, to: usize, extend: bool) {
        self.cursor = to.min(self.buffer.len());
        if !extend {
            self.anchor = self.cursor;
        }
    }
    /// Grapheme-cluster boundaries: emoji ZWJ sequences, flags,
    /// skin tones and combining marks move/delete as one unit.
    fn prev_boundary(&self, from: usize) -> usize {
        self.buffer[..from]
            .grapheme_indices(true)
            .next_back()
            .map(|(i, _)| i)
            .unwrap_or(0)
    }
    fn next_boundary(&self, from: usize) -> usize {
        self.buffer[from..]
            .grapheme_indices(true)
            .nth(1)
            .map(|(i, _)| from + i)
            .unwrap_or(self.buffer.len())
    }
    fn snap_boundary(&self, at: usize) -> usize {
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
    fn push_undo(&mut self) {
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
    fn selected_text(&self) -> String {
        let (a, b) = self.selection_range();
        self.buffer[a..b].to_string()
    }
}

/// UTF-16 offset (platform IME/clipboard convention) -> byte offset,
/// snapped to a grapheme boundary.
fn utf16_to_byte(text: &str, utf16: usize) -> usize {
    let mut units = 0usize;
    for (i, ch) in text.char_indices() {
        if units >= utf16 {
            return i;
        }
        units += ch.len_utf16();
    }
    text.len()
}
fn byte_to_utf16(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())]
        .chars()
        .map(|c| c.len_utf16())
        .sum()
}
fn range_to_utf16(text: &str, range: Range<usize>) -> Range<usize> {
    byte_to_utf16(text, range.start)..byte_to_utf16(text, range.end)
}

impl CraftApp {
    pub(crate) fn begin_text_edit(
        &mut self,
        id: u64,
        is_new: bool,
        snapshot: Document,
        cx: &mut Context<Self>,
    ) {
        let Some(node) = self.doc.find(id) else {
            return;
        };
        if node.kind != NodeKind::Text {
            return;
        }
        let original = node.text.clone();
        let end = original.len();
        self.selection = vec![id];
        self.text_edit = Some(TextEditSession {
            id,
            buffer: original.clone(),
            original,
            cursor: end,
            anchor: end,
            is_new,
            snapshot,
            marked: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        });
        self.status = "Editing text — Enter/click outside to commit, Esc to cancel".to_string();
        cx.notify();
    }

    /// Commit: apply buffer once. One undo entry for the whole
    /// session (creation included for new nodes); unchanged or
    /// empty-new sessions record nothing.
    pub(crate) fn commit_text_edit(&mut self, cx: &mut Context<Self>) {
        // Flush any live IME composition: marked text becomes final
        // (chrome actions commit through here, so no preedit is lost
        // or left dangling).
        if let Some(s) = &mut self.text_edit {
            s.marked = None;
        }
        let Some(session) = self.text_edit.take() else {
            return;
        };
        if session.is_new && session.buffer.is_empty() {
            self.doc.remove(session.id);
            self.prune_selection();
            self.status = "Text cancelled (empty)".to_string();
        } else if session.buffer != session.original || session.is_new {
            self.history.push_snapshot(session.snapshot);
            self.doc.set_text(session.id, &session.buffer);
            self.status = "Text committed".to_string();
        } else {
            self.status = "Text unchanged".to_string();
        }
        cx.notify();
    }

    /// Cancel: no document change, no undo entry; a node created by
    /// this session is removed so no empty node is left behind.
    pub(crate) fn cancel_text_edit(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.text_edit.take() else {
            return;
        };
        if session.is_new {
            self.doc.remove(session.id);
            self.prune_selection();
        }
        self.status = "Text edit cancelled".to_string();
        cx.notify();
    }

    /// Screen-space rect (canvas-local) the editor overlay occupies;
    /// follows pan/zoom by construction. Tested at 50/100/200%.
    pub(crate) fn text_editor_rect(&self) -> Option<(f32, f32, f32, f32)> {
        let session = self.text_edit.as_ref()?;
        let node = self.doc.find(session.id)?;
        let (sx, sy) = self.world_to_screen(node.x, node.y);
        Some((sx, sy, node.w * self.zoom, node.h * self.zoom))
    }

    /// Shape one buffer line with the real GPUI text layout (same
    /// font the overlay div renders with), for cursor hit-testing
    /// and IME candidate bounds. No fixed-width assumption (PR #13).
    fn shape_editor_line(&self, window: &Window, line: &str, font_px: f32) -> gpui::ShapedLine {
        let style = window.text_style();
        let run = TextRun {
            len: line.len(),
            font: style.font(),
            color: style.color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        window
            .text_system()
            .shape_line(line.to_string().into(), px(font_px), &[run], None)
    }

    /// Buffer byte offset nearest a canvas-local point, from the
    /// actual shaped layout of the line under the point. X beyond
    /// either end clamps to that line's start/end; Y clamps to the
    /// first/last line. Result is grapheme-snapped (nearest side).
    pub(crate) fn text_offset_at(&self, window: &Window, sx: f32, sy: f32) -> Option<usize> {
        let session = self.text_edit.as_ref()?;
        let node = self.doc.find(session.id)?;
        let (ex, ey, _w, _h) = self.text_editor_rect()?;
        let font = (node.font_size * self.zoom).max(1.0);
        let line_h = font * 1.3;
        let lines: Vec<&str> = session.buffer.split('\n').collect();
        let line_idx = (((sy - ey) / line_h).floor() as i32)
            .clamp(0, lines.len().saturating_sub(1) as i32) as usize;
        let line_start: usize = lines[..line_idx].iter().map(|l| l.len() + 1).sum();
        let line = lines[line_idx];
        if line.is_empty() {
            return Some(line_start);
        }
        let shaped = self.shape_editor_line(window, line, font);
        let local = shaped.closest_index_for_x(px(sx - ex));
        // Snap to nearest grapheme boundary (emoji/combining safe).
        let byte = line_start + local.min(line.len());
        let prev = session.snap_boundary(byte);
        let next = session.next_boundary(prev);
        let dist = |b: usize| {
            let l = b.saturating_sub(line_start).min(line.len());
            (f32p(shaped.x_for_index(l)) - (sx - ex)).abs()
        };
        Some(
            if next <= line_start + line.len() && dist(next) < dist(prev) {
                next
            } else {
                prev
            },
        )
    }

    /// Place/extend the editor cursor from a canvas-local point.
    /// Clicking during IME composition commits the preedit first
    /// (focus-transition hardening: no lost/duplicated marked text).
    pub(crate) fn text_click_at(
        &mut self,
        window: &Window,
        sx: f32,
        sy: f32,
        extend: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(offset) = self.text_offset_at(window, sx, sy) else {
            return;
        };
        if let Some(s) = &mut self.text_edit {
            s.marked = None;
            s.move_cursor(offset, extend);
        }
        cx.notify();
    }

    /// Returns true when the key was consumed by the editor (so tool
    /// shortcuts like V/F/R/O/T type instead of switching tools).
    /// Plain characters are NOT inserted here and NOT stopped: the
    /// platform inserts them via `replace_text_in_range` (IME path),
    /// so inserting `key_char` too would double every character.
    pub(crate) fn text_edit_key_down(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        if self.text_edit.is_none() {
            return false;
        }
        let m = &ev.keystroke.modifiers;
        let ctrl = m.control || m.platform;
        let key = ev.keystroke.key.as_str();
        let composing = self.text_edit.as_ref().is_some_and(|s| s.marked.is_some());
        match key {
            // Escape cancels composition first, session second.
            "escape" if composing => {
                if let Some(s) = &mut self.text_edit {
                    if let Some(marked) = s.marked.take() {
                        s.buffer.replace_range(marked.clone(), "");
                        s.cursor = marked.start;
                        s.anchor = marked.start;
                    }
                }
                cx.stop_propagation();
                cx.notify();
            }
            "escape" => {
                cx.stop_propagation();
                self.cancel_text_edit(cx);
            }
            // Enter commits composition first, session second.
            "enter" if composing && !m.shift => {
                if let Some(s) = &mut self.text_edit {
                    s.marked = None;
                }
                cx.stop_propagation();
                cx.notify();
            }
            "enter" if !m.shift => {
                cx.stop_propagation();
                self.commit_text_edit(cx);
            }
            "enter" => {
                if let Some(s) = &mut self.text_edit {
                    s.push_undo();
                    s.marked = None;
                    s.insert("\n");
                }
                cx.stop_propagation();
                cx.notify();
            }
            "backspace" => {
                if let Some(s) = &mut self.text_edit {
                    s.push_undo();
                    if !s.delete_selection() && s.cursor > 0 {
                        let prev = s.prev_boundary(s.cursor);
                        s.buffer.replace_range(prev..s.cursor, "");
                        s.cursor = prev;
                        s.anchor = prev;
                    }
                    s.marked = None;
                }
                cx.stop_propagation();
                cx.notify();
            }
            // Delete edits text, never deletes the node mid-edit.
            "delete" => {
                if let Some(s) = &mut self.text_edit {
                    s.push_undo();
                    if !s.delete_selection() && s.cursor < s.buffer.len() {
                        let next = s.next_boundary(s.cursor);
                        s.buffer.replace_range(s.cursor..next, "");
                    }
                    s.marked = None;
                }
                cx.stop_propagation();
                cx.notify();
            }
            "left" | "arrowleft" => {
                if let Some(s) = &mut self.text_edit {
                    let (a, b) = s.selection_range();
                    let to = if !m.shift && a != b {
                        a
                    } else {
                        s.prev_boundary(s.cursor)
                    };
                    s.move_cursor(to, m.shift);
                }
                cx.stop_propagation();
                cx.notify();
            }
            "right" | "arrowright" => {
                if let Some(s) = &mut self.text_edit {
                    let (a, b) = s.selection_range();
                    let to = if !m.shift && a != b {
                        b
                    } else {
                        s.next_boundary(s.cursor)
                    };
                    s.move_cursor(to, m.shift);
                }
                cx.stop_propagation();
                cx.notify();
            }
            "home" => {
                if let Some(s) = &mut self.text_edit {
                    s.move_cursor(0, m.shift);
                }
                cx.stop_propagation();
                cx.notify();
            }
            "end" => {
                if let Some(s) = &mut self.text_edit {
                    let end = s.buffer.len();
                    s.move_cursor(end, m.shift);
                }
                cx.stop_propagation();
                cx.notify();
            }
            "a" if ctrl => {
                if let Some(s) = &mut self.text_edit {
                    s.anchor = 0;
                    s.cursor = s.buffer.len();
                }
                cx.stop_propagation();
                cx.notify();
            }
            // OS clipboard plain text (node clipboard stays outside).
            "c" if ctrl => {
                if let Some(s) = &self.text_edit {
                    let text = s.selected_text();
                    if !text.is_empty() {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                }
                cx.stop_propagation();
            }
            "x" if ctrl => {
                let mut cut = String::new();
                if let Some(s) = &mut self.text_edit {
                    cut = s.selected_text();
                    if !cut.is_empty() {
                        s.push_undo();
                        s.delete_selection();
                        s.marked = None;
                    }
                }
                if !cut.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(cut));
                }
                cx.stop_propagation();
                cx.notify();
            }
            "v" if ctrl => {
                if let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) {
                    // Normalise CRLF/CR paste to LF, drop other controls.
                    let text: String = text
                        .replace("\r\n", "\n")
                        .replace('\r', "\n")
                        .chars()
                        .filter(|c| !c.is_control() || *c == '\n')
                        .collect();
                    if let Some(s) = &mut self.text_edit {
                        s.push_undo();
                        s.marked = None;
                        s.insert(&text);
                    }
                }
                cx.stop_propagation();
                cx.notify();
            }
            // Session undo/redo: document history untouched mid-edit.
            "z" if ctrl && m.shift => {
                if let Some(s) = &mut self.text_edit {
                    s.session_redo();
                }
                cx.stop_propagation();
                cx.notify();
            }
            "z" if ctrl => {
                if let Some(s) = &mut self.text_edit {
                    s.session_undo();
                }
                cx.stop_propagation();
                cx.notify();
            }
            "y" if ctrl => {
                if let Some(s) = &mut self.text_edit {
                    s.session_redo();
                }
                cx.stop_propagation();
                cx.notify();
            }
            // Other Ctrl/Alt combos stay with the session: swallow so
            // they cannot mutate the doc or switch tools mid-edit.
            _ if ctrl || m.alt => {
                cx.stop_propagation();
            }
            // Plain character: let it propagate; platform inserts via
            // replace_text_in_range. Returning true still blocks the
            // canvas tool shortcuts in on_key_down.
            _ => {}
        }
        true
    }

    /// Editor overlay element, or None when not editing. Renders the
    /// buffer (not the document text) with selection highlight and a
    /// cursor bar, scaled by zoom.
    pub(crate) fn render_text_editor(&self) -> Option<impl IntoElement> {
        let session = self.text_edit.as_ref()?;
        let node = self.doc.find(session.id)?;
        let (sx, sy, w, h) = self.text_editor_rect()?;
        let zoom = self.zoom;
        let (sel_a, sel_b) = session.selection_range();
        let font = (node.font_size * zoom).max(1.0);

        // Build line rows of spans: plain / selected / cursor bar.
        let mut rows: Vec<Div> = Vec::new();
        let mut offset = 0usize;
        for line in session.buffer.split('\n') {
            let line_start = offset;
            let line_end = offset + line.len();
            offset = line_end + 1;
            let mut row = div().flex().flex_row().items_center().h(px(font * 1.3));
            let mut pos = line_start;
            let push_span =
                |row: Div, from: usize, to: usize, selected: bool, marked: bool| -> Div {
                    if from >= to {
                        return row;
                    }
                    let mut span = div().child(session.buffer[from..to].to_string());
                    if selected {
                        span = span.bg(rgb(0x0d99ff)).text_color(rgb(0xffffff));
                    }
                    if marked {
                        // IME preedit: underlined, not yet final text.
                        span = span.underline();
                    }
                    row.child(span)
                };
            // Segments split at selection bounds and cursor.
            let mut cuts = vec![line_start, line_end];
            let marked = session.marked.clone().unwrap_or(0..0);
            for cut in [sel_a, sel_b, session.cursor, marked.start, marked.end] {
                if cut > line_start && cut < line_end {
                    cuts.push(cut);
                }
            }
            cuts.sort_unstable();
            cuts.dedup();
            for pair in cuts.windows(2) {
                let (from, to) = (pair[0], pair[1]);
                if session.cursor == from && sel_a == sel_b {
                    row = row.child(div().w(px(1.5)).h(px(font)).bg(rgb(ACCENT)).flex_shrink_0());
                }
                let selected = from >= sel_a && to <= sel_b && sel_a != sel_b;
                let is_marked = from >= marked.start && to <= marked.end && !marked.is_empty();
                row = push_span(row, from, to, selected, is_marked);
                pos = to;
            }
            if session.cursor == line_end && sel_a == sel_b {
                row = row.child(div().w(px(1.5)).h(px(font)).bg(rgb(ACCENT)).flex_shrink_0());
            }
            let _ = pos;
            rows.push(row);
        }

        Some(
            div()
                .id("text-editor")
                .absolute()
                .left(px(sx - 2.0))
                .top(px(sy - 2.0))
                .w(px((w + 4.0).max(40.0)))
                .min_h(px((h + 4.0).max(font * 1.3)))
                .px(px(2.0))
                .border_1()
                .border_color(rgb(ACCENT))
                .bg(rgb(BG_APP))
                .text_size(px(font))
                .text_color(to_gpui(node.fill))
                .children(rows)
                .test_support(),
        )
    }
}

// ---------------------------------------------------------------------------
// Native text input / IME (PR #10). Registered during canvas paint
// while editing; inactive (accepts_text_input=false) otherwise, so
// canvas shortcuts and the internal node clipboard keep working.
// All platform ranges are UTF-16; buffer ranges are bytes snapped
// to grapheme boundaries.
// ---------------------------------------------------------------------------

impl EntityInputHandler for CraftApp {
    fn accepts_text_input(&self, _window: &mut Window, _cx: &mut Context<Self>) -> bool {
        self.text_edit.is_some()
    }

    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let s = self.text_edit.as_ref()?;
        let start = s.snap_boundary(utf16_to_byte(&s.buffer, range_utf16.start));
        let end = s.snap_boundary(utf16_to_byte(&s.buffer, range_utf16.end));
        let (start, end) = (start.min(end), start.max(end));
        *adjusted_range = Some(range_to_utf16(&s.buffer, start..end));
        Some(s.buffer[start..end].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let s = self.text_edit.as_ref()?;
        let (a, b) = s.selection_range();
        Some(UTF16Selection {
            range: range_to_utf16(&s.buffer, a..b),
            reversed: s.cursor < s.anchor,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        let s = self.text_edit.as_ref()?;
        s.marked.clone().map(|r| range_to_utf16(&s.buffer, r))
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(s) = &mut self.text_edit {
            s.marked = None;
        }
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = &mut self.text_edit else {
            return;
        };
        let target = match range_utf16 {
            Some(r) => {
                let a = s.snap_boundary(utf16_to_byte(&s.buffer, r.start));
                let b = s.snap_boundary(utf16_to_byte(&s.buffer, r.end));
                a.min(b)..a.max(b)
            }
            // No explicit range: replace composition if present,
            // else the selection (platform commit semantics).
            None => s.marked.clone().unwrap_or_else(|| {
                let (a, b) = s.selection_range();
                a..b
            }),
        };
        s.push_undo();
        s.buffer.replace_range(target.clone(), text);
        s.cursor = target.start + text.len();
        s.anchor = s.cursor;
        s.marked = None;
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = &mut self.text_edit else {
            return;
        };
        let was_composing = s.marked.is_some();
        let target = match range_utf16 {
            Some(r) => {
                let a = s.snap_boundary(utf16_to_byte(&s.buffer, r.start));
                let b = s.snap_boundary(utf16_to_byte(&s.buffer, r.end));
                a.min(b)..a.max(b)
            }
            None => s.marked.clone().unwrap_or_else(|| {
                let (a, b) = s.selection_range();
                a..b
            }),
        };
        // Composition updates coalesce: only the first preedit of a
        // composition records a session-undo entry.
        if !was_composing {
            s.push_undo();
        }
        s.buffer.replace_range(target.clone(), new_text);
        let marked_end = target.start + new_text.len();
        s.marked = if new_text.is_empty() {
            None
        } else {
            Some(target.start..marked_end)
        };
        match new_selected_range {
            // Relative to the marked text start, in UTF-16 units.
            Some(sel) => {
                let a = utf16_to_byte(new_text, sel.start) + target.start;
                let b = utf16_to_byte(new_text, sel.end) + target.start;
                s.anchor = s.snap_boundary(a.min(marked_end));
                s.cursor = s.snap_boundary(b.min(marked_end));
            }
            None => {
                s.cursor = marked_end;
                s.anchor = marked_end;
            }
        }
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // Candidate-window anchor from the actual shaped layout
        // (PR #13, replaces the monospace estimate): x of the range
        // start on its line, y of that line, both zoom-scaled.
        let (sx, sy, _w, _h) = self.text_editor_rect()?;
        let (ox, oy, _, _) = self.canvas_rect.get();
        let s = self.text_edit.as_ref()?;
        let node = self.doc.find(s.id)?;
        let byte = utf16_to_byte(&s.buffer, range_utf16.start).min(s.buffer.len());
        let line_start = s.buffer[..byte].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let line_end = s.buffer[byte..]
            .find('\n')
            .map(|i| byte + i)
            .unwrap_or(s.buffer.len());
        let line_no = s.buffer[..line_start].matches('\n').count() as f32;
        let font = (node.font_size * self.zoom).max(1.0);
        let shaped = self.shape_editor_line(window, &s.buffer[line_start..line_end], font);
        let x = ox + sx + f32p(shaped.x_for_index(byte - line_start));
        let y = oy + sy + line_no * font * 1.3;
        Some(Bounds::new(
            point(px(x), px(y)),
            size(px(font * 0.55), px(font * 1.3)),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let (ox, oy, _, _) = self.canvas_rect.get();
        let byte = self.text_offset_at(window, f32p(point.x) - ox, f32p(point.y) - oy)?;
        let s = self.text_edit.as_ref()?;
        Some(byte_to_utf16(&s.buffer, byte))
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(s) = &mut self.text_edit {
            let a = s.snap_boundary(utf16_to_byte(&s.buffer, range_utf16.start));
            let b = s.snap_boundary(utf16_to_byte(&s.buffer, range_utf16.end));
            s.anchor = a;
            s.cursor = b;
        }
        cx.notify();
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        self.text_edit
            .as_ref()
            .map(|s| byte_to_utf16(&s.buffer, s.buffer.len()))
    }
}
