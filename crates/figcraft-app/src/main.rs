//! Figcraft-GPUI MVP — a Figma-like canvas app in Rust-only GPUI.
//!
//! No Electron, no webview, no JavaScript. The UI is drawn by GPUI
//! (GPU-accelerated, same framework as Zed / Discord's Phoenix client).
//! The document model lives in the `figcraft-doc` crate (pure Rust).

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use figcraft_doc::{
    clamp_point_to_rect, combine_clip, handle_position, hit_handle, normalize_rect, Color,
    Document, Handle, History, Node, NodeKind, Rect,
};
use gpui::{
    div, fill, point, prelude::*, px, quad, rgb, size, App, Bounds, ClickEvent, ContentMask,
    Context, Div, FocusHandle, Focusable, KeyDownEvent, KeyUpEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, Point, Render, Rgba, ScrollDelta,
    ScrollEvent, Stateful, Window, WindowBounds, WindowOptions,
};
use gpui_platform::application;

// ---------------------------------------------------------------------------
// Colours (dark Figma-like theme)
// ---------------------------------------------------------------------------

const BG_APP: u32 = 0x1e1e1e;
const BG_PANEL: u32 = 0x252525;
const BG_TOOLBAR: u32 = 0x2c2c2c;
const BG_FIELD: u32 = 0x27272a;
const BORDER: u32 = 0x3f3f46;
const TEXT: u32 = 0xe4e4e7;
const TEXT_MUTED: u32 = 0xa1a1aa;
const ACCENT: u32 = 0x0d99ff;

fn to_gpui(c: Color) -> Rgba {
    Rgba {
        r: c.r as f32 / 255.0,
        g: c.g as f32 / 255.0,
        b: c.b as f32 / 255.0,
        a: c.a as f32 / 255.0,
    }
}

fn f32p(v: Pixels) -> f32 {
    v / px(1.0)
}

fn pt(p: Point<Pixels>) -> (f32, f32) {
    (f32p(p.x), f32p(p.y))
}

fn fmt_num(v: f32) -> String {
    if v.fract() == 0.0 {
        format!("{:.0}", v)
    } else {
        format!("{:.1}", v)
    }
}

/// Normalise a drag rect to (x, y, w, h) with positive size.
/// Pure logic lives in figcraft-doc::geom so it is unit-tested there.
fn normalize(a: (f32, f32), b: (f32, f32)) -> Rect {
    normalize_rect(a, b)
}

// ---------------------------------------------------------------------------
// Tools, fields, drag state
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tool {
    Select,
    Frame,
    Rectangle,
    Ellipse,
    Text,
}

impl Tool {
    fn label(&self) -> &'static str {
        match self {
            Tool::Select => "Select",
            Tool::Frame => "Frame",
            Tool::Rectangle => "Rect",
            Tool::Ellipse => "Ellipse",
            Tool::Text => "Text",
        }
    }

    fn shortcut(&self) -> &'static str {
        match self {
            Tool::Select => "V",
            Tool::Frame => "F",
            Tool::Rectangle => "R",
            Tool::Ellipse => "O",
            Tool::Text => "T",
        }
    }

    fn kind(&self) -> Option<NodeKind> {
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
enum FieldId {
    Name,
    Text,
    X,
    Y,
    W,
    H,
    Hex,
}

impl FieldId {
    fn idx(&self) -> usize {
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

struct TextField {
    buffer: String,
    focus: FocusHandle,
    active: bool,
}

impl TextField {
    fn new(cx: &mut App) -> Self {
        Self {
            buffer: String::new(),
            focus: cx.focus_handle(),
            active: false,
        }
    }
}

enum Drag {
    None,
    Pan {
        last: (f32, f32),
    },
    Create {
        kind: NodeKind,
        start: (f32, f32),
        cur: (f32, f32),
    },
    Move {
        last_world: (f32, f32),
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
}

// ---------------------------------------------------------------------------
// Paint data (cloned into the canvas paint closure each frame)
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct PaintItem {
    id: u64,
    kind: NodeKind,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    fill: Rgba,
    /// Inherited clip from ancestor frames, in world coords.
    /// `None` = unclipped. Applied via GPUI `with_content_mask`.
    clip: Option<Rect>,
    /// True when ancestor clips intersect to nothing: paint nothing
    /// (selection outline is still drawn so the node stays selectable).
    clipped_out: bool,
}

#[derive(Clone)]
struct PaintData {
    items: Vec<PaintItem>,
    selection: Vec<u64>,
    pan: (f32, f32),
    zoom: f32,
    preview: Option<(NodeKind, (f32, f32, f32, f32))>,
    marquee: Option<(f32, f32, f32, f32)>,
}

// ---------------------------------------------------------------------------
// App state
// ---------------------------------------------------------------------------

struct CraftApp {
    focus_handle: FocusHandle,
    doc: Document,
    history: History,
    selection: Vec<u64>,
    tool: Tool,
    pan: (f32, f32),
    zoom: f32,
    drag: Drag,
    space_held: bool,
    status: String,
    fields: [TextField; 7],
    active_field: Option<FieldId>,
    /// Last known canvas rect in window coords: (origin_x, origin_y, w, h).
    canvas_rect: Rc<Cell<(f32, f32, f32, f32)>>,
}

const DOC_FILE: &str = "document.craft.json";
const SVG_FILE: &str = "document.svg";

const SWATCHES: [Color; 8] = [
    Color::rgb(0x3b, 0x82, 0xf6),
    Color::rgb(0xef, 0x44, 0x44),
    Color::rgb(0xf5, 0x9e, 0x0b),
    Color::rgb(0x22, 0xc5, 0x5e),
    Color::rgb(0xa8, 0x55, 0xf7),
    Color::rgb(0xec, 0x48, 0x99),
    Color::rgb(0xe4, 0xe4, 0xe7),
    Color::rgb(0x18, 0x18, 0x1b),
];

impl CraftApp {
    fn new(cx: &mut App) -> Self {
        // Starter content so the first open is not an empty canvas.
        let mut doc = Document::new();
        let frame = doc.create(NodeKind::Frame, 100.0, 80.0, 640.0, 480.0);
        doc.create_child(frame, NodeKind::Rectangle, 140.0, 120.0, 200.0, 140.0);
        doc.create_child(frame, NodeKind::Ellipse, 400.0, 140.0, 160.0, 160.0);
        let text = doc.create_child(frame, NodeKind::Text, 140.0, 320.0, 320.0, 40.0).unwrap();
        doc.set_text(text, "Hello, Figcraft GPUI");

        Self {
            focus_handle: cx.focus_handle(),
            doc,
            history: History::new(),
            selection: Vec::new(),
            tool: Tool::Select,
            pan: (40.0, 20.0),
            zoom: 1.0,
            drag: Drag::None,
            space_held: false,
            status: "Ready — drag on canvas to create, Ctrl+S to save".to_string(),
            fields: std::array::from_fn(|_| TextField::new(cx)),
            active_field: None,
            canvas_rect: Rc::new(Cell::new((0.0, 0.0, 0.0, 0.0))),
        }
    }

    // -- coordinates ---------------------------------------------------------

    fn screen_to_world(&self, sx: f32, sy: f32) -> (f32, f32) {
        let (ox, oy, _, _) = self.canvas_rect.get();
        (
            (sx - ox - self.pan.0) / self.zoom,
            (sy - oy - self.pan.1) / self.zoom,
        )
    }

    fn world_to_screen(&self, wx: f32, wy: f32) -> (f32, f32) {
        (wx * self.zoom + self.pan.0, wy * self.zoom + self.pan.1)
    }

    fn single_selection(&self) -> Option<u64> {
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
    fn top_level_selection(&self) -> Vec<u64> {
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

    fn set_tool(&mut self, tool: Tool, cx: &mut Context<Self>) {
        self.tool = tool;
        self.status = format!("Tool: {}", tool.label());
        cx.notify();
    }

    fn prune_selection(&mut self) {
        self.selection.retain(|id| self.doc.find(*id).is_some());
    }

    // -- document actions ----------------------------------------------------

    fn delete_selection(&mut self, cx: &mut Context<Self>) {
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

    fn undo(&mut self, cx: &mut Context<Self>) {
        if self.history.undo(&mut self.doc) {
            self.prune_selection();
            self.status = "Undo".to_string();
        } else {
            self.status = "Nothing to undo".to_string();
        }
        cx.notify();
    }

    fn redo(&mut self, cx: &mut Context<Self>) {
        if self.history.redo(&mut self.doc) {
            self.prune_selection();
            self.status = "Redo".to_string();
        } else {
            self.status = "Nothing to redo".to_string();
        }
        cx.notify();
    }

    fn nudge(&mut self, dx: f32, dy: f32, big: bool, cx: &mut Context<Self>) {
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

    fn doc_path() -> PathBuf {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(DOC_FILE)
    }

    fn svg_path() -> PathBuf {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(SVG_FILE)
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let path = Self::doc_path();
        match self.doc.save(&path) {
            Ok(()) => self.status = format!("Saved to {}", path.display()),
            Err(e) => self.status = format!("Save failed: {e}"),
        }
        cx.notify();
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let path = Self::doc_path();
        match Document::load(&path) {
            Ok(doc) => {
                self.doc = doc;
                self.selection.clear();
                self.history = History::new();
                self.status = format!("Loaded {}", path.display());
            }
            Err(e) => self.status = format!("Load failed ({}): {e}", path.display()),
        }
        cx.notify();
    }

    fn export_svg(&mut self, cx: &mut Context<Self>) {
        let path = Self::svg_path();
        match std::fs::write(&path, self.doc.to_svg()) {
            Ok(()) => self.status = format!("Exported SVG to {}", path.display()),
            Err(e) => self.status = format!("SVG export failed: {e}"),
        }
        cx.notify();
    }

    fn zoom_at(&mut self, cx: f32, cy: f32, factor: f32) {
        let old = self.zoom;
        let new = (old * factor).clamp(0.1, 8.0);
        let r = new / old;
        self.pan.0 = cx - (cx - self.pan.0) * r;
        self.pan.1 = cy - (cy - self.pan.1) * r;
        self.zoom = new;
    }

    fn zoom_centered(&mut self, factor: f32, cx: &mut Context<Self>) {
        let (_, _, w, h) = self.canvas_rect.get();
        self.zoom_at(w / 2.0, h / 2.0, factor);
        self.status = format!("Zoom {:.0}%", self.zoom * 100.0);
        cx.notify();
    }

    // -- text fields ---------------------------------------------------------

    fn field_value(&self, id: FieldId) -> String {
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

    fn activate_field(&mut self, id: FieldId, window: &mut Window, cx: &mut Context<Self>) {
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

    fn commit_field(&mut self, id: FieldId) {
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

    fn field_key_down(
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

    // -- keyboard ------------------------------------------------------------

    fn on_key_down(&mut self, ev: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.active_field.is_some() {
            return; // the focused field handles its own keys
        }
        let m = &ev.keystroke.modifiers;
        let ctrl = m.control || m.platform;
        let key = ev.keystroke.key.as_str();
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
                "e" => self.export_svg(cx),
                "o" => self.load(cx),
                "a" => {
                    self.selection = self.doc.flatten().iter().map(|n| n.id).collect();
                    self.status = format!("Selected {} nodes", self.selection.len());
                    cx.notify();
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

    fn on_key_up(&mut self, ev: &KeyUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if (ev.keystroke.key == "space" || ev.keystroke.key == " ") && self.space_held {
            self.space_held = false;
            cx.notify();
        }
    }

    // -- canvas mouse ----------------------------------------------------------

    fn canvas_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_field.is_some() {
            let active = self.active_field.unwrap();
            self.commit_field(active);
        }
        let root = self.focus_handle.clone();
        window.focus(&root, cx);

        let (sx, sy) = pt(ev.position);
        let (wx, wy) = self.screen_to_world(sx, sy);

        if self.space_held {
            self.drag = Drag::Pan { last: (sx, sy) };
            cx.notify();
            return;
        }

        match self.tool {
            Tool::Select => {
                // Resize handle first (single selection only).
                let handle_hit = if self.selection.len() == 1 {
                    self.doc.find(self.selection[0]).and_then(|node| {
                        let tol = 6.0 / self.zoom;
                        hit_handle(node, wx, wy, tol)
                            .map(|h| (h, (node.x, node.y, node.w, node.h), node.id))
                    })
                } else {
                    None
                };
                if let Some((handle, rect, id)) = handle_hit {
                    self.drag = Drag::Resize {
                        handle,
                        orig: rect,
                        start_world: (wx, wy),
                        id,
                        snapshot: self.doc.clone(),
                    };
                    cx.notify();
                    return;
                }

                if let Some(hit) = self.doc.hit_test(wx, wy) {
                    if ev.modifiers.shift {
                        if self.selection.contains(&hit) {
                            self.selection.retain(|&i| i != hit);
                        } else {
                            self.selection.push(hit);
                        }
                    } else if !self.selection.contains(&hit) {
                        self.selection = vec![hit];
                    }
                    self.drag = Drag::Move {
                        last_world: (wx, wy),
                        snapshot: self.doc.clone(),
                    };
                } else {
                    if !ev.modifiers.shift {
                        self.selection.clear();
                    }
                    self.drag = Drag::Marquee {
                        start: (wx, wy),
                        cur: (wx, wy),
                    };
                }
            }
            tool => {
                let kind = tool.kind().unwrap();
                self.drag = Drag::Create {
                    kind,
                    start: (wx, wy),
                    cur: (wx, wy),
                };
            }
        }
        cx.notify();
    }

    fn canvas_mouse_down_middle(
        &mut self,
        ev: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (sx, sy) = pt(ev.position);
        self.drag = Drag::Pan { last: (sx, sy) };
        cx.notify();
    }

    fn canvas_mouse_move(
        &mut self,
        ev: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (sx, sy) = pt(ev.position);
        let (wx, wy) = self.screen_to_world(sx, sy);
        let top_ids = self.top_level_selection();
        match &mut self.drag {
            Drag::None => return,
            Drag::Pan { last } => {
                self.pan.0 += sx - last.0;
                self.pan.1 += sy - last.1;
                *last = (sx, sy);
            }
            Drag::Create { cur, .. } => {
                *cur = (wx, wy);
            }
            Drag::Move { last_world, .. } => {
                let dx = wx - last_world.0;
                let dy = wy - last_world.1;
                *last_world = (wx, wy);
                for id in &top_ids {
                    self.doc.move_node(*id, dx, dy);
                }
            }
            Drag::Resize {
                handle,
                orig,
                start_world,
                id,
                ..
            } => {
                let (ox, oy, ow, oh) = *orig;
                let dx = wx - start_world.0;
                let dy = wy - start_world.1;
                let (ml, mt, mr, mb) = handle.edges();
                let mut x = ox;
                let mut y = oy;
                let mut w = ow;
                let mut h = oh;
                if ml {
                    x = ox + dx;
                    w = ow - dx;
                }
                if mr {
                    w = ow + dx;
                }
                if mt {
                    y = oy + dy;
                    h = oh - dy;
                }
                if mb {
                    h = oh + dy;
                }
                // Keep at least 1pt and keep the opposite edge fixed.
                if w < 1.0 {
                    if ml {
                        x = ox + ow - 1.0;
                    }
                    w = 1.0;
                }
                if h < 1.0 {
                    if mt {
                        y = oy + oh - 1.0;
                    }
                    h = 1.0;
                }
                let id = *id;
                self.doc.set_rect(id, x, y, w, h);
            }
            Drag::Marquee { cur, .. } => {
                *cur = (wx, wy);
            }
        }
        cx.notify();
    }

    fn canvas_mouse_up(
        &mut self,
        ev: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A drag whose mouse-up lands outside the canvas element arrives
        // here via on_mouse_up_out. Use the actual release position,
        // clamped to the canvas rect in world coords, so a create/marquee
        // drag commits with sane bounds instead of being silently dropped
        // (GPUI v0.3.0 has no on_mouse_move_out, so the preview does not
        // track outside the canvas, but the commit position is exact).
        let (sx, sy) = pt(ev.position);
        let (wx, wy) = self.screen_to_world(sx, sy);
        let (_, _, cw, ch) = self.canvas_rect.get();
        let canvas_world: Rect = (
            (-self.pan.0) / self.zoom,
            (-self.pan.1) / self.zoom,
            cw / self.zoom,
            ch / self.zoom,
        );
        let clamped = clamp_point_to_rect((wx, wy), canvas_world);
        match &mut self.drag {
            Drag::Create { cur, .. } | Drag::Marquee { cur, .. } => {
                *cur = clamped;
            }
            _ => {}
        }
        let drag = std::mem::replace(&mut self.drag, Drag::None);
        match drag {
            Drag::None | Drag::Pan { .. } => {}
            Drag::Create { kind, start, cur } => {
                let (x, y, w, h) = normalize(start, cur);
                if w >= 4.0 && h >= 4.0 {
                    self.history.commit(&self.doc);
                    // Parent into a frame when the drag started inside one.
                    let parent = if kind == NodeKind::Frame {
                        None
                    } else {
                        self.doc.hit_test(start.0, start.1).filter(|&id| {
                            self.doc
                                .find(id)
                                .map(|n| n.kind == NodeKind::Frame)
                                .unwrap_or(false)
                        })
                    };
                    let id = match parent {
                        Some(pid) => self
                            .doc
                            .create_child(pid, kind, x, y, w, h)
                            .unwrap_or_else(|| self.doc.create(kind, x, y, w, h)),
                        None => self.doc.create(kind, x, y, w, h),
                    };
                    self.selection = vec![id];
                    self.status = format!("Created {}", kind.label());
                }
            }
            Drag::Move { snapshot, .. } | Drag::Resize { snapshot, .. } => {
                if self.doc != snapshot {
                    self.history.push_snapshot(snapshot);
                    self.status = "Moved".to_string();
                }
            }
            Drag::Marquee { start, cur } => {
                let (x, y, w, h) = normalize(start, cur);
                if w >= 4.0 && h >= 4.0 {
                    let hits: Vec<u64> = self
                        .doc
                        .flatten()
                        .iter()
                        .filter(|n| n.x < x + w && n.right() > x && n.y < y + h && n.bottom() > y)
                        .map(|n| n.id)
                        .collect();
                    self.selection = hits;
                    self.status = format!("Selected {} nodes", self.selection.len());
                }
            }
        }
        cx.notify();
    }

    fn canvas_scroll(
        &mut self,
        ev: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // GPUI scroll delta: wheel-up reports positive y on Linux/X11
        // (verified live in MVP-2: 3 wheel-up notches at Lines y=+3 each
        // zoomed OUT to 26% with the old negative sign). Positive delta
        // must zoom in. 0.05/line gives ~16% per 3-line notch.
        let (dx, dy, factor) = match ev.delta {
            ScrollDelta::Pixels(p) => (f32p(p.x), f32p(p.y), (f32p(p.y) * 0.002).exp()),
            ScrollDelta::Lines(p) => (p.x * 24.0, p.y * 24.0, (p.y * 0.05).exp()),
        };
        if ev.modifiers.control || ev.modifiers.platform {
            let (sx, sy) = pt(ev.position);
            let (ox, oy, _, _) = self.canvas_rect.get();
            self.zoom_at(sx - ox, sy - oy, factor);
            self.status = format!("Zoom {:.0}%", self.zoom * 100.0);
        } else {
            // Wheel-up (positive delta) moves content down, wheel-down
            // moves it up, matching document scrolling.
            self.pan.0 += dx;
            self.pan.1 += dy;
        }
        cx.notify();
    }

    // -- render helpers ------------------------------------------------------

    fn tool_button(&self, tool: Tool, cx: &mut Context<Self>) -> Stateful<Div> {
        let active = self.tool == tool;
        div()
            .id(format!("tool-{}", tool.label()))
            .px_2()
            .h(px(28.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .bg(if active { rgb(ACCENT) } else { rgb(0x3f3f46) })
            .text_color(rgb(0xffffff))
            .text_sm()
            .child(format!("{} {}", tool.label(), tool.shortcut()))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.set_tool(tool, cx);
            }))
    }

    fn action_button(
        &self,
        label: &str,
        action: ActionKind,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        div()
            .id(format!("action-{label}"))
            .px_2()
            .h(px(28.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .bg(rgb(0x3f3f46))
            .text_color(rgb(TEXT))
            .text_sm()
            .child(label.to_string())
            .hover(|this| this.bg(rgb(0x52525b)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.do_action(action, cx);
            }))
    }

    fn do_action(&mut self, action: ActionKind, cx: &mut Context<Self>) {
        match action {
            ActionKind::Save => self.save(cx),
            ActionKind::Load => self.load(cx),
            ActionKind::ExportSvg => self.export_svg(cx),
            ActionKind::ZoomIn => self.zoom_centered(1.25, cx),
            ActionKind::ZoomOut => self.zoom_centered(0.8, cx),
            ActionKind::ZoomReset => {
                self.zoom = 1.0;
                self.pan = (40.0, 20.0);
                self.status = "Zoom 100%".to_string();
                cx.notify();
            }
            ActionKind::Delete => self.delete_selection(cx),
        }
    }

    fn field(&self, id: FieldId, display: String, cx: &mut Context<Self>) -> Stateful<Div> {
        let f = &self.fields[id.idx()];
        let text = if f.active {
            f.buffer.clone()
        } else {
            display
        };
        let focus = f.focus.clone();
        div()
            .id(format!("field-{id:?}"))
            .flex()
            .items_center()
            .px_2()
            .h(px(28.0))
            .flex_1()
            .bg(rgb(BG_FIELD))
            .rounded_md()
            .border_1()
            .border_color(if f.active { rgb(ACCENT) } else { rgb(BORDER) })
            .text_sm()
            .text_color(rgb(TEXT))
            .child(text)
            .track_focus(&focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    this.activate_field(id, window, cx);
                }),
            )
            .on_key_down(cx.listener(move |this, ev, window, cx| {
                this.field_key_down(id, ev, window, cx);
            }))
    }

    fn labeled_field(&self, label: &str, id: FieldId, cx: &mut Context<Self>) -> Div {
        let display = self.field_value(id);
        // Long labels ("Name", "Text") need a wider gutter than "X"/"Y"/"#".
        let label_w = if label.len() > 1 { 40.0 } else { 16.0 };
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
                div()
                    .w(px(label_w))
                    .text_sm()
                    .text_color(rgb(TEXT_MUTED))
                    .child(label.to_string()),
            )
            .child(self.field(id, display, cx))
    }

    fn layer_rows(
        &self,
        nodes: &[Node],
        depth: usize,
        cx: &mut Context<Self>,
    ) -> Vec<Stateful<Div>> {
        let mut rows = Vec::new();
        for node in nodes {
            let id = node.id;
            let selected = self.selection.contains(&id);
            let kind_bg = match node.kind {
                NodeKind::Frame => rgb(0x52525b),
                NodeKind::Rectangle => rgb(0x3b82f6),
                NodeKind::Ellipse => rgb(0xf59e0b),
                NodeKind::Text => rgb(0x22c55e),
            };
            let row = div()
                .id(format!("layer-{id}"))
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .pl(px(8.0 + depth as f32 * 16.0))
                .bg(if selected { rgb(ACCENT) } else { rgb(BG_PANEL) })
                .hover(|this| {
                    this.bg(if selected {
                        rgb(ACCENT)
                    } else {
                        rgb(0x2e2e32)
                    })
                })
                .child(
                    div()
                        .w(px(18.0))
                        .h(px(18.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_md()
                        .bg(kind_bg)
                        .text_xs()
                        .text_color(rgb(0xffffff))
                        .child(node.kind.icon().to_string()),
                )
                .child(
                    div()
                        .flex_1()
                        .text_sm()
                        .text_color(rgb(TEXT))
                        .truncate()
                        .child(node.name.clone()),
                )
                .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                    if ev.modifiers().shift {
                        if this.selection.contains(&id) {
                            this.selection.retain(|&i| i != id);
                        } else {
                            this.selection.push(id);
                        }
                    } else {
                        this.selection = vec![id];
                    }
                    // Double-click rename: activate the Name field on the
                    // completed click, not on mouse-down. Activating on
                    // mouse-down set active_field but focus was then lost,
                    // so keystrokes never reached the field (MVP-2 live
                    // test found this; field showed active but typing and
                    // Backspace/Return had no effect).
                    if ev.click_count() == 2 {
                        this.selection = vec![id];
                        this.activate_field(FieldId::Name, window, cx);
                    }
                    cx.notify();
                }));
            rows.push(row);
            rows.extend(self.layer_rows(&node.children, depth + 1, cx));
        }
        rows
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_3()
            .h(px(48.0))
            .flex_shrink_0()
            .bg(rgb(BG_TOOLBAR))
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(TEXT))
                    .child("Figcraft GPUI".to_string()),
            )
            .child(div().w(px(8.0)))
            .child(self.tool_button(Tool::Select, cx))
            .child(self.tool_button(Tool::Frame, cx))
            .child(self.tool_button(Tool::Rectangle, cx))
            .child(self.tool_button(Tool::Ellipse, cx))
            .child(self.tool_button(Tool::Text, cx))
            .child(div().flex_1())
            .child(self.action_button("Save", ActionKind::Save, cx))
            .child(self.action_button("Load", ActionKind::Load, cx))
            .child(self.action_button("Export SVG", ActionKind::ExportSvg, cx))
            .child(div().w(px(8.0)))
            .child(self.action_button("−", ActionKind::ZoomOut, cx))
            .child(
                div()
                    .px_2()
                    .text_sm()
                    .text_color(rgb(TEXT_MUTED))
                    .child(format!("{:.0}%", self.zoom * 100.0)),
            )
            .child(self.action_button("+", ActionKind::ZoomIn, cx))
            .child(self.action_button("100%", ActionKind::ZoomReset, cx))
    }

    fn render_layers(&self, cx: &mut Context<Self>) -> Div {
        let rows = self.layer_rows(&self.doc.nodes.clone(), 0, cx);
        div()
            .w(px(224.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(rgb(BG_PANEL))
            .border_r_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_2()
                    .text_sm()
                    .text_color(rgb(TEXT))
                    .child("Layers".to_string())
                    .child(format!("{}", self.doc.node_count())),
            )
            .child(
                div()
                    .id("layers-list")
                    .flex_1()
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .children(rows),
            )
    }

    fn render_properties(&self, cx: &mut Context<Self>) -> Div {
        let mut panel = div()
            .w(px(264.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(rgb(BG_PANEL))
            .border_l_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(TEXT))
                    .child("Properties".to_string()),
            );

        match self.single_selection() {
            Some(sel) => {
                let Some(node) = self.doc.find(sel).cloned() else {
                    return panel;
                };
                panel = panel
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child(format!("{} · id {}", node.kind.label(), node.id)),
                    )
                    .child(self.labeled_field("Name", FieldId::Name, cx))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .child(self.labeled_field("X", FieldId::X, cx))
                            .child(self.labeled_field("Y", FieldId::Y, cx)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .child(self.labeled_field("W", FieldId::W, cx))
                            .child(self.labeled_field("H", FieldId::H, cx)),
                    );
                if node.kind == NodeKind::Text {
                    panel = panel.child(self.labeled_field("Text", FieldId::Text, cx));
                }
                // Fill swatches + hex field.
                let mut swatches = div().flex().flex_row().gap_2();
                for color in SWATCHES {
                    let current = node.fill == color;
                    swatches = swatches.child(
                        div()
                            .id(format!("swatch-{}", color.to_hex()))
                            .w(px(24.0))
                            .h(px(24.0))
                            .rounded_md()
                            .bg(to_gpui(color))
                            .border_1()
                            .border_color(if current {
                                rgb(0xffffff)
                            } else {
                                rgb(BORDER)
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(sel) = this.single_selection() {
                                    this.history.commit(&this.doc);
                                    this.doc.set_fill(sel, color);
                                    this.status = format!("Fill {}", color.to_hex());
                                    cx.notify();
                                }
                            })),
                    );
                }
                panel = panel
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child("Fill".to_string()),
                    )
                    .child(swatches)
                    .child(self.labeled_field("#", FieldId::Hex, cx))
                    .child(self.action_button("Delete", ActionKind::Delete, cx));
            }
            None => {
                if self.selection.len() > 1 {
                    panel = panel
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(TEXT))
                                .child(format!("{} nodes selected", self.selection.len())),
                        )
                        .child(self.action_button("Delete", ActionKind::Delete, cx));
                } else {
                    panel = panel
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(TEXT_MUTED))
                                .child("No selection".to_string()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(TEXT_MUTED))
                                .child(
                                    "Click a shape to select it. Drag on the canvas with a \
                                     shape tool to create. Middle-drag or Space-drag to pan, \
                                     Ctrl+wheel to zoom. Ctrl+S saves, Ctrl+E exports SVG."
                                        .to_string(),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(TEXT_MUTED))
                                .child(format!("{} nodes in document", self.doc.node_count())),
                        );
                }
            }
        }
        panel
    }

    /// Collect paint items depth-first, carrying the inherited clip from
    /// ancestor frames so frame children are clipped to frame bounds.
    fn collect_paint_items(
        nodes: &[Node],
        clip: Option<Rect>,
        clipped_out: bool,
        out: &mut Vec<PaintItem>,
    ) {
        for n in nodes {
            out.push(PaintItem {
                id: n.id,
                kind: n.kind,
                x: n.x,
                y: n.y,
                w: n.w,
                h: n.h,
                fill: to_gpui(n.fill),
                clip,
                clipped_out,
            });
            if n.kind == NodeKind::Frame && !n.children.is_empty() {
                let frame_rect = (n.x, n.y, n.w, n.h);
                if clipped_out {
                    Self::collect_paint_items(&n.children, clip, true, out);
                } else {
                    match combine_clip(clip, frame_rect) {
                        Some(child_clip) => {
                            Self::collect_paint_items(&n.children, Some(child_clip), false, out)
                        }
                        None => Self::collect_paint_items(&n.children, clip, true, out),
                    }
                }
            }
        }
    }

    /// Text nodes are real text elements positioned over the canvas,
    /// clipped to ancestor frames via an overflow-hidden wrapper.
    fn collect_text_overlays(
        &self,
        nodes: &[Node],
        clip: Option<Rect>,
        clipped_out: bool,
        out: &mut Vec<Div>,
    ) {
        let zoom = self.zoom;
        for n in nodes {
            if n.kind == NodeKind::Text && !clipped_out {
                let (sx, sy) = self.world_to_screen(n.x, n.y);
                let text_el = div()
                    .w(px((n.w * zoom).max(1.0)))
                    .h(px((n.h * zoom).max(1.0)))
                    .text_size(px((n.font_size * zoom).max(1.0)))
                    .text_color(to_gpui(n.fill))
                    .child(n.text.clone());
                match clip {
                    None => out.push(
                        div().absolute().left(px(sx)).top(px(sy)).child(text_el),
                    ),
                    Some((cx0, cy0, cw, ch)) => {
                        let (clip_sx, clip_sy) = self.world_to_screen(cx0, cy0);
                        out.push(
                            div()
                                .absolute()
                                .left(px(clip_sx))
                                .top(px(clip_sy))
                                .w(px((cw * zoom).max(0.0)))
                                .h(px((ch * zoom).max(0.0)))
                                .overflow_hidden()
                                .child(
                                    div()
                                        .absolute()
                                        .left(px(sx - clip_sx))
                                        .top(px(sy - clip_sy))
                                        .child(text_el),
                                ),
                        );
                    }
                }
            }
            if n.kind == NodeKind::Frame && !n.children.is_empty() {
                let frame_rect = (n.x, n.y, n.w, n.h);
                if clipped_out {
                    self.collect_text_overlays(&n.children, clip, true, out);
                } else {
                    match combine_clip(clip, frame_rect) {
                        Some(child_clip) => {
                            self.collect_text_overlays(&n.children, Some(child_clip), false, out)
                        }
                        None => self.collect_text_overlays(&n.children, clip, true, out),
                    }
                }
            }
        }
    }

    fn render_canvas(&self, cx: &mut Context<Self>) -> Div {
        let zoom = self.zoom;
        let pan = self.pan;

        // Data cloned into the paint closure.
        let mut items: Vec<PaintItem> = Vec::new();
        Self::collect_paint_items(&self.doc.nodes, None, false, &mut items);
        let preview = match &self.drag {
            Drag::Create { kind, start, cur } => Some((*kind, normalize(*start, *cur))),
            _ => None,
        };
        let marquee = match &self.drag {
            Drag::Marquee { start, cur } => Some(normalize(*start, *cur)),
            _ => None,
        };
        let data = PaintData {
            items,
            selection: self.selection.clone(),
            pan,
            zoom,
            preview,
            marquee,
        };

        // Text nodes are real text elements positioned over the canvas.
        let mut text_overlays: Vec<Div> = Vec::new();
        self.collect_text_overlays(&self.doc.nodes, None, false, &mut text_overlays);

        let rect_cell = self.canvas_rect.clone();
        let canvas_el = gpui::canvas(
            move |bounds, _, _| {
                rect_cell.set((
                    f32p(bounds.origin.x),
                    f32p(bounds.origin.y),
                    f32p(bounds.size.width),
                    f32p(bounds.size.height),
                ));
            },
            move |bounds, _, window, _| {
                paint_canvas(bounds, &data, window);
            },
        )
        .size_full();

        div()
            .flex_1()
            .relative()
            .overflow_hidden()
            .bg(rgb(BG_APP))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev, window, cx| {
                    this.canvas_mouse_down(ev, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|this, ev, window, cx| {
                    this.canvas_mouse_down_middle(ev, window, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, ev, window, cx| {
                this.canvas_mouse_move(ev, window, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, ev, window, cx| {
                    this.canvas_mouse_up(ev, window, cx);
                }),
            )
            // Middle-button release must also end the drag: without this,
            // a middle-drag pan leaked (Drag::Pan stayed set) and every
            // later mouse move kept panning the canvas with no button held.
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(|this, ev, window, cx| {
                    this.canvas_mouse_up(ev, window, cx);
                }),
            )
            // Release outside the canvas element (over a panel / toolbar)
            // must also end/commit the drag; canvas_mouse_up clamps the
            // release position to the canvas rect.
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, ev, window, cx| {
                    this.canvas_mouse_up(ev, window, cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Middle,
                cx.listener(|this, ev, window, cx| {
                    this.canvas_mouse_up(ev, window, cx);
                }),
            )
            .on_scroll(cx.listener(|this, ev, window, cx| {
                this.canvas_scroll(ev, window, cx);
            }))
            .child(canvas_el)
            .children(text_overlays)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActionKind {
    Save,
    Load,
    ExportSvg,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    Delete,
}

impl Focusable for CraftApp {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for CraftApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.doc.node_count();
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BG_APP))
            .text_color(rgb(TEXT))
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, ev, window, cx| {
                this.on_key_down(ev, window, cx);
            }))
            .on_key_up(cx.listener(|this, ev, window, cx| {
                this.on_key_up(ev, window, cx);
            }))
            .child(self.render_toolbar(cx))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .child(self.render_layers(cx))
                    .child(self.render_canvas(cx))
                    .child(self.render_properties(cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .h(px(24.0))
                    .flex_shrink_0()
                    .px_3()
                    .bg(rgb(BG_TOOLBAR))
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .text_xs()
                    .text_color(rgb(TEXT_MUTED))
                    .child(self.status.clone())
                    .child(format!(
                        "{count} nodes · {:.0}% · undo {} / redo {}",
                        self.zoom * 100.0,
                        self.history.undo_depth(),
                        self.history.redo_depth()
                    )),
            )
    }
}

// ---------------------------------------------------------------------------
// Canvas painting (GPU quads / paths via GPUI)
// ---------------------------------------------------------------------------

fn paint_canvas(bounds: Bounds<Pixels>, data: &PaintData, window: &mut Window) {
    let ox = f32p(bounds.origin.x);
    let oy = f32p(bounds.origin.y);
    let w = f32p(bounds.size.width);
    let h = f32p(bounds.size.height);
    let zoom = data.zoom;
    let (pan_x, pan_y) = data.pan;
    let sx = |wx: f32| ox + wx * zoom + pan_x;
    let sy = |wy: f32| oy + wy * zoom + pan_y;

    // Dot grid (adaptive spacing so dots never crowd together).
    let mut step = 24.0f32;
    while step * zoom < 16.0 {
        step *= 2.0;
    }
    let dot = Rgba {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 0.15,
    };
    let x0 = (-pan_x) / zoom;
    let x1 = (w - pan_x) / zoom;
    let y0 = (-pan_y) / zoom;
    let y1 = (h - pan_y) / zoom;
    let mut gx = (x0 / step).floor() * step;
    while gx <= x1 {
        let mut gy = (y0 / step).floor() * step;
        while gy <= y1 {
            window.paint_quad(fill(
                Bounds {
                    origin: point(px(sx(gx) - 1.0), px(sy(gy) - 1.0)),
                    size: size(px(2.0), px(2.0)),
                },
                dot,
            ));
            gy += step;
        }
        gx += step;
    }

    // Shapes. Frame children carry an inherited clip rect (world coords)
    // and are painted under a GPUI content mask for that rect, so a child
    // extending beyond its frame is not visible outside the frame.
    // Selection outlines below are intentionally NOT clipped.
    for item in &data.items {
        if item.kind == NodeKind::Text || item.clipped_out {
            continue; // text drawn as elements on top; clipped-out paints nothing
        }
        let b = Bounds {
            origin: point(px(sx(item.x)), px(sy(item.y))),
            size: size(px(item.w * zoom), px(item.h * zoom)),
        };
        let paint_one = |window: &mut Window| match item.kind {
            NodeKind::Rectangle => {
                window.paint_quad(fill(b, item.fill));
            }
            NodeKind::Frame => {
                window.paint_quad(quad(
                    b,
                    px(0.0),
                    item.fill,
                    px(1.0),
                    rgb(0x52525b),
                    Default::default(),
                ));
            }
            NodeKind::Ellipse => {
                let cxp = sx(item.x + item.w / 2.0);
                let cyp = sy(item.y + item.h / 2.0);
                let rx = item.w * zoom / 2.0;
                let ry = item.h * zoom / 2.0;
                let mut builder = PathBuilder::fill();
                builder.move_to(point(px(cxp + rx), px(cyp)));
                builder.arc_to(
                    point(px(rx), px(ry)),
                    px(0.0),
                    false,
                    false,
                    point(px(cxp - rx), px(cyp)),
                );
                builder.arc_to(
                    point(px(rx), px(ry)),
                    px(0.0),
                    false,
                    false,
                    point(px(cxp + rx), px(cyp)),
                );
                builder.close();
                if let Ok(path) = builder.build() {
                    window.paint_path(path, item.fill);
                }
            }
            NodeKind::Text => unreachable!(),
        };
        match item.clip {
            Some((cx0, cy0, cw, ch)) => {
                let mask = ContentMask {
                    bounds: Bounds {
                        origin: point(px(sx(cx0)), px(sy(cy0))),
                        size: size(px(cw * zoom), px(ch * zoom)),
                    },
                };
                window.with_content_mask(Some(mask), |window| paint_one(window));
            }
            None => paint_one(window),
        }
    }

    // Selection outlines + resize handles.
    let accent = rgb(ACCENT);
    for id in &data.selection {
        let Some(item) = data.items.iter().find(|i| i.id == *id) else {
            continue;
        };
        let b = Bounds {
            origin: point(px(sx(item.x)), px(sy(item.y))),
            size: size(px(item.w * zoom), px(item.h * zoom)),
        };
        window.paint_quad(quad(
            b,
            px(0.0),
            gpui::transparent_black(),
            px(1.5),
            accent,
            Default::default(),
        ));
        let node = Node::new(item.id, item.kind, String::new(), item.x, item.y, item.w, item.h);
        for handle in Handle::ALL {
            let (hx, hy) = handle_position(&node, handle);
            let (hsx, hsy) = (sx(hx), sy(hy));
            window.paint_quad(quad(
                Bounds {
                    origin: point(px(hsx - 4.0), px(hsy - 4.0)),
                    size: size(px(8.0), px(8.0)),
                },
                px(0.0),
                rgb(0xffffff),
                px(1.0),
                accent,
                Default::default(),
            ));
        }
    }

    // Drag-create preview.
    if let Some((kind, (x, y, w, h))) = data.preview {
        let b = Bounds {
            origin: point(px(sx(x)), px(sy(y))),
            size: size(px(w * zoom), px(h * zoom)),
        };
        match kind {
            NodeKind::Ellipse => {
                let cxp = sx(x + w / 2.0);
                let cyp = sy(y + h / 2.0);
                let rx = w * zoom / 2.0;
                let ry = h * zoom / 2.0;
                let mut builder = PathBuilder::stroke(px(1.5)).with_style(gpui::PathStyle::Stroke(
                    gpui::StrokeOptions {
                        line_width: 1.5,
                        ..Default::default()
                    },
                ));
                builder.move_to(point(px(cxp + rx), px(cyp)));
                builder.arc_to(
                    point(px(rx), px(ry)),
                    px(0.0),
                    false,
                    false,
                    point(px(cxp - rx), px(cyp)),
                );
                builder.arc_to(
                    point(px(rx), px(ry)),
                    px(0.0),
                    false,
                    false,
                    point(px(cxp + rx), px(cyp)),
                );
                builder.close();
                if let Ok(path) = builder.build() {
                    window.paint_path(path, accent);
                }
            }
            _ => {
                window.paint_quad(quad(
                    b,
                    px(0.0),
                    gpui::transparent_black(),
                    px(1.5),
                    accent,
                    Default::default(),
                ));
            }
        }
    }

    // Marquee selection.
    if let Some((x, y, w, h)) = data.marquee {
        let b = Bounds {
            origin: point(px(sx(x)), px(sy(y))),
            size: size(px(w * zoom), px(h * zoom)),
        };
        window.paint_quad(fill(
            b,
            Rgba {
                r: 0.05,
                g: 0.6,
                b: 1.0,
                a: 0.12,
            },
        ));
        window.paint_quad(quad(
            b,
            px(0.0),
            gpui::transparent_black(),
            px(1.0),
            accent,
            Default::default(),
        ));
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

fn main() {
    application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1280.0), px(800.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |window, cx| {
                let view = cx.new(|cx| CraftApp::new(cx));
                let handle = view.read(cx).focus_handle.clone();
                window.focus(&handle, cx);
                view
            },
        )
        .detach_and_log_err(cx);
        cx.on_window_closed(|cx, _| {
            cx.quit();
        })
        .detach();
        cx.activate(true);
    });
}

