//! Figcraft-GPUI MVP — a Figma-like canvas app in Rust-only GPUI.
//!
//! No Electron, no webview, no JavaScript. The UI is drawn by GPUI
//! (GPU-accelerated, same framework as Zed / Discord's Phoenix client).
//! The document model lives in the `figcraft-doc` crate (pure Rust).

mod canvas;
mod ime_evidence;
mod input;
#[cfg(test)]
mod interaction_tests;
mod io;
mod master;
mod panels;
mod state;
mod text_edit;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use figcraft_doc::{
    clamp_point_to_rect, combine_clip, handle_position, hit_handle, normalize_rect, selection_bbox,
    snap_move, AddAxisOutcome, AddAxisValueOutcome, Align, AutoLayout, Axis, Clipboard, Color,
    CrossAlign, DeleteComponentOutcome, Distribute, Document, DropDestination,
    DuplicateVariantOutcome, Handle, History, MainAlign, MasterEditOutcome, Node, NodeKind,
    Override, OverrideKind, OverrideSegment, OverrideTarget, OverrideTargetIndex, OverrideValue,
    Point as DocPoint, Rect, RectAxis, RectEdit, RemoveVariantOutcome, RenameComponentOutcome,
    SetOverrideOutcome, SizeMode, SnapGuide, SwapComponentOutcome, SwitchVariantOutcome,
    TextMeasurer, ZOrder,
};
use gpui::{
    application, assets, div, fill, init, open_window, point, prelude::*, px, quad, rgb, size, App,
    Bounds, ClickEvent, ClipboardItem, ContentMask, Context, Div, FocusHandle, Focusable, Font,
    KeyDownEvent, KeyUpEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PathBuilder, Pixels, Point, Render, Rgba, ScrollDelta, ScrollEvent, Stateful, TextRun, Window,
    WindowBounds, WindowOptions, WindowTextSystem,
};

#[allow(unused_imports)]
pub(crate) use canvas::{PaintData, PaintItem};
pub(crate) use input::{byte_to_utf16, utf16_to_byte, TextInput};
pub(crate) use master::MasterFrame;
pub(crate) use panels::toolbar::ActionKind;
#[allow(unused_imports)]
pub(crate) use state::TextField;
pub(crate) use state::{hug_offered, sanitize_field_text, CraftApp, Drag, FieldId, Tool};
pub(crate) use text_edit::TextEditSession;

// ---------------------------------------------------------------------------
// Colours (dark Figma-like theme)
// ---------------------------------------------------------------------------

pub(crate) const BG_APP: u32 = 0x1e1e1e;
pub(crate) const BG_PANEL: u32 = 0x252525;
pub(crate) const BG_TOOLBAR: u32 = 0x2c2c2c;
pub(crate) const BG_FIELD: u32 = 0x27272a;
pub(crate) const BORDER: u32 = 0x3f3f46;
pub(crate) const TEXT: u32 = 0xe4e4e7;
pub(crate) const TEXT_MUTED: u32 = 0xa1a1aa;
pub(crate) const ACCENT: u32 = 0x0d99ff;

pub(crate) fn to_gpui(c: Color) -> Rgba {
    Rgba {
        r: c.r as f32 / 255.0,
        g: c.g as f32 / 255.0,
        b: c.b as f32 / 255.0,
        a: c.a as f32 / 255.0,
    }
}

pub(crate) fn f32p(v: Pixels) -> f32 {
    v / px(1.0)
}

pub(crate) fn pt(p: Point<Pixels>) -> (f32, f32) {
    (f32p(p.x), f32p(p.y))
}

pub(crate) fn fmt_num(v: f32) -> String {
    if v.fract() == 0.0 {
        format!("{:.0}", v)
    } else {
        format!("{:.1}", v)
    }
}

/// Normalise a drag rect to (x, y, w, h) with positive size.
/// Pure logic lives in figcraft-doc::geom so it is unit-tested there.
pub(crate) fn normalize(a: (f32, f32), b: (f32, f32)) -> Rect {
    normalize_rect(a, b)
}

// ---------------------------------------------------------------------------
// Tools, fields, drag state

impl Focusable for CraftApp {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for CraftApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Resolved geometry before paint (RFC §4.2): canvas, hit-test,
        // selection and snap all read the same materialized rects.
        self.relayout(cx);
        let count = if self.in_master() {
            self.master_authored_nodes().len()
        } else {
            self.doc.node_count()
        };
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
            .children(self.render_master_banner(cx))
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
                        "{count} {} · {:.0}% · undo {} / redo {}",
                        if self.in_master() {
                            "master nodes"
                        } else {
                            "nodes"
                        },
                        self.zoom * 100.0,
                        self.history.undo_depth(),
                        self.history.redo_depth()
                    )),
            )
    }
}

pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const GIT_SHA: &str = match option_env!("FIGCRAFT_GIT_SHA") {
    Some(sha) => sha,
    None => "unknown",
};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // IME evidence validator (docs/IME-VERIFICATION.md): exit 0 =
    // real claim structurally valid (provenance UNVERIFIED; a
    // self-authored manifest cannot prove a session happened),
    // 3 = synthetic only, 2 = rejected/unreadable. Artifacts are
    // read from the manifest's directory (contained: canonical
    // path must stay inside it) and hash-checked; an optional
    // BINARY argument is hash-checked against binary_sha256.
    if args.first().map(String::as_str) == Some("--validate-ime-evidence") {
        let (Some(manifest_path), Some(trace_path)) = (args.get(1), args.get(2)) else {
            eprintln!("usage: figcraft-gpui --validate-ime-evidence MANIFEST TRACE [BINARY]");
            std::process::exit(2);
        };
        let read = |path: &str| {
            std::fs::read_to_string(path).unwrap_or_else(|e| {
                eprintln!("cannot read {path}: {e}");
                std::process::exit(2);
            })
        };
        let manifest_dir = std::path::Path::new(manifest_path)
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .map(|d| d.to_path_buf())
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let contained_dir = std::fs::canonicalize(&manifest_dir).ok();
        let resolve_artifact = |name: &str| -> Option<Vec<u8>> {
            let dir = contained_dir.as_ref()?;
            let path = std::fs::canonicalize(dir.join(name)).ok()?;
            if !path.starts_with(dir) {
                return None;
            }
            std::fs::read(path).ok()
        };
        let binary_bytes = args.get(3).map(|path| {
            std::fs::read(path).unwrap_or_else(|e| {
                eprintln!("cannot read {path}: {e}");
                std::process::exit(2);
            })
        });
        match ime_evidence::validate_evidence_with_artifacts(
            &read(manifest_path),
            &read(trace_path),
            Some(&resolve_artifact),
            binary_bytes.as_deref(),
        ) {
            ime_evidence::Verdict::RealClaimStructurallyValid => {
                println!("REAL-CLAIM STRUCTURALLY VALID: record complete, artifact/binary hashes match where checked; session provenance UNVERIFIED - independent reviewer attestation of the actual IBus/Fcitx5 session is still required");
            }
            ime_evidence::Verdict::SyntheticOnly => {
                println!("SYNTHETIC-ONLY: well-formed synthetic evidence; real IBus/Fcitx5 remains UNVERIFIED");
                std::process::exit(3);
            }
            ime_evidence::Verdict::Rejected(errors) => {
                for error in &errors {
                    eprintln!("rejected: {error}");
                }
                std::process::exit(2);
            }
        }
        return;
    }
    let mut initial: Option<(figcraft_doc::Document, String)> = None;
    for arg in &args {
        match arg.as_str() {
            "--version" | "-V" => {
                println!("figcraft-gpui {VERSION} ({GIT_SHA})");
                return;
            }
            "--help" | "-h" => {
                println!("figcraft-gpui {VERSION} ({GIT_SHA})\n\nUsage: figcraft-gpui [FILE.craft.json]\n       figcraft-gpui --version\n       figcraft-gpui --validate-ime-evidence MANIFEST TRACE [BINARY]");
                return;
            }
            flag if flag.starts_with('-') => {
                eprintln!("unknown option: {flag} (try --help)");
                std::process::exit(2);
            }
            path => match figcraft_doc::Document::load(std::path::Path::new(path)) {
                Ok(doc) => initial = Some((doc, format!("Loaded {path}"))),
                Err(e) => {
                    eprintln!("failed to load {path}: {e}");
                    std::process::exit(2);
                }
            },
        }
    }
    application()
        .with_assets(assets::Assets)
        .run(|cx: &mut App| {
            init(cx);
            let bounds = Bounds::centered(None, size(px(1280.0), px(800.0)), cx);
            open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let view = cx.new(|cx| match initial {
                        Some((doc, status)) => CraftApp::with_document(cx, doc, &status),
                        None => CraftApp::new(cx),
                    });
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
