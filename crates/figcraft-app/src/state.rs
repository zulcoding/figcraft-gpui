#[allow(unused_imports)]
use crate::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Tool {
    Select,
    Frame,
    Rectangle,
    Ellipse,
    Text,
}

impl Tool {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Tool::Select => "Select",
            Tool::Frame => "Frame",
            Tool::Rectangle => "Rect",
            Tool::Ellipse => "Ellipse",
            Tool::Text => "Text",
        }
    }

    pub(crate) fn shortcut(&self) -> &'static str {
        match self {
            Tool::Select => "V",
            Tool::Frame => "F",
            Tool::Rectangle => "R",
            Tool::Ellipse => "O",
            Tool::Text => "T",
        }
    }

    pub(crate) fn kind(&self) -> Option<NodeKind> {
        match self {
            Tool::Frame => Some(NodeKind::Frame),
            Tool::Rectangle => Some(NodeKind::Rectangle),
            Tool::Ellipse => Some(NodeKind::Ellipse),
            Tool::Text => Some(NodeKind::Text),
            Tool::Select => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum FieldId {
    Name,
    Text,
    X,
    Y,
    W,
    H,
    Hex,
}

impl FieldId {
    pub(crate) fn idx(&self) -> usize {
        match self {
            FieldId::Name => 0,
            FieldId::Text => 1,
            FieldId::X => 2,
            FieldId::Y => 3,
            FieldId::W => 4,
            FieldId::H => 5,
            FieldId::Hex => 6,
        }
    }
}

pub(crate) struct TextField {
    pub(crate) buffer: String,
    pub(crate) focus: FocusHandle,
    pub(crate) active: bool,
}

impl TextField {
    pub(crate) fn new(cx: &mut App) -> Self {
        Self {
            buffer: String::new(),
            focus: cx.focus_handle(),
            active: false,
        }
    }
}

pub(crate) enum Drag {
    None,
    Pan {
        last: (f32, f32),
    },
    Create {
        kind: NodeKind,
        start: (f32, f32),
        cur: (f32, f32),
        snapshot: Document,
    },
    Move {
        start_world: (f32, f32),
        orig_bbox: Rect,
        snapshot: Document,
    },
    Resize {
        handle: Handle,
        orig: (f32, f32, f32, f32),
        start_world: (f32, f32),
        id: u64,
        snapshot: Document,
    },
    Marquee {
        start: (f32, f32),
        cur: (f32, f32),
    },
    /// Drag-selecting inside the inline text editor (PR #13): anchor
    /// stays in the session, cursor follows the pointer.
    TextSelect,
}

// ---------------------------------------------------------------------------
// Paint data (cloned into the canvas paint closure each frame)
// ---------------------------------------------------------------------------

pub(crate) struct CraftApp {
    pub(crate) focus_handle: FocusHandle,
    pub(crate) doc: Document,
    pub(crate) history: History,
    pub(crate) selection: Vec<u64>,
    /// Internal copy/paste clipboard (not the OS clipboard).
    pub(crate) clipboard: Clipboard,
    pub(crate) tool: Tool,
    pub(crate) pan: (f32, f32),
    pub(crate) zoom: f32,
    pub(crate) drag: Drag,
    pub(crate) space_held: bool,
    pub(crate) status: String,
    pub(crate) fields: [TextField; 7],
    pub(crate) active_field: Option<FieldId>,
    pub(crate) text_edit: Option<TextEditSession>,
    pub(crate) snap_enabled: bool,
    pub(crate) export_scale: f32,
    pub(crate) export_solid_bg: bool,
    pub(crate) guides: Vec<SnapGuide>,
    /// Last known canvas rect in window coords: (origin_x, origin_y, w, h).
    pub(crate) canvas_rect: Rc<Cell<(f32, f32, f32, f32)>>,
}

impl CraftApp {
    pub(crate) fn new(cx: &mut App) -> Self {
        // Starter content so the first open is not an empty canvas.
        let mut doc = Document::new();
        let frame = doc.create(NodeKind::Frame, 100.0, 80.0, 640.0, 480.0);
        doc.create_child(frame, NodeKind::Rectangle, 140.0, 120.0, 200.0, 140.0);
        doc.create_child(frame, NodeKind::Ellipse, 400.0, 140.0, 160.0, 160.0);
        let text = doc
            .create_child(frame, NodeKind::Text, 140.0, 320.0, 320.0, 40.0)
            .unwrap();
        doc.set_text(text, "Hello, Figcraft GPUI");

        Self::with_document(cx, doc, "Ready — drag on canvas to create, Ctrl+S to save")
    }

    pub(crate) fn with_document(cx: &mut App, doc: Document, status: &str) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            doc,
            history: History::new(),
            selection: Vec::new(),
            clipboard: Clipboard::default(),
            tool: Tool::Select,
            pan: (40.0, 20.0),
            zoom: 1.0,
            drag: Drag::None,
            space_held: false,
            status: status.to_string(),
            fields: std::array::from_fn(|_| TextField::new(cx)),
            active_field: None,
            text_edit: None,
            snap_enabled: true,
            export_scale: 2.0,
            export_solid_bg: false,
            guides: Vec::new(),
            canvas_rect: Rc::new(Cell::new((0.0, 0.0, 0.0, 0.0))),
        }
    }

    // -- coordinates ---------------------------------------------------------
    pub(crate) fn screen_to_world(&self, sx: f32, sy: f32) -> (f32, f32) {
        let (ox, oy, _, _) = self.canvas_rect.get();
        (
            (sx - ox - self.pan.0) / self.zoom,
            (sy - oy - self.pan.1) / self.zoom,
        )
    }
    pub(crate) fn world_to_screen(&self, wx: f32, wy: f32) -> (f32, f32) {
        (wx * self.zoom + self.pan.0, wy * self.zoom + self.pan.1)
    }
    pub(crate) fn single_selection(&self) -> Option<u64> {
        if self.selection.len() == 1 {
            let id = self.selection[0];
            if self.doc.find(id).is_some() {
                return Some(id);
            }
        }
        None
    }
    /// Selected ids with no selected ancestor (so a frame move does not
    /// move its already-selected children twice).
    pub(crate) fn top_level_selection(&self) -> Vec<u64> {
        self.selection
            .iter()
            .copied()
            .filter(|&id| {
                let mut cur = id;
                while let Some(parent) = self.doc.parent_id(cur) {
                    if self.selection.contains(&parent) {
                        return false;
                    }
                    cur = parent;
                }
                true
            })
            .collect()
    }
    pub(crate) fn set_tool(&mut self, tool: Tool, cx: &mut Context<Self>) {
        if self.text_edit.is_some() {
            self.commit_text_edit(cx);
        }
        self.tool = tool;
        self.status = format!("Tool: {}", tool.label());
        cx.notify();
    }
    pub(crate) fn prune_selection(&mut self) {
        self.selection.retain(|id| self.doc.find(*id).is_some());
    }
    pub(crate) fn delete_selection(&mut self, cx: &mut Context<Self>) {
        if self.selection.is_empty() {
            return;
        }
        self.history.commit(&self.doc);
        let ids = std::mem::take(&mut self.selection);
        let count = ids.len();
        for id in ids {
            self.doc.remove(id);
        }
        self.status = format!("Deleted {count} node(s)");
        cx.notify();
    }

    // -- duplicate / copy / paste / z-order / reparent ---------------------
    // Each mutating op snapshots once, so it is a single undo step;
    // no-op ops record no history entry.
    pub(crate) fn duplicate_selection(&mut self, cx: &mut Context<Self>) {
        let snapshot = self.doc.clone();
        let new_ids = self.doc.duplicate(&self.selection);
        if new_ids.is_empty() {
            self.status = "Nothing to duplicate".to_string();
        } else {
            self.history.push_snapshot(snapshot);
            self.status = format!("Duplicated {} node(s)", new_ids.len());
            self.selection = new_ids;
        }
        cx.notify();
    }
    pub(crate) fn copy_selection(&mut self, cx: &mut Context<Self>) {
        let clip = self.doc.copy(&self.selection);
        if clip.is_empty() {
            self.status = "Nothing to copy".to_string();
        } else {
            self.status = format!("Copied {} node(s)", clip.nodes.len());
            self.clipboard = clip;
        }
        cx.notify();
    }
    pub(crate) fn paste_clipboard(&mut self, cx: &mut Context<Self>) {
        if self.clipboard.is_empty() {
            self.status = "Clipboard is empty".to_string();
            cx.notify();
            return;
        }
        // Paste into a single selected Frame; a single non-frame
        // selection pastes as its sibling; otherwise root.
        let target = self.single_selection();
        let snapshot = self.doc.clone();
        let clip = self.clipboard.clone();
        let new_ids = self.doc.paste(&clip, target);
        if new_ids.is_empty() {
            self.status = "Nothing to paste".to_string();
        } else {
            self.history.push_snapshot(snapshot);
            self.status = format!("Pasted {} node(s)", new_ids.len());
            self.selection = new_ids;
        }
        cx.notify();
    }
    pub(crate) fn apply_z_order(&mut self, op: ZOrder, cx: &mut Context<Self>) {
        let snapshot = self.doc.clone();
        if self.doc.z_order(&self.selection, op) {
            self.history.push_snapshot(snapshot);
            self.status = match op {
                ZOrder::BringForward => "Brought forward".to_string(),
                ZOrder::SendBackward => "Sent backward".to_string(),
                ZOrder::BringToFront => "Brought to front".to_string(),
                ZOrder::SendToBack => "Sent to back".to_string(),
            };
        } else {
            self.status = "Already at the edge".to_string();
        }
        cx.notify();
    }
    /// Reparent every top-level selected node to `new_parent`
    /// (None = root), preserving world positions, as one undo step.
    /// Returns how many nodes actually moved.
    pub(crate) fn reparent_selection(
        &mut self,
        new_parent: Option<u64>,
        cx: &mut Context<Self>,
    ) -> usize {
        let roots = self.doc.top_level_ids(&self.selection);
        let snapshot = self.doc.clone();
        let mut moved = 0;
        for id in roots {
            if self.doc.reparent_node(id, new_parent, None) {
                moved += 1;
            }
        }
        if moved > 0 {
            self.history.push_snapshot(snapshot);
            self.status = format!("Reparented {moved} node(s)");
        } else {
            self.status = "Cannot reparent there".to_string();
        }
        cx.notify();
        moved
    }
    /// Layers "into frame": move the selection into the nearest
    /// usable Frame — a sibling frame of the first selected node if
    /// one exists, otherwise the first frame that is not selected,
    /// not a descendant of the selection, and not already the parent
    /// of every selected node. World positions are preserved.
    pub(crate) fn reparent_selection_into_frame(&mut self, cx: &mut Context<Self>) {
        let roots = self.doc.top_level_ids(&self.selection);
        let usable = |frame_id: u64| {
            !roots.contains(&frame_id)
                && !roots.iter().any(|&r| self.doc.is_descendant(r, frame_id))
                && !roots
                    .iter()
                    .all(|&r| self.doc.parent_id(r) == Some(frame_id))
        };
        let sibling_frame = roots.first().and_then(|&first| {
            let parent = self.doc.parent_id(first);
            let siblings: Vec<u64> = match parent {
                None => self.doc.nodes.iter().map(|n| n.id).collect(),
                Some(p) => self
                    .doc
                    .find(p)
                    .map(|n| n.children.iter().map(|c| c.id).collect())
                    .unwrap_or_default(),
            };
            siblings.into_iter().find(|&id| {
                id != first
                    && self.doc.find(id).map(|n| n.kind) == Some(NodeKind::Frame)
                    && usable(id)
            })
        });
        let target = sibling_frame.or_else(|| {
            self.doc
                .flatten()
                .iter()
                .find(|n| n.kind == NodeKind::Frame && usable(n.id))
                .map(|n| n.id)
        });
        match target {
            Some(frame_id) => {
                self.reparent_selection(Some(frame_id), cx);
            }
            None => {
                self.status = "No frame to move into".to_string();
                cx.notify();
            }
        }
    }
    /// Layers "out": move each top-level selected node to its
    /// grandparent (or root), preserving world positions.
    pub(crate) fn reparent_selection_out(&mut self, cx: &mut Context<Self>) {
        let roots = self.doc.top_level_ids(&self.selection);
        let snapshot = self.doc.clone();
        let mut moved = 0;
        for id in roots {
            let Some(parent) = self.doc.parent_id(id) else {
                continue;
            };
            let grandparent = self.doc.parent_id(parent);
            if self.doc.reparent_node(id, grandparent, None) {
                moved += 1;
            }
        }
        if moved > 0 {
            self.history.push_snapshot(snapshot);
            self.status = format!("Moved {moved} node(s) out");
        } else {
            self.status = "Already at top level".to_string();
        }
        cx.notify();
    }
    pub(crate) fn align_selection(&mut self, align: Align, cx: &mut Context<Self>) {
        let snapshot = self.doc.clone();
        if self.doc.align(&self.selection, align) {
            self.history.push_snapshot(snapshot);
            self.status = format!("Aligned {align:?}");
        } else {
            self.status = "Align needs 2+ nodes or a node in a frame".to_string();
        }
        cx.notify();
    }
    pub(crate) fn distribute_selection(&mut self, dir: Distribute, cx: &mut Context<Self>) {
        let snapshot = self.doc.clone();
        if self.doc.distribute(&self.selection, dir) {
            self.history.push_snapshot(snapshot);
            self.status = format!("Distributed {dir:?}");
        } else {
            self.status = "Distribute needs 3+ nodes".to_string();
        }
        cx.notify();
    }
    /// Snap targets: every node except the selection and its
    /// descendants (selected objects never snap to themselves).
    pub(crate) fn snap_targets(&self) -> Vec<Rect> {
        let roots = self.top_level_selection();
        self.doc
            .flatten()
            .iter()
            .filter(|n| {
                !roots.contains(&n.id) && !roots.iter().any(|&r| self.doc.is_descendant(r, n.id))
            })
            .map(|n| (n.x, n.y, n.w, n.h))
            .collect()
    }
    pub(crate) fn selection_bbox(&self) -> Option<Rect> {
        let rects: Vec<Rect> = self
            .top_level_selection()
            .iter()
            .filter_map(|id| self.doc.find(*id).map(|n| (n.x, n.y, n.w, n.h)))
            .collect();
        selection_bbox(&rects)
    }
    pub(crate) fn undo(&mut self, cx: &mut Context<Self>) {
        // Mid-edit undo is session-local; document history is only
        // touched by the single commit entry.
        if self.text_edit.is_some() {
            if let Some(s) = &mut self.text_edit {
                s.session_undo();
            }
            cx.notify();
            return;
        }
        if self.history.undo(&mut self.doc) {
            self.prune_selection();
            self.status = "Undo".to_string();
        } else {
            self.status = "Nothing to undo".to_string();
        }
        cx.notify();
    }
    pub(crate) fn redo(&mut self, cx: &mut Context<Self>) {
        if self.text_edit.is_some() {
            if let Some(s) = &mut self.text_edit {
                s.session_redo();
            }
            cx.notify();
            return;
        }
        if self.history.redo(&mut self.doc) {
            self.prune_selection();
            self.status = "Redo".to_string();
        } else {
            self.status = "Nothing to redo".to_string();
        }
        cx.notify();
    }
    pub(crate) fn nudge(&mut self, dx: f32, dy: f32, big: bool, cx: &mut Context<Self>) {
        if self.selection.is_empty() {
            return;
        }
        let step = if big { 10.0 } else { 1.0 };
        self.history.commit(&self.doc);
        for id in self.top_level_selection() {
            self.doc.move_node(id, dx * step, dy * step);
        }
        self.status = format!("Moved by ({:.0}, {:.0})", dx * step, dy * step);
        cx.notify();
    }
    pub(crate) fn zoom_at(&mut self, cx: f32, cy: f32, factor: f32) {
        let old = self.zoom;
        let new = (old * factor).clamp(0.1, 8.0);
        let r = new / old;
        self.pan.0 = cx - (cx - self.pan.0) * r;
        self.pan.1 = cy - (cy - self.pan.1) * r;
        self.zoom = new;
    }
    pub(crate) fn zoom_centered(&mut self, factor: f32, cx: &mut Context<Self>) {
        let (_, _, w, h) = self.canvas_rect.get();
        self.zoom_at(w / 2.0, h / 2.0, factor);
        self.status = format!("Zoom {:.0}%", self.zoom * 100.0);
        cx.notify();
    }
    pub(crate) fn field_value(&self, id: FieldId) -> String {
        let Some(sel) = self.single_selection() else {
            return String::new();
        };
        let Some(n) = self.doc.find(sel) else {
            return String::new();
        };
        match id {
            FieldId::Name => n.name.clone(),
            FieldId::Text => n.text.clone(),
            FieldId::X => fmt_num(n.x),
            FieldId::Y => fmt_num(n.y),
            FieldId::W => fmt_num(n.w),
            FieldId::H => fmt_num(n.h),
            FieldId::Hex => n.fill.to_hex(),
        }
    }
    pub(crate) fn activate_field(
        &mut self,
        id: FieldId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.text_edit.is_some() {
            self.commit_text_edit(cx);
        }
        if let Some(active) = self.active_field {
            if active != id {
                self.commit_field(active);
            }
        }
        let value = self.field_value(id);
        let focus = self.fields[id.idx()].focus.clone();
        self.fields[id.idx()].buffer = value;
        self.fields[id.idx()].active = true;
        self.active_field = Some(id);
        window.focus(&focus, cx);
        cx.notify();
    }
    pub(crate) fn commit_field(&mut self, id: FieldId) {
        let buffer = self.fields[id.idx()].buffer.clone();
        self.fields[id.idx()].active = false;
        if self.active_field == Some(id) {
            self.active_field = None;
        }
        let Some(sel) = self.single_selection() else {
            return;
        };
        match id {
            FieldId::Name => {
                let name = buffer.trim();
                if !name.is_empty() {
                    self.history.commit(&self.doc);
                    self.doc.set_name(sel, name);
                    self.status = format!("Renamed to \"{name}\"");
                }
            }
            FieldId::Text => {
                self.history.commit(&self.doc);
                self.doc.set_text(sel, &buffer);
            }
            FieldId::Hex => match Color::from_hex(&buffer) {
                Some(c) => {
                    self.history.commit(&self.doc);
                    self.doc.set_fill(sel, c);
                    self.status = format!("Fill {}", c.to_hex());
                }
                None => self.status = "Invalid hex colour (use #rrggbb)".to_string(),
            },
            FieldId::X | FieldId::Y | FieldId::W | FieldId::H => match buffer.parse::<f32>() {
                Ok(v) => {
                    if let Some(n) = self.doc.find(sel) {
                        let (mut x, mut y, mut w, mut h) = (n.x, n.y, n.w, n.h);
                        match id {
                            FieldId::X => x = v,
                            FieldId::Y => y = v,
                            FieldId::W => w = v,
                            FieldId::H => h = v,
                            _ => unreachable!(),
                        }
                        self.history.commit(&self.doc);
                        self.doc.set_rect(sel, x, y, w, h);
                    }
                }
                Err(_) => self.status = "Invalid number".to_string(),
            },
        }
    }
    pub(crate) fn field_key_down(
        &mut self,
        id: FieldId,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = ev.keystroke.key.as_str();
        match key {
            "backspace" | "delete" => {
                self.fields[id.idx()].buffer.pop();
                cx.notify();
            }
            "enter" => {
                self.commit_field(id);
                let root = self.focus_handle.clone();
                window.focus(&root, cx);
                cx.notify();
            }
            "escape" => {
                self.fields[id.idx()].active = false;
                self.active_field = None;
                let root = self.focus_handle.clone();
                window.focus(&root, cx);
                cx.notify();
            }
            _ => {
                if ev.keystroke.modifiers.control || ev.keystroke.modifiers.platform {
                    return;
                }
                if let Some(c) = &ev.keystroke.key_char {
                    if c.chars().count() == 1 {
                        self.fields[id.idx()].buffer.push_str(c);
                        cx.notify();
                    }
                }
            }
        }
    }
    pub(crate) fn on_key_down(
        &mut self,
        ev: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.text_edit_key_down(ev, cx) {
            return; // editor consumes keys; tool shortcuts type instead
        }
        if self.active_field.is_some() {
            return; // the focused field handles its own keys
        }
        let m = &ev.keystroke.modifiers;
        let ctrl = m.control || m.platform;
        let key = ev.keystroke.key.as_str();
        if m.alt && !ctrl {
            // Figma-style align shortcuts; Alt+G toggles snapping,
            // Alt+Shift+H/V distributes.
            match key {
                "a" => self.align_selection(Align::Left, cx),
                "d" => self.align_selection(Align::Right, cx),
                "w" => self.align_selection(Align::Top, cx),
                "s" => self.align_selection(Align::Bottom, cx),
                "h" if m.shift => self.distribute_selection(Distribute::Horizontal, cx),
                "v" if m.shift => self.distribute_selection(Distribute::Vertical, cx),
                "h" => self.align_selection(Align::CenterX, cx),
                "v" => self.align_selection(Align::CenterY, cx),
                "g" => {
                    self.snap_enabled = !self.snap_enabled;
                    self.guides.clear();
                    self.status =
                        format!("Snapping {}", if self.snap_enabled { "on" } else { "off" });
                    cx.notify();
                }
                _ => {}
            }
            return;
        }
        if ctrl {
            match key {
                "z" => {
                    if m.shift {
                        self.redo(cx);
                    } else {
                        self.undo(cx);
                    }
                }
                "y" => self.redo(cx),
                "s" => self.save(cx),
                // Ctrl+Shift+E = PNG; plain Ctrl+E = SVG. Some
                // layouts report Shift+E as "E".
                "e" | "E" => {
                    if m.shift || key == "E" {
                        self.export_png(cx);
                    } else {
                        self.export_svg(cx);
                    }
                }
                "o" => self.load(cx),
                "a" => {
                    self.selection = self.doc.flatten().iter().map(|n| n.id).collect();
                    self.status = format!("Selected {} nodes", self.selection.len());
                    cx.notify();
                }
                "d" => self.duplicate_selection(cx),
                "c" => self.copy_selection(cx),
                "v" => self.paste_clipboard(cx),
                // Shift+] may report as "}" on some layouts.
                "]" | "}" => {
                    if m.shift || key == "}" {
                        self.apply_z_order(ZOrder::BringToFront, cx);
                    } else {
                        self.apply_z_order(ZOrder::BringForward, cx);
                    }
                }
                "[" | "{" => {
                    if m.shift || key == "{" {
                        self.apply_z_order(ZOrder::SendToBack, cx);
                    } else {
                        self.apply_z_order(ZOrder::SendBackward, cx);
                    }
                }
                _ => {}
            }
            return;
        }
        match key {
            "delete" | "backspace" => self.delete_selection(cx),
            "v" => self.set_tool(Tool::Select, cx),
            "f" => self.set_tool(Tool::Frame, cx),
            "r" => self.set_tool(Tool::Rectangle, cx),
            "o" => self.set_tool(Tool::Ellipse, cx),
            "t" => self.set_tool(Tool::Text, cx),
            // GPUI on Linux reports the space key as "space", not " "
            // (gpui_platform_linux platform.rs: Keysym::space => "space").
            // Checking only " " meant Space-drag pan never engaged and the
            // drag moved the frame instead (MVP-2 live test).
            "space" | " " => {
                self.space_held = true;
                cx.notify();
            }
            "escape" => {
                self.selection.clear();
                cx.notify();
            }
            "up" | "arrowup" => self.nudge(0.0, -1.0, m.shift, cx),
            "down" | "arrowdown" => self.nudge(0.0, 1.0, m.shift, cx),
            "left" | "arrowleft" => self.nudge(-1.0, 0.0, m.shift, cx),
            "right" | "arrowright" => self.nudge(1.0, 0.0, m.shift, cx),
            _ => {}
        }
    }
    pub(crate) fn on_key_up(
        &mut self,
        ev: &KeyUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if (ev.keystroke.key == "space" || ev.keystroke.key == " ") && self.space_held {
            self.space_held = false;
            cx.notify();
        }
    }
}
