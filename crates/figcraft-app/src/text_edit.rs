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
use std::ops::{Deref, DerefMut, Range};

pub(crate) struct TextEditSession {
    pub(crate) id: u64,
    pub(crate) original: String,
    /// Shared input primitive (buffer/cursor/selection/marked/undo).
    pub(crate) input: TextInput,
    /// Node was created by this session (T tool): cancel removes it,
    /// commit's undo snapshot predates its creation.
    pub(crate) is_new: bool,
    /// Cache text node inside an instance (RFC 0002 §9, PR32):
    /// commit writes a Text override on the owning instance
    /// instead of mutating the cache node; empty text is a valid
    /// override and never deletes anything.
    pub(crate) is_override: bool,
    /// `(owner, path)` captured when the session opened (Sol PR32
    /// P2): commit writes here, never to whatever node the
    /// selection points at when the session ends. `Some` iff
    /// `is_override`.
    pub(crate) override_target: Option<(u64, Vec<OverrideSegment>)>,
    /// Document before the session (before creation when
    /// `is_new`). `None` for cache/override sessions (Sol PR32):
    /// their commit goes through `apply_cache_override_at`, which
    /// takes its own pre-commit snapshot, so retaining an opening
    /// deep clone of the whole document for the session's lifetime
    /// would double the expanded-text footprint for nothing.
    /// `Some` exactly for authored sessions, whose commit pushes
    /// this as the one undo entry.
    pub(crate) snapshot: Option<Document>,
}

impl Deref for TextEditSession {
    type Target = TextInput;
    fn deref(&self) -> &TextInput {
        &self.input
    }
}
impl DerefMut for TextEditSession {
    fn deref_mut(&mut self) -> &mut TextInput {
        &mut self.input
    }
}

impl CraftApp {
    /// Authored text session: `snapshot` is the pre-session (or
    /// pre-creation) document the commit records as its undo
    /// entry. Cache text must use
    /// [`CraftApp::begin_cache_text_edit`] instead, which takes
    /// no snapshot at all (Sol PR32).
    pub(crate) fn begin_text_edit(
        &mut self,
        id: u64,
        is_new: bool,
        snapshot: Document,
        cx: &mut Context<Self>,
    ) {
        self.begin_text_edit_inner(id, is_new, Some(snapshot), cx);
    }

    /// Cache text session inside an instance (Sol PR32): captures
    /// only the override identity `(owner, path)` and the text.
    /// No document snapshot is cloned or retained — the override
    /// commit transaction snapshots at commit time, and only if
    /// the buffer actually changed.
    pub(crate) fn begin_cache_text_edit(&mut self, id: u64, cx: &mut Context<Self>) {
        self.begin_text_edit_inner(id, false, None, cx);
    }

    fn begin_text_edit_inner(
        &mut self,
        id: u64,
        is_new: bool,
        snapshot: Option<Document>,
        cx: &mut Context<Self>,
    ) {
        if self.in_master() {
            self.status = "Master text is edited in Properties (double-click the text)".to_string();
            cx.notify();
            return;
        }
        let Some(node) = self.doc.find(id) else {
            return;
        };
        if node.kind != NodeKind::Text || node.instance.is_some() {
            return;
        }
        // Cache text edits through an override on the owning
        // instance (§9); plain text edits the node itself.
        let override_target = self.doc.cache_override_path(id);
        let is_override = override_target.is_some();
        if snapshot.is_none() && !is_override {
            // Cache entry point on an authored node: there is no
            // opening snapshot to record at commit, so refuse to
            // open a session that could not undo correctly.
            return;
        }
        let original = node.text.clone();
        self.selection = vec![id];
        self.text_edit = Some(TextEditSession {
            id,
            input: TextInput::new(original.clone()),
            original,
            is_new: is_new && !is_override,
            is_override,
            override_target,
            // Even if an authored entry point was handed a cache
            // node, never retain the clone for an override
            // session (Sol PR32).
            snapshot: if is_override { None } else { snapshot },
        });
        self.status = if is_override {
            "Editing instance text override — Enter/click outside to commit, Esc to cancel"
                .to_string()
        } else {
            "Editing text — Enter/click outside to commit, Esc to cancel".to_string()
        };
        cx.notify();
    }

    /// Commit: apply buffer once. One undo entry for the whole
    /// session (creation included for new nodes); unchanged or
    /// empty-new sessions record nothing.
    ///
    /// Text growth is transactional (Dot PR29 P2): caps are
    /// validated (inside `set_text`) and the document must
    /// resolve before history is recorded. On refusal this
    /// returns false with the session still open and the
    /// document, selection, and history exactly as they were, so
    /// the user can shorten the text or cancel; callers that
    /// commit before another action must not proceed on false.
    pub(crate) fn commit_text_edit(&mut self, cx: &mut Context<Self>) -> bool {
        // Flush any live IME composition: marked text becomes final
        // (chrome actions commit through here, so no preedit is lost
        // or left dangling). A refused commit restores the marked
        // range (Dot PR29 P3): the session stays open, so the
        // composition must survive exactly as it was.
        let marked = self.text_edit.as_mut().and_then(|s| s.marked.take());
        let Some(session) = self.text_edit.as_ref() else {
            return true;
        };
        if session.is_new && session.buffer.is_empty() {
            let session = self.text_edit.take().unwrap();
            self.doc.remove(session.id);
            self.prune_selection();
            self.status = "Text cancelled (empty)".to_string();
        } else if session.buffer != session.original || session.is_new {
            let id = session.id;
            let buffer = session.buffer.clone();
            if session.is_override {
                // One Text override, one undo (§9), addressed to
                // the owner/path captured at session start (Sol
                // PR32 P2) — selection may have moved since. The
                // session snapshot predates the edit and the
                // document was not mutated while editing, so
                // apply_cache_override_at's own snapshot is that
                // same pre-edit state. That call is the measured
                // transaction (Sol PR32): it resolves with the
                // paint measurer before recording history, and
                // only on success does this session close; on
                // refusal the buffer and marked range below are
                // preserved exactly and no history is recorded.
                let Some((owner, path)) = session.override_target.clone() else {
                    // Unreachable by construction (is_override is
                    // derived from the captured target); refuse
                    // rather than guess a node from selection.
                    if let Some(s) = &mut self.text_edit {
                        s.marked = marked;
                    }
                    self.status =
                        "Text override refused: session target lost — Esc to cancel".to_string();
                    cx.notify();
                    return false;
                };
                if !self.apply_cache_override_at(owner, &path, OverrideValue::Text(buffer), "Text")
                {
                    if let Some(s) = &mut self.text_edit {
                        s.marked = marked;
                    }
                    self.status =
                        "Text override refused: component caps exceeded — shorten the text or Esc to cancel"
                            .to_string();
                    cx.notify();
                    return false;
                }
                // Measured resolve already succeeded inside the
                // transaction; no post-commit relayout whose
                // failure would be ignored over a closed editor.
                self.text_edit = None;
                self.selection = vec![id];
                self.prune_selection();
                self.status = "Text override committed".to_string();
                cx.notify();
                return true;
            }
            let pre_commit = self.doc.clone();
            if !self.doc.set_text(id, &buffer) {
                if let Some(s) = &mut self.text_edit {
                    s.marked = marked;
                }
                self.status =
                    "Text refused: component caps exceeded — shorten the text or Esc to cancel"
                        .to_string();
                cx.notify();
                return false;
            }
            // Hug container resizes once on commit (RFC §7), one
            // undo. A refused resolve rolls the whole edit back
            // rather than recording history over stale cache.
            if !self.relayout(cx) {
                self.doc = pre_commit;
                if let Some(s) = &mut self.text_edit {
                    s.marked = marked;
                }
                self.status =
                    "Text refused: resolve failed (component caps or id allocator) — Esc to cancel"
                        .to_string();
                cx.notify();
                return false;
            }
            let session = self.text_edit.take().unwrap();
            // Authored sessions carry their opening snapshot;
            // `pre_commit` is the same pre-edit state for an
            // existing node and only stands in if that invariant
            // was somehow broken, so history is never lost.
            self.history
                .push_snapshot(session.snapshot.unwrap_or(pre_commit));
            self.status = "Text committed".to_string();
            cx.notify();
            return true;
        } else {
            self.text_edit = None;
            self.status = "Text unchanged".to_string();
        }
        // Hug container resizes once on commit (RFC §7), one undo.
        self.relayout(cx);
        cx.notify();
        true
    }

    /// Finish any inline session before a chrome/target-navigation
    /// action moves selection or mutates the instance (Sol PR32
    /// P2). Returns false when the commit was refused: the session
    /// stays open and the caller must not proceed.
    pub(crate) fn finish_inline_edit(&mut self, cx: &mut Context<Self>) -> bool {
        if self.text_edit.is_some() && !self.commit_text_edit(cx) {
            cx.notify();
            return false;
        }
        true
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
    pub(crate) fn shape_editor_line(
        &self,
        window: &Window,
        line: &str,
        font_px: f32,
    ) -> gpui::ShapedLine {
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
                    s.input.backspace();
                }
                cx.stop_propagation();
                cx.notify();
            }
            // Delete edits text, never deletes the node mid-edit.
            "delete" => {
                if let Some(s) = &mut self.text_edit {
                    s.input.delete_forward();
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
// Native text input / IME (PR #10 canvas, PR #17 Properties fields).
// One EntityInputHandler for the app, dispatched to whichever input
// is active: the canvas session wins, else the active Properties
// field. Registration happens during paint (canvas editor rect /
// field bounds), inactive otherwise so canvas shortcuts and the
// internal node clipboard keep working. All platform ranges are
// UTF-16; buffer ranges are bytes snapped to grapheme boundaries.
// ---------------------------------------------------------------------------

impl CraftApp {
    pub(crate) fn active_input(&self) -> Option<&TextInput> {
        if let Some(s) = &self.text_edit {
            return Some(&s.input);
        }
        self.active_field.map(|id| &self.fields[id.idx()].input)
    }
    pub(crate) fn active_input_mut(&mut self) -> Option<&mut TextInput> {
        if self.text_edit.is_some() {
            return self.text_edit.as_mut().map(|s| &mut s.input);
        }
        match self.active_field {
            Some(id) => Some(&mut self.fields[id.idx()].input),
            None => None,
        }
    }
    /// Text destined for a Properties field is single-line and, for
    /// numeric/hex fields, restricted to characters that can ever
    /// validate — IME/paste cannot smuggle in junk. Canvas text is
    /// untouched (multi-line).
    fn sanitize_incoming(&self, text: &str) -> String {
        if self.text_edit.is_some() {
            return text.to_string();
        }
        match self.active_field {
            Some(id) => sanitize_field_text(id, text),
            None => text.to_string(),
        }
    }
}

impl EntityInputHandler for CraftApp {
    fn accepts_text_input(&self, _window: &mut Window, _cx: &mut Context<Self>) -> bool {
        self.active_input().is_some()
    }

    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let (text, adjusted) = self.active_input()?.text_for_range_utf16(range_utf16);
        *adjusted_range = Some(adjusted);
        Some(text)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let (range, reversed) = self.active_input()?.selected_range_utf16();
        Some(UTF16Selection { range, reversed })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.active_input()?.marked_range_utf16()
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = self.active_input_mut() {
            input.marked = None;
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
        let raw_empty = text.is_empty();
        let text = self.sanitize_incoming(text);
        // A fully-rejected keystroke (e.g. "g" in a numeric field)
        // must not wipe the select-all buffer; genuine empty commits
        // (raw empty) still replace.
        if raw_empty || !text.is_empty() {
            if let Some(input) = self.active_input_mut() {
                input.replace_range_utf16(range_utf16, &text);
            }
        }
        self.clear_field_error();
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
        // Sanitising can shrink the marked text; the platform's
        // selected-range is then clamped inside replace_and_mark.
        let text = self.sanitize_incoming(new_text);
        if new_text.is_empty() || !text.is_empty() {
            if let Some(input) = self.active_input_mut() {
                input.replace_and_mark_utf16(range_utf16, &text, new_selected_range);
            }
        }
        self.clear_field_error();
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        if self.text_edit.is_none() {
            // Properties field: anchor at the field's painted bounds,
            // x from the shaped single line (14px = text_sm).
            let id = self.active_field?;
            let (fx, fy, _fw, fh) = self.fields[id.idx()].bounds.get();
            let buffer = self.fields[id.idx()].input.buffer.clone();
            let byte = utf16_to_byte(&buffer, range_utf16.start).min(buffer.len());
            let shaped = self.shape_editor_line(window, &buffer, 14.0);
            let x = fx + 8.0 + f32p(shaped.x_for_index(byte));
            return Some(Bounds::new(
                point(px(x), px(fy)),
                size(px(8.0), px(fh.max(20.0))),
            ));
        }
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
        if self.text_edit.is_none() {
            let id = self.active_field?;
            let (fx, _fy, _fw, _fh) = self.fields[id.idx()].bounds.get();
            let buffer = self.fields[id.idx()].input.buffer.clone();
            let shaped = self.shape_editor_line(window, &buffer, 14.0);
            let byte = shaped
                .closest_index_for_x(px(f32p(point.x) - fx - 8.0))
                .min(buffer.len());
            let input = &self.fields[id.idx()].input;
            return Some(byte_to_utf16(&buffer, input.snap_boundary(byte)));
        }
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
        if let Some(input) = self.active_input_mut() {
            input.set_selected_range_utf16(range_utf16);
        }
        cx.notify();
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        self.active_input().map(|i| i.length_utf16())
    }
}
