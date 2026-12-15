//! Inline (on-canvas) text editing session.
//!
//! Kit evaluation (PR #9): GPUI Kit ships a full `component::input`
//! entity (`Input`/`InputState`) suited to chrome fields, but it owns
//! its own focus/blur/commit lifecycle and fixed field chrome, which
//! fights the canvas overlay (zoom-scaled font, click-outside commit,
//! Escape cancel, single undo transaction spanning node creation).
//! So the canvas editor is a small buffer here, fed exclusively by
//! platform-provided `keystroke.key_char` text — never a manual
//! keycode->char map — leaving PR #10 a clean seam to swap in the
//! native `EntityInputHandler`/IME path without changing the
//! commit/cancel/transaction lifecycle below.
//!
//! The document is not mutated while editing: the overlay renders
//! `buffer`, commit applies it once, cancel drops it. That is what
//! makes one editing session exactly one undo entry.

#[allow(unused_imports)]
use crate::*;
use gpui::TestSupportExt;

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
    fn prev_boundary(&self, from: usize) -> usize {
        self.buffer[..from]
            .char_indices()
            .last()
            .map(|(i, _)| i)
            .unwrap_or(0)
    }
    fn next_boundary(&self, from: usize) -> usize {
        self.buffer[from..]
            .char_indices()
            .nth(1)
            .map(|(i, _)| from + i)
            .unwrap_or(self.buffer.len())
    }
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
        });
        self.status = "Editing text — Enter/click outside to commit, Esc to cancel".to_string();
        cx.notify();
    }

    /// Commit: apply buffer once. One undo entry for the whole
    /// session (creation included for new nodes); unchanged or
    /// empty-new sessions record nothing.
    pub(crate) fn commit_text_edit(&mut self, cx: &mut Context<Self>) {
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

    /// Returns true when the key was consumed by the editor (so tool
    /// shortcuts like V/F/R/O/T type instead of switching tools).
    pub(crate) fn text_edit_key_down(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        if self.text_edit.is_none() {
            return false;
        }
        let m = &ev.keystroke.modifiers;
        let ctrl = m.control || m.platform;
        let key = ev.keystroke.key.as_str();
        match key {
            "escape" => self.cancel_text_edit(cx),
            "enter" if !m.shift => self.commit_text_edit(cx),
            "enter" => {
                if let Some(s) = &mut self.text_edit {
                    s.insert("\n");
                }
                cx.notify();
            }
            "backspace" => {
                if let Some(s) = &mut self.text_edit {
                    if !s.delete_selection() && s.cursor > 0 {
                        let prev = s.prev_boundary(s.cursor);
                        s.buffer.replace_range(prev..s.cursor, "");
                        s.cursor = prev;
                        s.anchor = prev;
                    }
                }
                cx.notify();
            }
            "delete" => {
                if let Some(s) = &mut self.text_edit {
                    if !s.delete_selection() && s.cursor < s.buffer.len() {
                        let next = s.next_boundary(s.cursor);
                        s.buffer.replace_range(s.cursor..next, "");
                    }
                }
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
                cx.notify();
            }
            "home" => {
                if let Some(s) = &mut self.text_edit {
                    s.move_cursor(0, m.shift);
                }
                cx.notify();
            }
            "end" => {
                if let Some(s) = &mut self.text_edit {
                    let end = s.buffer.len();
                    s.move_cursor(end, m.shift);
                }
                cx.notify();
            }
            "a" if ctrl => {
                if let Some(s) = &mut self.text_edit {
                    s.anchor = 0;
                    s.cursor = s.buffer.len();
                }
                cx.notify();
            }
            // Ctrl combos (undo/save/...) stay with the editor session:
            // swallow them so they cannot mutate the doc mid-edit.
            // OS clipboard is PR #10.
            _ if ctrl => {}
            "space" | " " => {
                if let Some(s) = &mut self.text_edit {
                    s.insert(" ");
                }
                cx.notify();
            }
            _ => {
                // Platform-provided character text only (IME seam).
                if let Some(text) = &ev.keystroke.key_char {
                    if !text.is_empty() && !text.chars().any(|c| c.is_control()) {
                        if let Some(s) = &mut self.text_edit {
                            s.insert(text);
                        }
                        cx.notify();
                    }
                }
            }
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
            let push_span = |row: Div, from: usize, to: usize, selected: bool| -> Div {
                if from >= to {
                    return row;
                }
                let mut span = div().child(session.buffer[from..to].to_string());
                if selected {
                    span = span.bg(rgb(0x0d99ff)).text_color(rgb(0xffffff));
                }
                row.child(span)
            };
            // Segments split at selection bounds and cursor.
            let mut cuts = vec![line_start, line_end];
            for cut in [sel_a, sel_b, session.cursor] {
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
                row = push_span(row, from, to, selected);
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
