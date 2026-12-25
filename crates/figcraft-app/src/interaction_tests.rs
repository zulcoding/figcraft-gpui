//! Headless interaction tests (`#[gpui::test]` / `TestAppContext`).
//!
//! These port the key Xvfb/xdotool state-machine checks (pan, zoom,
//! marquee, Shift-select, Delete, drag-create clamping, degenerate
//! drags, tool switching, move/resize, undo/redo) to deterministic
//! tests that run inside `cargo test` with no display server.
//!
//! Approach: a real `CraftApp` entity in a `VisualTestContext` window,
//! driving the exact handler methods the canvas element calls
//! (`canvas_mouse_down/move/up`, `canvas_scroll`, `on_key_down/up`)
//! with constructed GPUI events. No app behavior was changed for
//! testability; the only seam is setting `canvas_rect`/`pan`/`zoom`
//! to known values inside the same update closure that drives the
//! handlers, so a redraw cannot overwrite the canvas rect mid-gesture.
//!
//! Not covered here (still Xvfb/manual): actual painting/pixels,
//! frame clipping visuals, text overlay rendering, focus/IME, and
//! GPUI element hit-routing (`on_mouse_up_out` delivery itself — the
//! clamp-on-release logic it feeds is covered below).

use crate::*;
use gpui::{
    ClipboardItem, Entity, EntityInputHandler, Keystroke, Modifiers, TestAppContext,
    VisualTestContext,
};

/// Canvas rect used by every test: origin (0,0), 1000x800, pan (0,0),
/// zoom 1.0 — so screen coords == world coords unless a test says so.
fn setup(cx: &mut TestAppContext) -> (Entity<CraftApp>, &mut VisualTestContext) {
    cx.add_window_view(|_window, cx| CraftApp::new(cx))
}

fn reset_viewport(app: &mut CraftApp) {
    app.canvas_rect.set((0.0, 0.0, 1000.0, 800.0));
    app.pan = (0.0, 0.0);
    app.zoom = 1.0;
}

fn down(x: f32, y: f32) -> MouseDownEvent {
    MouseDownEvent {
        button: MouseButton::Left,
        position: point(px(x), px(y)),
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    }
}

fn down_shift(x: f32, y: f32) -> MouseDownEvent {
    MouseDownEvent {
        modifiers: Modifiers {
            shift: true,
            ..Default::default()
        },
        ..down(x, y)
    }
}

fn moved(x: f32, y: f32) -> MouseMoveEvent {
    MouseMoveEvent {
        position: point(px(x), px(y)),
        pressed_button: Some(MouseButton::Left),
        modifiers: Modifiers::default(),
    }
}

fn up(x: f32, y: f32) -> MouseUpEvent {
    MouseUpEvent {
        button: MouseButton::Left,
        position: point(px(x), px(y)),
        modifiers: Modifiers::default(),
        click_count: 1,
    }
}

fn key(name: &str) -> KeyDownEvent {
    KeyDownEvent {
        keystroke: Keystroke {
            modifiers: Modifiers::default(),
            key: name.to_string(),
            key_char: None,
        },
        is_held: false,
        prefer_character_input: false,
    }
}

fn id_of_kind(app: &CraftApp, kind: NodeKind) -> u64 {
    app.doc
        .flatten()
        .iter()
        .find(|n| n.kind == kind)
        .map(|n| n.id)
        .expect("starter doc has one node of each kind")
}

#[gpui::test]
fn pan_space_drag_exact_offset(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.space_held = true;
        app.canvas_mouse_down(&down(100.0, 100.0), window, cx);
        app.canvas_mouse_move(&moved(200.0, 150.0), window, cx);
        app.canvas_mouse_up(&up(200.0, 150.0), window, cx);
        assert_eq!(app.pan, (100.0, 50.0));
        assert!(matches!(app.drag, Drag::None), "pan drag must reset");
    });
}

#[gpui::test]
fn pan_middle_drag_and_release_resets(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let mut ev = down(300.0, 300.0);
        ev.button = MouseButton::Middle;
        app.canvas_mouse_down_middle(&ev, window, cx);
        app.canvas_mouse_move(&moved(260.0, 340.0), window, cx);
        let mut release = up(260.0, 340.0);
        release.button = MouseButton::Middle;
        app.canvas_mouse_up(&release, window, cx);
        assert_eq!(app.pan, (-40.0, 40.0));
        assert!(matches!(app.drag, Drag::None), "middle-pan must not leak");
        // A later buttonless move must not keep panning.
        app.canvas_mouse_move(&moved(500.0, 500.0), window, cx);
        assert_eq!(app.pan, (-40.0, 40.0));
    });
}

#[gpui::test]
fn zoom_clamp_and_anchor_invariant(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        // World point under the anchor must stay under the anchor.
        let anchor = (400.0, 300.0);
        let before = app.screen_to_world(anchor.0, anchor.1);
        app.zoom_at(anchor.0, anchor.1, 2.0);
        assert_eq!(app.zoom, 2.0);
        let after = app.screen_to_world(anchor.0, anchor.1);
        assert!((before.0 - after.0).abs() < 0.001);
        assert!((before.1 - after.1).abs() < 0.001);
        // Clamps: 10%..800%.
        app.zoom_at(anchor.0, anchor.1, 100.0);
        assert_eq!(app.zoom, 8.0);
        app.zoom_at(anchor.0, anchor.1, 0.0001);
        assert_eq!(app.zoom, 0.1);
        // Ctrl+wheel up (positive lines delta) zooms IN (MVP-2 bug).
        reset_viewport(app);
        let ev = ScrollEvent {
            position: point(px(400.0), px(300.0)),
            delta: ScrollDelta::Lines(point(0.0, 3.0)),
            modifiers: Modifiers {
                control: true,
                ..Default::default()
            },
            ..Default::default()
        };
        app.canvas_scroll(&ev, window, cx);
        assert!(app.zoom > 1.0, "wheel-up must zoom in, got {}", app.zoom);
    });
}

#[gpui::test]
fn marquee_selects_intersecting_nodes(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        // Start on empty canvas, marquee over the whole starter frame.
        app.canvas_mouse_down(&down(50.0, 50.0), window, cx);
        app.canvas_mouse_move(&moved(800.0, 620.0), window, cx);
        app.canvas_mouse_up(&up(800.0, 620.0), window, cx);
        assert_eq!(app.selection.len(), 4, "frame + 3 children");
        assert!(matches!(app.drag, Drag::None));
    });
}

#[gpui::test]
fn shift_click_multi_select_and_toggle(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let rect = id_of_kind(app, NodeKind::Rectangle);
        let ellipse = id_of_kind(app, NodeKind::Ellipse);
        // Click rectangle centre (140..340, 120..260).
        app.canvas_mouse_down(&down(240.0, 190.0), window, cx);
        app.canvas_mouse_up(&up(240.0, 190.0), window, cx);
        assert_eq!(app.selection, vec![rect]);
        // Shift-click ellipse centre (400..560, 140..300) adds it.
        app.canvas_mouse_down(&down_shift(480.0, 220.0), window, cx);
        app.canvas_mouse_up(&up(480.0, 220.0), window, cx);
        assert_eq!(app.selection.len(), 2);
        assert!(app.selection.contains(&rect) && app.selection.contains(&ellipse));
        // Shift-click rectangle again toggles it off.
        app.canvas_mouse_down(&down_shift(240.0, 190.0), window, cx);
        app.canvas_mouse_up(&up(240.0, 190.0), window, cx);
        assert_eq!(app.selection, vec![ellipse]);
    });
}

#[gpui::test]
fn delete_selection_undo_redo(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, _window, cx| {
        reset_viewport(app);
        app.selection = vec![
            id_of_kind(app, NodeKind::Rectangle),
            id_of_kind(app, NodeKind::Ellipse),
        ];
        app.delete_selection(cx);
        assert_eq!(app.doc.node_count(), 2);
        assert!(app.selection.is_empty());
        app.undo(cx);
        assert_eq!(app.doc.node_count(), 4);
        app.redo(cx);
        assert_eq!(app.doc.node_count(), 2);
        app.undo(cx);
        assert_eq!(app.doc.node_count(), 4);
    });
}

#[gpui::test]
fn drag_create_commits_and_selects_new_node(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.set_tool(Tool::Rectangle, cx);
        // Empty area right of the starter frame: top-level node.
        app.canvas_mouse_down(&down(800.0, 100.0), window, cx);
        app.canvas_mouse_move(&moved(950.0, 250.0), window, cx);
        app.canvas_mouse_up(&up(950.0, 250.0), window, cx);
        assert_eq!(app.doc.node_count(), 5);
        assert_eq!(app.selection.len(), 1);
        let node = app.doc.find(app.selection[0]).unwrap();
        assert_eq!(node.kind, NodeKind::Rectangle);
        assert_eq!(
            (node.x, node.y, node.w, node.h),
            (800.0, 100.0, 150.0, 150.0)
        );
        assert!(matches!(app.drag, Drag::None));
    });
}

#[gpui::test]
fn drag_create_release_outside_canvas_clamps(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app); // canvas world rect: (0,0,1000,800)
        app.set_tool(Tool::Rectangle, cx);
        app.canvas_mouse_down(&down(700.0, 500.0), window, cx);
        app.canvas_mouse_move(&moved(900.0, 700.0), window, cx);
        // Release far outside the canvas (on_mouse_up_out path): the
        // commit position clamps to the canvas corner (1000, 800).
        app.canvas_mouse_up(&up(2000.0, 2000.0), window, cx);
        assert_eq!(app.doc.node_count(), 5);
        let node = app.doc.find(app.selection[0]).unwrap();
        assert_eq!(
            (node.x, node.y, node.w, node.h),
            (700.0, 500.0, 300.0, 300.0)
        );
    });
}

#[gpui::test]
fn degenerate_drag_does_not_commit_and_resets(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.set_tool(Tool::Rectangle, cx);
        app.canvas_mouse_down(&down(800.0, 100.0), window, cx);
        app.canvas_mouse_up(&up(802.0, 102.0), window, cx); // 2x2 < 4x4
        assert_eq!(app.doc.node_count(), 4, "degenerate create must not commit");
        assert!(matches!(app.drag, Drag::None));
        // Degenerate marquee commits nothing (empty-canvas mousedown
        // already cleared the selection; the 1x1 release adds nothing).
        app.set_tool(Tool::Select, cx);
        app.selection = vec![id_of_kind(app, NodeKind::Rectangle)];
        app.canvas_mouse_down(&down(50.0, 50.0), window, cx);
        app.canvas_mouse_up(&up(51.0, 51.0), window, cx);
        assert!(app.selection.is_empty());
        assert!(matches!(app.drag, Drag::None));
    });
}

#[gpui::test]
fn tool_switching_via_keys(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        for (name, tool) in [
            ("r", Tool::Rectangle),
            ("f", Tool::Frame),
            ("o", Tool::Ellipse),
            ("t", Tool::Text),
            ("v", Tool::Select),
        ] {
            app.on_key_down(&key(name), window, cx);
            assert_eq!(app.tool, tool, "key {name}");
        }
        // Space (Linux GPUI reports "space") arms pan; key-up disarms.
        app.on_key_down(&key("space"), window, cx);
        assert!(app.space_held);
        app.on_key_up(
            &KeyUpEvent {
                keystroke: Keystroke {
                    modifiers: Modifiers::default(),
                    key: "space".to_string(),
                    key_char: None,
                },
            },
            window,
            cx,
        );
        assert!(!app.space_held);
    });
}

#[gpui::test]
fn move_drag_moves_node_and_undo_restores(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let rect = id_of_kind(app, NodeKind::Rectangle);
        app.canvas_mouse_down(&down(240.0, 190.0), window, cx);
        app.canvas_mouse_move(&moved(270.0, 210.0), window, cx);
        app.canvas_mouse_up(&up(270.0, 210.0), window, cx);
        let node = app.doc.find(rect).unwrap();
        assert_eq!((node.x, node.y), (170.0, 140.0), "+30/+20 move");
        app.undo(cx);
        let node = app.doc.find(rect).unwrap();
        assert_eq!((node.x, node.y), (140.0, 120.0), "undo restores");
    });
}

#[gpui::test]
fn resize_handle_drag_resizes_node(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let rect = id_of_kind(app, NodeKind::Rectangle);
        app.selection = vec![rect];
        // Bottom-right handle of rect (140,120,200,140) is (340,260).
        app.canvas_mouse_down(&down(340.0, 260.0), window, cx);
        app.canvas_mouse_move(&moved(380.0, 290.0), window, cx);
        app.canvas_mouse_up(&up(380.0, 290.0), window, cx);
        let node = app.doc.find(rect).unwrap();
        assert_eq!(
            (node.x, node.y, node.w, node.h),
            (140.0, 120.0, 240.0, 170.0)
        );
        assert!(matches!(app.drag, Drag::None));
    });
}

fn ctrl_key(name: &str) -> KeyDownEvent {
    KeyDownEvent {
        keystroke: Keystroke {
            modifiers: Modifiers {
                control: true,
                ..Default::default()
            },
            key: name.to_string(),
            key_char: None,
        },
        is_held: false,
        prefer_character_input: false,
    }
}

#[gpui::test]
fn ctrl_d_duplicates_with_offset_selects_clone_and_undoes(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let rect = id_of_kind(app, NodeKind::Rectangle);
        let frame = id_of_kind(app, NodeKind::Frame);
        app.selection = vec![rect];
        app.on_key_down(&ctrl_key("d"), window, cx);
        assert_eq!(app.doc.node_count(), 5);
        assert_eq!(app.selection.len(), 1);
        let clone = app.selection[0];
        assert_ne!(clone, rect);
        assert_eq!(
            app.doc.parent_id(clone),
            Some(frame),
            "clone stays in frame"
        );
        let node = app.doc.find(clone).unwrap();
        assert_eq!((node.x, node.y), (156.0, 136.0), "starter rect +16/+16");
        // One Ctrl+Z removes exactly the duplicate.
        app.on_key_down(&ctrl_key("z"), window, cx);
        assert_eq!(app.doc.node_count(), 4);
        assert!(app.doc.find(clone).is_none());
    });
}

#[gpui::test]
fn ctrl_c_v_pastes_sibling_and_into_selected_frame(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let rect = id_of_kind(app, NodeKind::Rectangle);
        let frame = id_of_kind(app, NodeKind::Frame);
        app.selection = vec![rect];
        app.on_key_down(&ctrl_key("c"), window, cx);
        assert_eq!(app.clipboard.nodes.len(), 1);
        // Paste with the rect selected: sibling inside the frame, +16.
        app.on_key_down(&ctrl_key("v"), window, cx);
        assert_eq!(app.doc.node_count(), 5);
        let pasted = app.selection[0];
        assert_eq!(app.doc.parent_id(pasted), Some(frame));
        assert_eq!(app.doc.find(pasted).unwrap().x, 156.0);
        // Select the frame and paste again: child of the frame, bbox
        // at frame origin + (16, 16) = (116, 96).
        app.selection = vec![frame];
        app.on_key_down(&ctrl_key("v"), window, cx);
        assert_eq!(app.doc.node_count(), 6);
        let pasted2 = app.selection[0];
        assert_ne!(pasted2, pasted);
        assert_eq!(app.doc.parent_id(pasted2), Some(frame));
        let node = app.doc.find(pasted2).unwrap();
        assert_eq!((node.x, node.y), (116.0, 96.0));
    });
}

#[gpui::test]
fn z_order_shortcut_changes_child_order_and_undoes(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let frame = id_of_kind(app, NodeKind::Frame);
        let rect = id_of_kind(app, NodeKind::Rectangle);
        let order = |app: &CraftApp| {
            app.doc
                .find(frame)
                .unwrap()
                .children
                .iter()
                .map(|n| n.id)
                .collect::<Vec<_>>()
        };
        let before = order(app);
        assert_eq!(before[0], rect, "rect starts at the back");
        app.selection = vec![rect];
        app.on_key_down(&ctrl_key("]"), window, cx);
        let after = order(app);
        assert_eq!(after[1], rect, "Ctrl+] brings forward one step");
        assert_eq!(after[0], before[1]);
        app.on_key_down(&ctrl_key("z"), window, cx);
        assert_eq!(order(app), before, "undo restores z-order");
        // Ctrl+Shift+] (reported as "}") brings to front.
        app.selection = vec![rect];
        app.on_key_down(&ctrl_key("}"), window, cx);
        assert_eq!(*order(app).last().unwrap(), rect);
    });
}

#[gpui::test]
fn reparent_handler_preserves_world_position(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, _window, cx| {
        reset_viewport(app);
        let frame = id_of_kind(app, NodeKind::Frame);
        let rect = id_of_kind(app, NodeKind::Rectangle);
        app.selection = vec![rect];
        // Out of the frame to root: world coords unchanged.
        app.reparent_selection_out(cx);
        assert_eq!(app.doc.parent_id(rect), None);
        let node = app.doc.find(rect).unwrap();
        assert_eq!((node.x, node.y), (140.0, 120.0));
        // Back into the (only) frame via the layers handler.
        app.reparent_selection_into_frame(cx);
        assert_eq!(app.doc.parent_id(rect), Some(frame));
        let node = app.doc.find(rect).unwrap();
        assert_eq!((node.x, node.y), (140.0, 120.0), "world position kept");
        // Each reparent is one undo step.
        app.undo(cx);
        assert_eq!(app.doc.parent_id(rect), None);
        app.undo(cx);
        assert_eq!(app.doc.parent_id(rect), Some(frame));
    });
}

#[gpui::test]
fn ctrl_shift_e_exports_png_file(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    let path = CraftApp::png_path();
    let _ = std::fs::remove_file(&path);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let mut ev = ctrl_key("e");
        ev.keystroke.modifiers.shift = true;
        app.on_key_down(&ev, window, cx);
        assert!(
            app.status.contains("Exported PNG (document, 2x)"),
            "status: {}",
            app.status
        );
    });
    let bytes = std::fs::read(&path).expect("document.png written");
    let _ = std::fs::remove_file(&path);
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "PNG magic bytes");
    // IHDR width/height are big-endian u32 at bytes 16..24.
    let width = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
    assert!(width > 0 && height > 0, "dimensions {width}x{height}");
}

// --- PR #9 inline text editing -------------------------------------------

fn char_key(text: &str) -> KeyDownEvent {
    KeyDownEvent {
        keystroke: Keystroke {
            modifiers: Modifiers::default(),
            key: text.to_string(),
            key_char: Some(text.to_string()),
        },
        is_held: false,
        prefer_character_input: false,
    }
}

fn type_text(app: &mut CraftApp, window: &mut Window, cx: &mut Context<CraftApp>, text: &str) {
    // Real platform path (PR #10): key handler lets plain chars
    // propagate, platform inserts via replace_text_in_range.
    for ch in text.chars() {
        app.on_key_down(&char_key(&ch.to_string()), window, cx);
        app.replace_text_in_range(None, &ch.to_string(), window, cx);
    }
}

fn ctrl_shift_key(name: &str) -> KeyDownEvent {
    let mut ev = ctrl_key(name);
    ev.keystroke.modifiers.shift = true;
    ev
}

#[gpui::test]
fn text_tool_click_creates_edits_types_and_commits_one_undo(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.set_tool(Tool::Text, cx);
        // Click (no drag) on empty canvas right of the starter frame.
        app.canvas_mouse_down(&down(800.0, 100.0), window, cx);
        app.canvas_mouse_up(&up(800.0, 100.0), window, cx);
        assert_eq!(app.doc.node_count(), 5);
        assert!(app.text_edit.is_some(), "editing starts on create");
        assert_eq!(app.tool, Tool::Select);
        // Tool shortcut letters type instead of switching tools.
        type_text(app, window, cx, "Vrft");
        assert_eq!(app.tool, Tool::Select, "typing must not switch tool");
        let id = app.selection[0];
        assert_eq!(app.doc.find(id).unwrap().text, "", "doc untouched mid-edit");
        // Click outside commits.
        app.canvas_mouse_down(&down(60.0, 60.0), window, cx);
        app.canvas_mouse_up(&up(60.0, 60.0), window, cx);
        assert!(app.text_edit.is_none());
        assert_eq!(app.doc.find(id).unwrap().text, "Vrft");
        assert_eq!(app.history.undo_depth(), 1, "create+edit = one undo entry");
        // Save/load + SVG/PNG reflect committed text.
        let json = app.doc.to_json().unwrap();
        let loaded = Document::from_json(&json).unwrap();
        assert_eq!(loaded.find(id).unwrap().text, "Vrft");
        assert!(app.doc.to_svg().contains("Vrft"));
        let png = figcraft_export::export_png(&app.doc, figcraft_export::PngOptions::default())
            .expect("png export");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        // Single undo removes the created node entirely.
        app.undo(cx);
        assert_eq!(app.doc.node_count(), 4);
        assert!(app.doc.find(id).is_none());
        app.redo(cx);
        assert_eq!(app.doc.find(id).unwrap().text, "Vrft");
    });
}

#[gpui::test]
fn double_click_existing_text_edits_without_duplicating(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let text = id_of_kind(app, NodeKind::Text); // (140,320,320,40)
        let mut dbl = down(200.0, 335.0);
        dbl.click_count = 2;
        app.canvas_mouse_down(&dbl, window, cx);
        assert!(app.text_edit.is_some());
        assert_eq!(app.doc.node_count(), 4, "no duplicate node");
        app.on_key_down(&key("end"), window, cx);
        type_text(app, window, cx, "!");
        app.on_key_down(&key("enter"), window, cx);
        assert!(app.text_edit.is_none());
        assert_eq!(app.doc.find(text).unwrap().text, "Hello, Figcraft GPUI!");
        assert_eq!(app.history.undo_depth(), 1);
        app.undo(cx);
        assert_eq!(app.doc.find(text).unwrap().text, "Hello, Figcraft GPUI");
    });
}

#[gpui::test]
fn escape_cancels_existing_and_new_without_undo(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let text = id_of_kind(app, NodeKind::Text);
        let mut dbl = down(200.0, 335.0);
        dbl.click_count = 2;
        app.canvas_mouse_down(&dbl, window, cx);
        type_text(app, window, cx, "XYZ");
        app.on_key_down(&key("escape"), window, cx);
        assert!(app.text_edit.is_none());
        assert_eq!(app.doc.find(text).unwrap().text, "Hello, Figcraft GPUI");
        assert_eq!(app.history.undo_depth(), 0, "cancel records no undo");
        // New node cancelled: removed, no empty node, no undo.
        app.set_tool(Tool::Text, cx);
        app.canvas_mouse_down(&down(800.0, 100.0), window, cx);
        app.canvas_mouse_up(&up(800.0, 100.0), window, cx);
        assert_eq!(app.doc.node_count(), 5);
        type_text(app, window, cx, "draft");
        app.on_key_down(&key("escape"), window, cx);
        assert_eq!(app.doc.node_count(), 4, "cancelled new node removed");
        assert_eq!(app.history.undo_depth(), 0);
        // New node committed empty: also removed, no undo.
        app.set_tool(Tool::Text, cx);
        app.canvas_mouse_down(&down(800.0, 100.0), window, cx);
        app.canvas_mouse_up(&up(800.0, 100.0), window, cx);
        app.on_key_down(&key("enter"), window, cx);
        assert_eq!(app.doc.node_count(), 4);
        assert_eq!(app.history.undo_depth(), 0);
    });
}

#[gpui::test]
fn text_editor_cursor_selection_and_zoom_rect(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let text = id_of_kind(app, NodeKind::Text); // (140,320,320,40)
        let mut dbl = down(200.0, 335.0);
        dbl.click_count = 2;
        app.canvas_mouse_down(&dbl, window, cx);
        // Editor rect follows zoom 50/100/200%.
        for (zoom, expect) in [
            (0.5, (70.0, 160.0, 160.0, 20.0)),
            (1.0, (140.0, 320.0, 320.0, 40.0)),
            (2.0, (280.0, 640.0, 640.0, 80.0)),
        ] {
            app.zoom = zoom;
            assert_eq!(app.text_editor_rect(), Some(expect), "zoom {zoom}");
        }
        app.zoom = 1.0;
        // Ctrl+A select all, typing replaces; backspace/delete work.
        app.on_key_down(&ctrl_key("a"), window, cx);
        type_text(app, window, cx, "Hi");
        app.on_key_down(&key("backspace"), window, cx);
        type_text(app, window, cx, "ey");
        // Shift+Left selects "y", typing replaces it.
        let mut shift_left = key("left");
        shift_left.keystroke.modifiers.shift = true;
        app.on_key_down(&shift_left, window, cx);
        type_text(app, window, cx, "llo");
        // Home + Delete removes first char; End appends.
        app.on_key_down(&key("home"), window, cx);
        app.on_key_down(&key("delete"), window, cx);
        app.on_key_down(&key("end"), window, cx);
        type_text(app, window, cx, "!");
        app.on_key_down(&key("enter"), window, cx);
        assert_eq!(app.doc.find(text).unwrap().text, "ello!");
        assert_eq!(app.history.undo_depth(), 1);
    });
}

// --- PR #10 IME + clipboard ----------------------------------------------

#[gpui::test]
fn ime_composition_marked_cancel_and_commit_no_double(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let text = id_of_kind(app, NodeKind::Text);
        let mut dbl = down(200.0, 335.0);
        dbl.click_count = 2;
        app.canvas_mouse_down(&dbl, window, cx);
        app.on_key_down(&key("end"), window, cx);
        // Composition: preedit marked, doc untouched, not final.
        app.replace_and_mark_text_in_range(None, "にほ", None, window, cx);
        let s = app.text_edit.as_ref().unwrap();
        assert!(s.marked.is_some());
        assert!(s.buffer.ends_with("にほ"));
        assert_eq!(app.doc.find(text).unwrap().text, "Hello, Figcraft GPUI");
        assert_eq!(app.marked_text_range(window, cx), Some(20..22));
        // Update composition, then Escape cancels composition only.
        app.replace_and_mark_text_in_range(None, "にほん", None, window, cx);
        app.on_key_down(&key("escape"), window, cx);
        assert!(app.text_edit.is_some(), "escape cancels composition first");
        let s = app.text_edit.as_ref().unwrap();
        assert_eq!(s.buffer, "Hello, Figcraft GPUI");
        assert!(s.marked.is_none());
        // Compose again and commit via replace_text: exactly once.
        app.replace_and_mark_text_in_range(None, "日本", None, window, cx);
        app.replace_text_in_range(None, "日本", window, cx);
        let s = app.text_edit.as_ref().unwrap();
        assert_eq!(s.buffer, "Hello, Figcraft GPUI日本");
        assert!(s.marked.is_none());
        app.on_key_down(&key("enter"), window, cx);
        assert_eq!(app.doc.find(text).unwrap().text, "Hello, Figcraft GPUI日本");
        assert_eq!(app.history.undo_depth(), 1);
    });
}

#[gpui::test]
fn grapheme_emoji_combining_cursor_delete(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.set_tool(Tool::Text, cx);
        app.canvas_mouse_down(&down(800.0, 100.0), window, cx);
        app.canvas_mouse_up(&up(800.0, 100.0), window, cx);
        // Family ZWJ emoji + flag + e+combining acute: 3 graphemes.
        type_text(app, window, cx, "👨‍👩‍👧🇮🇩e\u{301}");
        let s = app.text_edit.as_ref().unwrap();
        assert_eq!(s.buffer, "👨‍👩‍👧🇮🇩e\u{301}");
        // Backspace removes whole graphemes, never partial UTF-8.
        app.on_key_down(&key("backspace"), window, cx);
        assert_eq!(app.text_edit.as_ref().unwrap().buffer, "👨‍👩‍👧🇮🇩");
        app.on_key_down(&key("backspace"), window, cx);
        assert_eq!(app.text_edit.as_ref().unwrap().buffer, "👨‍👩‍👧");
        // Left moves one grapheme; Delete removes it whole.
        app.on_key_down(&key("left"), window, cx);
        assert_eq!(app.text_edit.as_ref().unwrap().cursor, 0);
        app.on_key_down(&key("delete"), window, cx);
        assert_eq!(app.text_edit.as_ref().unwrap().buffer, "");
        assert!(app.doc.node_count() == 5, "delete mid-edit keeps node");
        app.on_key_down(&key("escape"), window, cx);
        assert_eq!(app.doc.node_count(), 4);
    });
}

#[gpui::test]
fn os_clipboard_copy_cut_paste_and_node_clipboard_outside(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let text = id_of_kind(app, NodeKind::Text);
        let mut dbl = down(200.0, 335.0);
        dbl.click_count = 2;
        app.canvas_mouse_down(&dbl, window, cx);
        app.on_key_down(&ctrl_key("a"), window, cx);
        app.on_key_down(&ctrl_key("c"), window, cx);
        assert_eq!(
            cx.read_from_clipboard().and_then(|i| i.text()).as_deref(),
            Some("Hello, Figcraft GPUI")
        );
        app.on_key_down(&ctrl_key("x"), window, cx);
        assert_eq!(app.text_edit.as_ref().unwrap().buffer, "");
        // Paste multiline from OS clipboard.
        cx.write_to_clipboard(ClipboardItem::new_string("Baris satu\nBaris dua".into()));
        app.on_key_down(&ctrl_key("v"), window, cx);
        assert_eq!(
            app.text_edit.as_ref().unwrap().buffer,
            "Baris satu\nBaris dua"
        );
        app.on_key_down(&key("enter"), window, cx);
        assert_eq!(app.doc.find(text).unwrap().text, "Baris satu\nBaris dua");
        // Outside editing Ctrl+C/V is the internal node clipboard.
        app.selection = vec![text];
        app.on_key_down(&ctrl_key("c"), window, cx);
        app.on_key_down(&ctrl_key("v"), window, cx);
        assert_eq!(app.doc.node_count(), 5, "node paste still works");
    });
}

#[gpui::test]
fn session_undo_redo_and_chrome_delete_mid_edit(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let text = id_of_kind(app, NodeKind::Text);
        let mut dbl = down(200.0, 335.0);
        dbl.click_count = 2;
        app.canvas_mouse_down(&dbl, window, cx);
        app.on_key_down(&key("end"), window, cx);
        type_text(app, window, cx, "ABC");
        // Ctrl+Z mid-edit: session undo only, doc history untouched.
        app.on_key_down(&ctrl_key("z"), window, cx);
        assert_eq!(
            app.text_edit.as_ref().unwrap().buffer,
            "Hello, Figcraft GPUIAB"
        );
        assert_eq!(app.history.undo_depth(), 0);
        app.on_key_down(&ctrl_shift_key("z"), window, cx);
        assert_eq!(
            app.text_edit.as_ref().unwrap().buffer,
            "Hello, Figcraft GPUIABC"
        );
        // Chrome Delete mid-edit commits first, then deletes node.
        app.do_action(ActionKind::Delete, cx);
        assert!(app.text_edit.is_none());
        assert!(app.doc.find(text).is_none());
        // Undo restores deleted node with committed text, then edit.
        app.undo(cx);
        assert_eq!(app.doc.find(text).unwrap().text, "Hello, Figcraft GPUIABC");
        app.undo(cx);
        assert_eq!(app.doc.find(text).unwrap().text, "Hello, Figcraft GPUI");
    });
}

#[gpui::test]
fn empty_existing_text_edit_commits_empty(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let text = id_of_kind(app, NodeKind::Text);
        let mut dbl = down(200.0, 335.0);
        dbl.click_count = 2;
        app.canvas_mouse_down(&dbl, window, cx);
        app.on_key_down(&ctrl_key("a"), window, cx);
        app.on_key_down(&key("backspace"), window, cx);
        app.on_key_down(&key("enter"), window, cx);
        assert_eq!(app.doc.find(text).unwrap().text, "");
        assert_eq!(app.history.undo_depth(), 1);
        app.undo(cx);
        assert_eq!(app.doc.find(text).unwrap().text, "Hello, Figcraft GPUI");
    });
}

#[gpui::test]
fn paste_crlf_normalised_and_chrome_flushes_marked(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let text = id_of_kind(app, NodeKind::Text);
        let mut dbl = down(200.0, 335.0);
        dbl.click_count = 2;
        app.canvas_mouse_down(&dbl, window, cx);
        app.on_key_down(&ctrl_key("a"), window, cx);
        cx.write_to_clipboard(ClipboardItem::new_string("Satu\r\nDua\rTiga".into()));
        app.on_key_down(&ctrl_key("v"), window, cx);
        assert_eq!(app.text_edit.as_ref().unwrap().buffer, "Satu\nDua\nTiga");
        // Live composition + chrome Save action: marked flushed into
        // committed text, session closed.
        app.replace_and_mark_text_in_range(None, "日本", None, window, cx);
        assert!(app.text_edit.as_ref().unwrap().marked.is_some());
        app.do_action(ActionKind::ExportSvg, cx);
        assert!(app.text_edit.is_none());
        assert_eq!(app.doc.find(text).unwrap().text, "Satu\nDua\nTiga日本");
    });
}

// --- PR #13 cursor hit-testing -------------------------------------------

#[gpui::test]
fn click_positions_cursor_start_middle_end_and_clamps(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let text = id_of_kind(app, NodeKind::Text); // (140,320,320,40)
        let mut dbl = down(141.0, 330.0);
        dbl.click_count = 2;
        app.canvas_mouse_down(&dbl, window, cx);
        app.canvas_mouse_up(&up(141.0, 330.0), window, cx);
        assert_eq!(app.text_edit.as_ref().unwrap().cursor, 0, "click at start");
        // Far right inside node, beyond text end: clamps to end.
        app.canvas_mouse_down(&down(455.0, 330.0), window, cx);
        app.canvas_mouse_up(&up(455.0, 330.0), window, cx);
        assert_eq!(app.text_edit.as_ref().unwrap().cursor, 20, "clamp to end");
        // Middle click lands strictly inside, selection collapsed.
        app.canvas_mouse_down(&down(200.0, 330.0), window, cx);
        app.canvas_mouse_up(&up(200.0, 330.0), window, cx);
        let s = app.text_edit.as_ref().unwrap();
        assert!(s.cursor > 0 && s.cursor < 20, "middle cursor {}", s.cursor);
        assert_eq!(s.anchor, s.cursor);
        assert_eq!(app.doc.find(text).unwrap().text, "Hello, Figcraft GPUI");
        app.on_key_down(&key("escape"), window, cx);
        assert_eq!(app.history.undo_depth(), 0, "cursor moves record no undo");
    });
}

#[gpui::test]
fn shift_click_and_drag_select_text(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let mut dbl = down(141.0, 330.0);
        dbl.click_count = 2;
        app.canvas_mouse_down(&dbl, window, cx);
        app.canvas_mouse_up(&up(141.0, 330.0), window, cx);
        // Shift-click extends from anchor 0.
        app.canvas_mouse_down(&down_shift(455.0, 330.0), window, cx);
        app.canvas_mouse_up(&up(455.0, 330.0), window, cx);
        let s = app.text_edit.as_ref().unwrap();
        assert_eq!((s.anchor, s.cursor), (0, 20), "shift-click select all");
        // Drag from start to end selects; typing replaces, one undo.
        app.canvas_mouse_down(&down(141.0, 330.0), window, cx);
        app.canvas_mouse_move(&moved(455.0, 330.0), window, cx);
        app.canvas_mouse_up(&up(455.0, 330.0), window, cx);
        let s = app.text_edit.as_ref().unwrap();
        assert_eq!(s.selection_range(), (0, 20), "drag select all");
        type_text(app, window, cx, "Baru");
        app.on_key_down(&key("enter"), window, cx);
        assert_eq!(app.history.undo_depth(), 1);
    });
}

#[gpui::test]
fn cursor_hit_test_consistent_across_zoom_and_pan(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let mut dbl = down(200.0, 330.0);
        dbl.click_count = 2;
        app.canvas_mouse_down(&dbl, window, cx);
        app.canvas_mouse_up(&up(200.0, 330.0), window, cx);
        // Same world point (200,330) at every zoom/pan => same offset.
        let mut offsets = Vec::new();
        for (zoom, pan) in [
            (0.5, (0.0, 0.0)),
            (1.0, (0.0, 0.0)),
            (2.0, (0.0, 0.0)),
            (4.0, (0.0, 0.0)),
            (1.0, (37.0, -21.0)),
            (2.0, (-80.0, 45.0)),
        ] {
            app.zoom = zoom;
            app.pan = pan;
            let (sx, sy) = (200.0 * zoom + pan.0, 330.0 * zoom + pan.1);
            app.canvas_mouse_down(&down(sx, sy), window, cx);
            app.canvas_mouse_up(&up(sx, sy), window, cx);
            offsets.push(app.text_edit.as_ref().unwrap().cursor);
        }
        assert!(
            offsets.iter().all(|&o| o == offsets[0]),
            "zoom/pan offsets {offsets:?}"
        );
        assert!(offsets[0] > 0 && offsets[0] < 20);
    });
}

#[gpui::test]
fn click_in_emoji_cjk_buffer_lands_on_grapheme_boundary(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.set_tool(Tool::Text, cx);
        app.canvas_mouse_down(&down(800.0, 100.0), window, cx);
        app.canvas_mouse_up(&up(800.0, 100.0), window, cx);
        // Mixed Latin/CJK/emoji/combining.
        type_text(app, window, cx, "A日👨‍👩‍👧e\u{301}Z");
        let buffer = app.text_edit.as_ref().unwrap().buffer.clone();
        let boundaries: Vec<usize> = buffer
            .char_indices()
            .map(|(i, _)| i)
            .chain([buffer.len()])
            .collect();
        for x in [801.0, 815.0, 830.0, 850.0, 880.0, 1000.0] {
            app.canvas_mouse_down(&down(x, 110.0), window, cx);
            app.canvas_mouse_up(&up(x, 110.0), window, cx);
            let cursor = app.text_edit.as_ref().unwrap().cursor;
            assert!(
                boundaries.contains(&cursor),
                "cursor {cursor} not char boundary"
            );
            // Never inside the ZWJ family grapheme.
            let fam_start = buffer.find('👨').unwrap();
            let fam_end = fam_start + "👨‍👩‍👧".len();
            assert!(
                cursor <= fam_start || cursor >= fam_end,
                "cursor {cursor} inside family grapheme"
            );
            let comb = buffer.find('e').unwrap();
            assert_ne!(cursor, comb + 1, "cursor between e and combining mark");
        }
        app.on_key_down(&key("escape"), window, cx);
    });
}

#[gpui::test]
fn click_during_composition_commits_marked_once(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let text = id_of_kind(app, NodeKind::Text);
        let mut dbl = down(455.0, 330.0);
        dbl.click_count = 2;
        app.canvas_mouse_down(&dbl, window, cx);
        app.canvas_mouse_up(&up(455.0, 330.0), window, cx);
        app.replace_and_mark_text_in_range(None, "日本", None, window, cx);
        assert!(app.text_edit.as_ref().unwrap().marked.is_some());
        // Click at start: preedit kept exactly once, cursor moves.
        app.canvas_mouse_down(&down(141.0, 330.0), window, cx);
        app.canvas_mouse_up(&up(141.0, 330.0), window, cx);
        let s = app.text_edit.as_ref().unwrap();
        assert_eq!(s.buffer, "Hello, Figcraft GPUI日本");
        assert!(s.marked.is_none());
        assert_eq!(s.cursor, 0);
        // Platform bounds/character index use shaped layout, no panic.
        let bounds = app.bounds_for_range(20..22, Bounds::default(), window, cx);
        assert!(bounds.is_some());
        assert_eq!(
            app.character_index_for_point(point(px(141.0), px(330.0)), window, cx),
            Some(0)
        );
        app.on_key_down(&key("enter"), window, cx);
        assert_eq!(app.doc.find(text).unwrap().text, "Hello, Figcraft GPUI日本");
        assert_eq!(app.history.undo_depth(), 1);
    });
}

#[gpui::test]
fn align_and_distribute_one_undo_each(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, _window, cx| {
        reset_viewport(app);
        // Starter: frame 100,80 640x480; rect 140,120; ellipse 400,140; text 140,320.
        let rect = id_of_kind(app, NodeKind::Rectangle);
        let ellipse = id_of_kind(app, NodeKind::Ellipse);
        let text = id_of_kind(app, NodeKind::Text);
        app.selection = vec![rect, ellipse];
        app.align_selection(Align::Left, cx);
        assert_eq!(app.doc.find(ellipse).unwrap().x, 140.0);
        assert_eq!(app.history.undo_depth(), 1);
        app.undo(cx);
        assert_eq!(app.doc.find(ellipse).unwrap().x, 400.0);
        app.redo(cx);
        assert_eq!(app.doc.find(ellipse).unwrap().x, 140.0);
        // Distribute 3 vertically: outer edges fixed, equal gaps.
        app.selection = vec![rect, ellipse, text];
        app.distribute_selection(Distribute::Vertical, cx);
        let tops: Vec<f32> = [rect, ellipse, text]
            .iter()
            .map(|id| app.doc.find(*id).unwrap().y)
            .collect();
        assert_eq!(tops[0], 120.0);
        assert_eq!(app.doc.find(text).unwrap().bottom(), 360.0);
        assert_eq!(app.history.undo_depth(), 2);
    });
}

#[gpui::test]
fn move_drag_snaps_to_edge_with_guide_and_one_undo(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let rect = id_of_kind(app, NodeKind::Rectangle); // 140,120 200x140
                                                         // Grab rect, drag so its left edge lands 4px right of frame
                                                         // left edge (100): proposed x=104, snap correction -4 -> 100.
        app.canvas_mouse_down(&down(200.0, 180.0), window, cx);
        app.canvas_mouse_move(&moved(164.0, 180.0), window, cx);
        assert_eq!(app.doc.find(rect).unwrap().x, 100.0);
        assert_eq!(app.guides.len(), 1);
        assert!(app.guides[0].vertical && app.guides[0].pos == 100.0);
        app.canvas_mouse_up(&up(164.0, 180.0), window, cx);
        assert!(app.guides.is_empty(), "guides clear after drag");
        assert_eq!(app.history.undo_depth(), 1);
        app.undo(cx);
        assert_eq!(app.doc.find(rect).unwrap().x, 140.0);
        // Alt bypass: same drag with Alt held does not snap.
        app.canvas_mouse_down(&down(200.0, 180.0), window, cx);
        let mut alt_move = moved(164.0, 180.0);
        alt_move.modifiers.alt = true;
        app.canvas_mouse_move(&alt_move, window, cx);
        assert_eq!(app.doc.find(rect).unwrap().x, 104.0);
        assert!(app.guides.is_empty());
        app.canvas_mouse_up(&up(164.0, 180.0), window, cx);
    });
}

// --- PR #17 Properties fields (reusable input + IME) --------------------

#[gpui::test]
fn properties_name_ime_commit_one_undo(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let rect = id_of_kind(app, NodeKind::Rectangle);
        app.selection = vec![rect];
        app.activate_field(FieldId::Name, window, cx);
        // Select-all on focus; IME composition is marked, doc untouched.
        let f = &app.fields[FieldId::Name.idx()];
        assert_eq!(f.input.selection_range(), (0, f.input.buffer.len()));
        app.replace_and_mark_text_in_range(None, "にほ", None, window, cx);
        assert!(app.fields[FieldId::Name.idx()].input.marked.is_some());
        assert!(app.accepts_text_input(window, cx));
        // Escape cancels composition only, field stays active.
        app.field_key_down(FieldId::Name, &key("escape"), window, cx);
        assert_eq!(app.active_field, Some(FieldId::Name));
        assert_eq!(app.fields[FieldId::Name.idx()].input.buffer, "");
        type_text(app, window, cx, "Kotak 日本");
        app.field_key_down(FieldId::Name, &key("enter"), window, cx);
        assert_eq!(app.active_field, None);
        assert_eq!(app.doc.find(rect).unwrap().name, "Kotak 日本");
        assert_eq!(app.history.undo_depth(), 1, "one undo per field commit");
        app.undo(cx);
        assert_ne!(app.doc.find(rect).unwrap().name, "Kotak 日本");
        app.redo(cx);
        assert_eq!(app.doc.find(rect).unwrap().name, "Kotak 日本");
        // Unchanged commit records no history.
        app.activate_field(FieldId::Name, window, cx);
        app.field_key_down(FieldId::Name, &key("enter"), window, cx);
        assert_eq!(app.history.undo_depth(), 1);
    });
}

#[gpui::test]
fn properties_ime_tab_and_field_switch_flush_once(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let rect = id_of_kind(app, NodeKind::Rectangle);
        app.selection = vec![rect];

        // Tab is a focus transition, not an IME commit key: the live
        // preedit must flush into Name exactly once, then X activates
        // with no marked state leaked from Name.
        app.activate_field(FieldId::Name, window, cx);
        app.replace_and_mark_text_in_range(None, "にほ", None, window, cx);
        assert!(app.fields[FieldId::Name.idx()].input.marked.is_some());
        app.field_key_down(FieldId::Name, &key("tab"), window, cx);
        assert_eq!(app.doc.find(rect).unwrap().name, "にほ");
        assert_eq!(app.active_field, Some(FieldId::X));
        assert!(app.fields[FieldId::Name.idx()].input.marked.is_none());
        assert!(app.fields[FieldId::X.idx()].input.marked.is_none());
        assert_eq!(app.history.undo_depth(), 1);

        // Clicking/activating another field mid-composition follows
        // the same blur rule: numeric preedit is sanitised, applied
        // once, and Y starts clean.
        app.replace_and_mark_text_in_range(None, "1a2", None, window, cx);
        assert_eq!(app.fields[FieldId::X.idx()].input.buffer, "12");
        assert!(app.fields[FieldId::X.idx()].input.marked.is_some());
        app.activate_field(FieldId::Y, window, cx);
        assert_eq!(app.doc.find(rect).unwrap().x, 12.0);
        assert_eq!(app.active_field, Some(FieldId::Y));
        assert!(app.fields[FieldId::X.idx()].input.marked.is_none());
        assert!(app.fields[FieldId::Y.idx()].input.marked.is_none());
        assert_eq!(app.history.undo_depth(), 2);
    });
}

#[gpui::test]
fn ime_focus_transition_canvas_properties_both_ways(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let text = id_of_kind(app, NodeKind::Text);
        let snap = app.doc.clone();
        app.begin_text_edit(text, false, snap, cx);
        app.on_key_down(&key("end"), window, cx);
        app.replace_and_mark_text_in_range(None, "日本", None, window, cx);
        assert!(app.text_edit.as_ref().unwrap().marked.is_some());

        // Canvas -> Properties: activating Name first commits the
        // canvas session (preedit kept once), then Name starts with
        // no composition of its own.
        app.activate_field(FieldId::Name, window, cx);
        assert!(app.text_edit.is_none());
        assert_eq!(app.doc.find(text).unwrap().text, "Hello, Figcraft GPUI日本");
        assert_eq!(app.active_field, Some(FieldId::Name));
        assert!(app.fields[FieldId::Name.idx()].input.marked.is_none());
        assert_eq!(app.history.undo_depth(), 1);

        // Properties -> canvas: a canvas press flushes the field's
        // live preedit exactly once and clears the active field.
        app.replace_and_mark_text_in_range(None, "名前", None, window, cx);
        assert!(app.fields[FieldId::Name.idx()].input.marked.is_some());
        app.canvas_mouse_down(&down(50.0, 50.0), window, cx);
        app.canvas_mouse_up(&up(50.0, 50.0), window, cx);
        assert_eq!(app.doc.find(text).unwrap().name, "名前");
        assert_eq!(
            app.doc.find(text).unwrap().text,
            "Hello, Figcraft GPUI日本",
            "canvas preedit must not be applied twice"
        );
        assert_eq!(app.active_field, None);
        assert!(app.fields[FieldId::Name.idx()].input.marked.is_none());
        assert_eq!(app.history.undo_depth(), 2);
    });
}

#[gpui::test]
fn properties_numeric_and_hex_validation(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let rect = id_of_kind(app, NodeKind::Rectangle); // 140,120 200x140
        app.selection = vec![rect];
        // Decimal comma + px suffix, sanitised junk dropped.
        app.activate_field(FieldId::X, window, cx);
        // Fully-rejected keystroke must not wipe select-all buffer.
        type_text(app, window, cx, "g");
        assert_eq!(app.fields[FieldId::X.idx()].input.buffer, "140");
        type_text(app, window, cx, "12,5px!");
        assert_eq!(app.fields[FieldId::X.idx()].input.buffer, "12,5px");
        app.field_key_down(FieldId::X, &key("enter"), window, cx);
        assert_eq!(app.doc.find(rect).unwrap().x, 12.5);
        assert_eq!(app.history.undo_depth(), 1);
        // W below minimum: Enter stays active with error, doc/history safe.
        app.activate_field(FieldId::W, window, cx);
        type_text(app, window, cx, "0");
        app.field_key_down(FieldId::W, &key("enter"), window, cx);
        assert_eq!(app.active_field, Some(FieldId::W));
        assert!(app.fields[FieldId::W.idx()].error);
        assert_eq!(app.doc.find(rect).unwrap().w, 200.0);
        assert_eq!(app.history.undo_depth(), 1);
        app.field_key_down(FieldId::W, &key("escape"), window, cx);
        assert_eq!(app.active_field, None);
        // Absurd position rejected; blur reverts instead of trapping.
        app.activate_field(FieldId::Y, window, cx);
        type_text(app, window, cx, "999999");
        app.flush_active_field();
        assert_eq!(app.active_field, None);
        assert_eq!(app.doc.find(rect).unwrap().y, 120.0);
        // Hex: invalid stays, valid commits once.
        app.activate_field(FieldId::Hex, window, cx);
        type_text(app, window, cx, "#12");
        app.field_key_down(FieldId::Hex, &key("enter"), window, cx);
        assert_eq!(app.active_field, Some(FieldId::Hex));
        app.field_key_down(FieldId::Hex, &ctrl_key("a"), window, cx);
        type_text(app, window, cx, "#22c55e");
        app.field_key_down(FieldId::Hex, &key("enter"), window, cx);
        assert_eq!(app.doc.find(rect).unwrap().fill.to_hex(), "#22c55e");
        assert_eq!(app.history.undo_depth(), 2);
    });
}

#[gpui::test]
fn properties_tab_next_and_stale_target_discarded(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let rect = id_of_kind(app, NodeKind::Rectangle);
        let ellipse = id_of_kind(app, NodeKind::Ellipse);
        app.selection = vec![rect];
        app.activate_field(FieldId::Name, window, cx);
        type_text(app, window, cx, "TabTest");
        app.field_key_down(FieldId::Name, &key("tab"), window, cx);
        assert_eq!(app.doc.find(rect).unwrap().name, "TabTest");
        assert_eq!(app.active_field, Some(FieldId::X));
        assert_eq!(app.history.undo_depth(), 1);
        // Selection moved under the edit: commit must not hit ellipse.
        type_text(app, window, cx, "999");
        app.selection = vec![ellipse];
        assert!(app.commit_field(FieldId::X));
        assert_eq!(app.doc.find(rect).unwrap().x, 140.0);
        assert_eq!(app.doc.find(ellipse).unwrap().x, 400.0);
        assert_eq!(app.history.undo_depth(), 1);
    });
}

#[gpui::test]
fn properties_clipboard_and_session_undo(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let rect = id_of_kind(app, NodeKind::Rectangle);
        let original = app.doc.find(rect).unwrap().name.clone();
        app.selection = vec![rect];
        app.activate_field(FieldId::Name, window, cx);
        app.field_key_down(FieldId::Name, &ctrl_key("c"), window, cx);
        assert_eq!(
            cx.read_from_clipboard().and_then(|i| i.text()).as_deref(),
            Some(original.as_str())
        );
        app.field_key_down(FieldId::Name, &ctrl_key("x"), window, cx);
        assert_eq!(app.fields[FieldId::Name.idx()].input.buffer, "");
        // Session undo restores the buffer; document history untouched.
        app.field_key_down(FieldId::Name, &ctrl_key("z"), window, cx);
        assert_eq!(app.fields[FieldId::Name.idx()].input.buffer, original);
        assert_eq!(app.history.undo_depth(), 0);
        // Paste is single-line sanitised.
        cx.write_to_clipboard(ClipboardItem::new_string("Satu\nDua".into()));
        app.field_key_down(FieldId::Name, &ctrl_key("a"), window, cx);
        app.field_key_down(FieldId::Name, &ctrl_key("v"), window, cx);
        assert_eq!(app.fields[FieldId::Name.idx()].input.buffer, "SatuDua");
        app.field_key_down(FieldId::Name, &key("escape"), window, cx);
        assert_eq!(app.doc.find(rect).unwrap().name, original);
        assert_eq!(app.history.undo_depth(), 0);
    });
}

#[test]
fn field_number_parser_and_sanitiser() {
    use crate::state::parse_field_number;
    assert_eq!(parse_field_number(" 12,5px "), Some(12.5));
    assert_eq!(parse_field_number("-3.25"), Some(-3.25));
    assert_eq!(parse_field_number("1e3"), Some(1000.0));
    assert_eq!(parse_field_number("inf"), None);
    assert_eq!(parse_field_number("NaN"), None);
    assert_eq!(parse_field_number(""), None);
    assert_eq!(parse_field_number("12a"), None);
    assert_eq!(sanitize_field_text(FieldId::W, "1a2.5"), "12.5");
    assert_eq!(sanitize_field_text(FieldId::Hex, "#12zz34"), "#1234");
    assert_eq!(sanitize_field_text(FieldId::Name, "a\nb"), "ab");
}

#[gpui::test]
fn auto_layout_example_relayouts_before_hit_test(cx: &mut TestAppContext) {
    // Stale serialized cache (children at 0,0) must resolve before
    // hit-testing/export read geometry (RFC §4.2, PR22).
    let json = include_str!("../../../examples/auto-layout.craft.json");
    let doc = Document::from_json(json).expect("example parses");
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, _window, cx| {
        app.relayout(cx);
        let fill = app.doc.find(5).unwrap();
        // Row inner width 372-24=348; fixed 80 + dot 56 + gaps 24.
        assert_eq!((fill.x, fill.w), (248.0, 188.0));
        assert_eq!(app.doc.hit_test(260.0, 220.0), Some(5));
        let title = app.doc.find(2).unwrap();
        assert!(title.w > 100.0, "hug title shaped, w={}", title.w);
        assert!(app.doc.to_svg().contains("x=\"248.0\""));
    });
}

#[gpui::test]
fn properties_auto_layout_enable_edit_sizing_disable_undo(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let frame = id_of_kind(app, NodeKind::Frame); // 100,80 640x480
        let rect = id_of_kind(app, NodeKind::Rectangle);
        let ellipse = id_of_kind(app, NodeKind::Ellipse);
        app.selection = vec![frame];
        // Enable: defaults Horizontal/gap0/pad0, children flow, 1 undo.
        app.toggle_auto_layout(cx);
        assert_eq!(
            app.doc.find(frame).unwrap().layout.unwrap().axis,
            Axis::Horizontal
        );
        assert_eq!(app.doc.find(rect).unwrap().x, 100.0);
        assert_eq!(app.doc.find(ellipse).unwrap().x, 300.0);
        assert_eq!(app.history.undo_depth(), 1);
        // Gap field commit (PR17 input reuse): 1 undo, reflow.
        app.activate_field(FieldId::Gap, window, cx);
        type_text(app, window, cx, "16");
        app.field_key_down(FieldId::Gap, &key("enter"), window, cx);
        assert_eq!(app.doc.find(frame).unwrap().layout.unwrap().gap, 16.0);
        assert_eq!(app.doc.find(ellipse).unwrap().x, 316.0);
        assert_eq!(app.history.undo_depth(), 2);
        // Padding clamp: negative clamps to 0 (no history), 24 applies.
        app.activate_field(FieldId::PadLeft, window, cx);
        type_text(app, window, cx, "-5");
        app.field_key_down(FieldId::PadLeft, &key("enter"), window, cx);
        assert_eq!(app.history.undo_depth(), 2, "clamped unchanged, no undo");
        app.activate_field(FieldId::PadLeft, window, cx);
        type_text(app, window, cx, "24");
        app.field_key_down(FieldId::PadLeft, &key("enter"), window, cx);
        assert_eq!(app.doc.find(rect).unwrap().x, 124.0);
        assert_eq!(app.history.undo_depth(), 3);
        // Axis + align via segmented handlers, 1 undo each.
        app.update_layout(|l| l.axis = Axis::Vertical, "V", cx);
        assert_eq!(app.doc.find(ellipse).unwrap().y, 80.0 + 140.0 + 16.0);
        assert_eq!(app.history.undo_depth(), 4);
        app.update_layout(|l| l.axis = Axis::Horizontal, "H", cx);
        assert_eq!(app.history.undo_depth(), 5);
        // Main/cross align wiring; repeat same value = no history.
        app.update_layout(|l| l.cross_align = CrossAlign::Center, "C", cx);
        assert_eq!(app.doc.find(rect).unwrap().y, 80.0 + (480.0 - 140.0) / 2.0);
        app.update_layout(|l| l.cross_align = CrossAlign::Center, "C", cx);
        assert_eq!(app.history.undo_depth(), 6);
        app.update_layout(|l| l.cross_align = CrossAlign::Start, "S", cx);
        assert_eq!(app.history.undo_depth(), 7);
        // Managed child: x/y read-only, W Fill selector reallocates.
        app.selection = vec![rect];
        assert!(!app.field_enabled(FieldId::X));
        app.activate_field(FieldId::X, window, cx);
        assert_eq!(app.active_field, None, "managed x cannot activate");
        app.set_sizing(true, SizeMode::Fill, cx);
        assert_eq!(
            app.doc.find(rect).unwrap().sizing.width.mode,
            SizeMode::Fill
        );
        assert!(!app.field_enabled(FieldId::W), "Fill w read-only");
        // inner 616 - ellipse160 - text320 - gaps32 = 104.
        assert_eq!(app.doc.find(rect).unwrap().w, 104.0);
        assert_eq!(app.history.undo_depth(), 8);
        // Save/reopen preserves intent + resolved geometry.
        let json = app.doc.to_json().unwrap();
        let mut back = Document::from_json(&json).unwrap();
        back.relayout();
        assert_eq!(back.find(frame).unwrap().layout.unwrap().gap, 16.0);
        assert_eq!(back.find(rect).unwrap().w, 104.0);
        // Disable preserves geometry, 1 undo; undo/redo round-trip.
        app.selection = vec![frame];
        let before: Vec<(f32, f32, f32, f32)> = [rect, ellipse]
            .iter()
            .map(|id| {
                let n = app.doc.find(*id).unwrap();
                (n.x, n.y, n.w, n.h)
            })
            .collect();
        app.toggle_auto_layout(cx);
        assert_eq!(app.doc.find(frame).unwrap().layout, None);
        assert_eq!(app.history.undo_depth(), 9);
        app.relayout(cx);
        for (id, geom) in [rect, ellipse].iter().zip(before.iter()) {
            let n = app.doc.find(*id).unwrap();
            assert_eq!((n.x, n.y, n.w, n.h), *geom, "geometry preserved id {id}");
        }
        app.undo(cx);
        assert!(app.doc.find(frame).unwrap().layout.is_some());
        app.redo(cx);
        assert_eq!(app.doc.find(frame).unwrap().layout, None);
    });
}

#[gpui::test]
fn layout_interactions_reorder_resize_guards_cancel(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let frame = id_of_kind(app, NodeKind::Frame); // 100,80 640x480
        let rect = id_of_kind(app, NodeKind::Rectangle); // 200x140
        let ellipse = id_of_kind(app, NodeKind::Ellipse); // 160x160
        app.selection = vec![frame];
        app.toggle_auto_layout(cx); // rect x100, ellipse x300, text x460
        app.update_layout(|l| l.gap = 10.0, "gap", cx);
        app.relayout(cx);
        let depth = app.history.undo_depth();
        // Drag managed rect past ellipse midpoint: reorder on drop.
        app.canvas_mouse_down(&down(150.0, 120.0), window, cx);
        assert!(matches!(app.drag, Drag::Reorder { .. }));
        app.canvas_mouse_move(&moved(430.0, 120.0), window, cx);
        app.canvas_mouse_up(&up(430.0, 120.0), window, cx);
        let order: Vec<u64> = app
            .doc
            .find(frame)
            .unwrap()
            .children
            .iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(order[0], ellipse, "rect reordered after ellipse");
        assert_eq!(app.history.undo_depth(), depth + 1, "one undo");
        app.undo(cx);
        assert_eq!(app.doc.find(frame).unwrap().children[0].id, rect);
        app.redo(cx);
        // Esc cancels reorder: no history, order unchanged.
        let depth = app.history.undo_depth();
        let (ex, ey) = {
            let n = app.doc.find(ellipse).unwrap();
            (n.x + 20.0, n.y + 20.0)
        };
        app.canvas_mouse_down(&down(ex, ey), window, cx);
        app.canvas_mouse_move(&moved(ex + 300.0, ey), window, cx);
        app.on_key_down(&key("escape"), window, cx);
        assert_eq!(app.history.undo_depth(), depth);
        assert_eq!(app.doc.find(frame).unwrap().children[0].id, ellipse);
        // Align/nudge managed rejected whole.
        app.selection = vec![ellipse, rect];
        app.align_selection(Align::Left, cx);
        assert_eq!(app.history.undo_depth(), depth);
        assert!(app.status.contains("managed"));
        app.selection = vec![ellipse];
        app.nudge(1.0, 0.0, false, cx);
        assert_eq!(app.history.undo_depth(), depth);
        // Resize managed Fill child -> Fixed, siblings reflow.
        app.set_sizing(true, SizeMode::Fill, cx);
        app.relayout(cx);
        let (hx, hy) = {
            let n = app.doc.find(ellipse).unwrap();
            (n.x + n.w, n.y + n.h / 2.0)
        };
        app.canvas_mouse_down(&down(hx, hy), window, cx);
        assert!(matches!(app.drag, Drag::Resize { .. }));
        app.canvas_mouse_move(&moved(hx - 40.0, hy), window, cx);
        app.canvas_mouse_up(&up(hx - 40.0, hy), window, cx);
        assert_eq!(
            app.doc.find(ellipse).unwrap().sizing.width.mode,
            SizeMode::Fixed
        );
        // Drag managed child out to root: reparent, Fill/Hug convert.
        let (ex, ey) = {
            let n = app.doc.find(ellipse).unwrap();
            (n.x + 20.0, n.y + 20.0)
        };
        app.canvas_mouse_down(&down(ex, ey), window, cx);
        app.canvas_mouse_move(&moved(900.0, 700.0), window, cx);
        app.canvas_mouse_up(&up(900.0, 700.0), window, cx);
        assert_eq!(app.doc.parent_id(ellipse), None, "dragged out to root");
        assert!(!app.doc.is_managed(ellipse));
    });
}

// --- PR #26 synthetic IME matrix + auto-layout text hug ------------------
// Synthetic = EntityInputHandler calls exactly as a platform IME would
// make them. This does NOT prove a real IBus/Fcitx5 session works;
// see docs/IME-VERIFICATION.md (status: unverified).

#[gpui::test]
fn ime_matrix_utf16_surrogate_ranges_and_selection(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.set_tool(Tool::Text, cx);
        app.canvas_mouse_down(&down(800.0, 100.0), window, cx);
        app.canvas_mouse_up(&up(800.0, 100.0), window, cx);
        // A(1) + 日(1) + 😀(2 surrogate) + e+combining(2) = 6 UTF-16.
        type_text(app, window, cx, "A日😀e\u{301}");
        assert_eq!(app.text_length_utf16(window, cx), Some(6));
        // text_for_range inside the surrogate pair adjusts to grapheme.
        let mut adj = None;
        let t = app.text_for_range(3..4, &mut adj, window, cx).unwrap();
        assert_eq!(t, "😀");
        assert_eq!(adj, Some(2..4));
        // Reversed selection reports reversed=true, range normalised.
        #[allow(clippy::reversed_empty_ranges)]
        app.set_selected_text_range(6..0, window, cx);
        let sel = app.selected_text_range(false, window, cx).unwrap();
        assert_eq!(sel.range, 0..6);
        assert!(sel.reversed);
        // Upper endpoint inside surrogate pair still covers emoji
        // (Astra P2), reversed and partial ranges too.
        #[allow(clippy::reversed_empty_ranges)]
        for r in [2..3, 3..2, 1..3] {
            let mut a2 = None;
            let got = app.text_for_range(r.clone(), &mut a2, window, cx).unwrap();
            assert!(got.contains('😀'), "range {r:?} got {got:?}");
        }
        // Replacement over 2..3 replaces emoji, not inserts before.
        app.replace_text_in_range(Some(2..3), "X", window, cx);
        assert_eq!(app.text_edit.as_ref().unwrap().buffer, "A日Xe\u{301}");
        app.on_key_down(&ctrl_key("z"), window, cx);
        // Zero-width insertion inside combining grapheme deletes
        // nothing (Astra P2): e+acute survives, X lands before it.
        app.replace_text_in_range(Some(5..5), "X", window, cx);
        assert_eq!(app.text_edit.as_ref().unwrap().buffer, "A日😀Xe\u{301}");
        app.on_key_down(&ctrl_key("z"), window, cx);
        // Out-of-range selection clamps, never panics.
        app.set_selected_text_range(0..999, window, cx);
        assert_eq!(
            app.selected_text_range(false, window, cx).unwrap().range,
            0..6
        );
        app.on_key_down(&key("escape"), window, cx);
    });
}

#[gpui::test]
fn ime_matrix_mark_selected_range_unmark_empty_mark(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let text = id_of_kind(app, NodeKind::Text);
        let snap = app.doc.clone();
        app.begin_text_edit(text, false, snap, cx);
        app.on_key_down(&key("end"), window, cx);
        // Composition with inner selection (candidate segment focus).
        app.replace_and_mark_text_in_range(None, "にほんご", Some(0..2), window, cx);
        let s = app.text_edit.as_ref().unwrap();
        assert_eq!(s.selected_text(), "にほ");
        assert!(s.marked.is_some());
        // Empty mark clears composition text, session survives.
        app.replace_and_mark_text_in_range(None, "", None, window, cx);
        let s = app.text_edit.as_ref().unwrap();
        assert_eq!(s.buffer, "Hello, Figcraft GPUI");
        assert!(s.marked.is_none());
        // Unmark keeps preedit as final buffer text.
        app.replace_and_mark_text_in_range(None, "日本", None, window, cx);
        app.unmark_text(window, cx);
        let s = app.text_edit.as_ref().unwrap();
        assert_eq!(s.buffer, "Hello, Figcraft GPUI日本");
        assert!(s.marked.is_none());
        assert_eq!(app.marked_text_range(window, cx), None);
        // Session undo coalesces: one undo drops whole composition.
        app.on_key_down(&ctrl_key("z"), window, cx);
        assert_eq!(
            app.text_edit.as_ref().unwrap().buffer,
            "Hello, Figcraft GPUI"
        );
        assert_eq!(app.history.undo_depth(), 0, "doc history untouched");
        app.on_key_down(&key("escape"), window, cx);
        assert_eq!(app.history.undo_depth(), 0);
    });
}

#[gpui::test]
fn ime_matrix_numeric_field_sanitises_composition(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let rect = id_of_kind(app, NodeKind::Rectangle);
        app.selection = vec![rect];
        app.activate_field(FieldId::X, window, cx);
        // Fully-rejected composition must not wipe select-all buffer.
        app.replace_and_mark_text_in_range(None, "日本", None, window, cx);
        assert_eq!(app.fields[FieldId::X.idx()].input.buffer, "140");
        assert!(app.fields[FieldId::X.idx()].input.marked.is_none());
        // Mixed composition keeps only valid numeric chars, marked.
        app.replace_and_mark_text_in_range(None, "1a2", None, window, cx);
        let f = &app.fields[FieldId::X.idx()].input;
        assert_eq!(f.buffer, "12");
        assert!(f.marked.is_some());
        app.replace_text_in_range(None, "12", window, cx);
        app.field_key_down(FieldId::X, &key("enter"), window, cx);
        assert_eq!(app.doc.find(rect).unwrap().x, 12.0);
        assert_eq!(app.history.undo_depth(), 1);
    });
}

#[gpui::test]
fn ime_commit_hug_text_resizes_once_one_undo(cx: &mut TestAppContext) {
    let json = include_str!("../../../examples/auto-layout.craft.json");
    let doc = Document::from_json(json).expect("example parses");
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.relayout(cx);
        let before_w = app.doc.find(2).unwrap().w;
        let snap = app.doc.clone();
        app.begin_text_edit(2, false, snap, cx);
        app.on_key_down(&ctrl_key("a"), window, cx);
        // Marked preedit: buffer changes, document geometry must not.
        app.replace_and_mark_text_in_range(None, "日本語のタイトルです", None, window, cx);
        assert_eq!(
            app.doc.find(2).unwrap().w,
            before_w,
            "no hug during preedit"
        );
        assert_eq!(app.doc.find(2).unwrap().text, "Auto-layout resolved");
        app.replace_text_in_range(None, "日本語のタイトルです", window, cx);
        app.on_key_down(&key("enter"), window, cx);
        assert_eq!(app.doc.find(2).unwrap().text, "日本語のタイトルです");
        let after_w = app.doc.find(2).unwrap().w;
        assert!(
            after_w > 0.0 && (after_w - before_w).abs() > 1.0,
            "hug {before_w}->{after_w}"
        );
        assert_eq!(app.history.undo_depth(), 1, "IME commit = one undo");
        app.undo(cx);
        assert_eq!(app.doc.find(2).unwrap().text, "Auto-layout resolved");
        app.relayout(cx);
        assert!((app.doc.find(2).unwrap().w - before_w).abs() < 0.01);
        app.redo(cx);
        assert_eq!(app.doc.find(2).unwrap().text, "日本語のタイトルです");
    });
}

#[gpui::test]
fn ime_multiline_bounds_second_line(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.set_tool(Tool::Text, cx);
        app.canvas_mouse_down(&down(800.0, 100.0), window, cx);
        app.canvas_mouse_up(&up(800.0, 100.0), window, cx);
        type_text(app, window, cx, "Satu\n");
        app.replace_and_mark_text_in_range(None, "日本", None, window, cx);
        // Candidate anchor on line 2 (below line 1), finite size.
        let b = app
            .bounds_for_range(5..7, Bounds::default(), window, cx)
            .unwrap();
        assert!(
            f32p(b.origin.y) > 100.0,
            "line2 anchor y={}",
            f32p(b.origin.y)
        );
        assert!(f32p(b.size.width) > 0.0 && f32p(b.size.height) > 0.0);
        app.on_key_down(&key("escape"), window, cx); // cancel composition
        app.on_key_down(&key("escape"), window, cx); // cancel session
        assert!(app.text_edit.is_none());
        assert_eq!(app.history.undo_depth(), 0);
    });
}

#[gpui::test]
fn growth_refusal_no_history_no_success(cx: &mut TestAppContext) {
    // Dot PR29 P2: with the id allocator exhausted, drag-create
    // (root and insert-into-frame) and duplicate must refuse
    // without history, selection change, or a success status.
    let (app, cx) = setup(cx);
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.doc.next_id = u64::MAX;
        let before = app.doc.clone();
        app.set_tool(Tool::Rectangle, cx);
        // Root create on empty canvas.
        app.canvas_mouse_down(&down(800.0, 100.0), window, cx);
        app.canvas_mouse_move(&moved(950.0, 250.0), window, cx);
        app.canvas_mouse_up(&up(950.0, 250.0), window, cx);
        assert_eq!(app.doc, before, "root create refusal mutates nothing");
        assert_eq!(app.history.undo_depth(), 0);
        assert!(app.selection.is_empty());
        assert!(app.status.contains("refused"), "status: {}", app.status);
        // Insert into the starter frame: no fallback root node.
        app.canvas_mouse_down(&down(150.0, 130.0), window, cx);
        app.canvas_mouse_move(&moved(250.0, 220.0), window, cx);
        app.canvas_mouse_up(&up(250.0, 220.0), window, cx);
        assert_eq!(app.doc, before, "insert refusal mutates nothing");
        assert_eq!(app.history.undo_depth(), 0);
        assert!(app.status.contains("refused"), "status: {}", app.status);
        // Duplicate refusal likewise.
        app.selection = vec![id_of_kind(app, NodeKind::Rectangle)];
        app.duplicate_selection(cx);
        assert_eq!(app.doc, before);
        assert_eq!(app.history.undo_depth(), 0);
        assert!(app.status.contains("refused"), "status: {}", app.status);
        // Paste refusal likewise.
        app.copy_selection(cx);
        app.paste_clipboard(cx);
        assert_eq!(app.doc, before);
        assert_eq!(app.history.undo_depth(), 0);
        assert!(app.status.contains("refused"), "status: {}", app.status);
    });
}

#[gpui::test]
fn relayout_refusal_is_reported_not_success(cx: &mut TestAppContext) {
    // Component document whose cache was stripped while the
    // allocator is exhausted: resolve must refuse, relayout
    // returns false, and the status line says so.
    let json = include_str!("../../../examples/components.craft.json");
    let mut doc = Document::from_json(json).expect("components fixture loads");
    for node in &mut doc.nodes {
        node.children.clear();
    }
    doc.next_id = u64::MAX;
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, _window, cx| {
        assert!(!app.relayout(cx), "resolve must refuse");
        assert!(
            app.status.contains("Resolve refused"),
            "status: {}",
            app.status
        );
    });
}

/// Components fixture plus one plain (non-instance) canvas text
/// node, so text growth is subject to the §6.2 component caps.
/// With `over_cap_master`, a master text is pushed over the
/// 1 MiB per-node cap directly: the document is already invalid,
/// so candidate validation must refuse even a small text edit.
/// (The Properties field itself caps input at 10k chars, so an
/// aggregate-cap crossing there needs a document already at or
/// over a cap; canvas/IME below cross the per-node cap for real.)
fn component_doc_with_plain_text(over_cap_master: bool) -> (Document, u64) {
    let json = include_str!("../../../examples/components.craft.json");
    let mut doc = Document::from_json(json).expect("components fixture loads");
    let text_id = 10_000u64;
    let mut node = Node::new(
        text_id,
        NodeKind::Text,
        "Plain".into(),
        600.0,
        400.0,
        320.0,
        40.0,
    );
    node.text = "plain".into();
    doc.nodes.push(node);
    doc.next_id = 10_001;
    if over_cap_master {
        let mut corrupted = false;
        for child in &mut doc.components[0].variants[0].root.children {
            if child.kind == NodeKind::Text {
                child.text = "x".repeat(1024 * 1024 + 1);
                corrupted = true;
            }
        }
        assert!(corrupted, "fixture master has a text child");
    }
    (doc, text_id)
}

#[gpui::test]
fn canvas_text_growth_refusal_unchanged_then_recovers(cx: &mut TestAppContext) {
    // Dot PR29 P2: pasting over-cap text into the canvas editor
    // and committing must refuse with document, selection, and
    // history unchanged and the session still open.
    let (doc, text) = component_doc_with_plain_text(false);
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let snapshot = app.doc.clone();
        app.begin_text_edit(text, false, snapshot, cx);
        let before = app.doc.clone();
        let selection = app.selection.clone();
        app.on_key_down(&ctrl_key("a"), window, cx);
        cx.write_to_clipboard(ClipboardItem::new_string("x".repeat(1024 * 1024 + 1)));
        app.on_key_down(&ctrl_key("v"), window, cx);
        app.on_key_down(&key("enter"), window, cx);
        assert_eq!(app.doc, before, "refused canvas commit mutates nothing");
        assert_eq!(app.selection, selection);
        assert_eq!(app.history.undo_depth(), 0);
        assert_eq!(app.history.redo_depth(), 0);
        assert!(app.text_edit.is_some(), "session stays open on refusal");
        assert!(app.status.contains("refused"), "status: {}", app.status);
        // Clicking outside cannot force the refused commit through
        // or move the selection.
        app.canvas_mouse_down(&down(900.0, 700.0), window, cx);
        assert_eq!(app.doc, before);
        assert_eq!(app.selection, selection);
        assert_eq!(app.history.undo_depth(), 0);
        assert!(app.text_edit.is_some());
        // Shortening the buffer recovers: one undo entry total.
        app.on_key_down(&ctrl_key("a"), window, cx);
        type_text(app, window, cx, "ok");
        app.on_key_down(&key("enter"), window, cx);
        assert!(app.text_edit.is_none());
        assert_eq!(app.doc.find(text).unwrap().text, "ok");
        assert_eq!(app.history.undo_depth(), 1);
    });
}

#[gpui::test]
fn ime_text_growth_refusal_unchanged_then_recovers(cx: &mut TestAppContext) {
    // Dot PR29 P2: IME composition committed over the cap, then
    // session commit, refuses transactionally like canvas paste.
    let (doc, text) = component_doc_with_plain_text(false);
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let snapshot = app.doc.clone();
        app.begin_text_edit(text, false, snapshot, cx);
        let before = app.doc.clone();
        let selection = app.selection.clone();
        let huge = "x".repeat(1024 * 1024 + 1);
        app.on_key_down(&key("end"), window, cx);
        app.replace_and_mark_text_in_range(None, &huge, None, window, cx);
        let marked = app.text_edit.as_ref().unwrap().marked.clone();
        assert!(marked.is_some());
        assert_eq!(app.doc, before, "composition never touches the doc");
        // Clicking outside flushes the live composition into the
        // commit; refusal must preserve the marked range exactly
        // (Dot PR29 P3), not silently unmark it.
        app.canvas_mouse_down(&down(900.0, 700.0), window, cx);
        assert_eq!(app.doc, before, "refused IME commit mutates nothing");
        assert_eq!(app.selection, selection);
        assert_eq!(app.history.undo_depth(), 0);
        assert_eq!(app.history.redo_depth(), 0);
        assert!(app.text_edit.is_some(), "session stays open on refusal");
        assert_eq!(
            app.text_edit.as_ref().unwrap().marked,
            marked,
            "marked range preserved on refusal"
        );
        assert!(app.status.contains("refused"), "status: {}", app.status);
        // Escape cancels the preserved composition only.
        app.on_key_down(&key("escape"), window, cx);
        assert!(app.text_edit.is_some());
        assert!(app.text_edit.as_ref().unwrap().marked.is_none());
        assert_eq!(app.text_edit.as_ref().unwrap().buffer, "plain");
        app.on_key_down(&ctrl_key("a"), window, cx);
        type_text(app, window, cx, "ok");
        app.on_key_down(&key("enter"), window, cx);
        assert!(app.text_edit.is_none());
        assert_eq!(app.doc.find(text).unwrap().text, "ok");
        assert_eq!(app.history.undo_depth(), 1);
    });
}

#[gpui::test]
fn properties_text_growth_refusal_unchanged(cx: &mut TestAppContext) {
    // Dot PR29 P2: Properties text commit validates caps before
    // recording history; refusal keeps the field active with its
    // buffer and leaves document, selection, and history intact.
    let (doc, text) = component_doc_with_plain_text(true);
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.selection = vec![text];
        app.activate_field(FieldId::Text, window, cx);
        assert_eq!(app.active_field, Some(FieldId::Text));
        let before = app.doc.clone();
        let selection = app.selection.clone();
        type_text(app, window, cx, "grown");
        app.field_key_down(FieldId::Text, &key("enter"), window, cx);
        assert_eq!(app.doc, before, "refused properties commit mutates nothing");
        assert_eq!(app.selection, selection);
        assert_eq!(app.history.undo_depth(), 0);
        assert_eq!(app.history.redo_depth(), 0);
        assert_eq!(app.active_field, Some(FieldId::Text), "field stays active");
        assert!(app.fields[FieldId::Text.idx()].error);
        assert_eq!(app.fields[FieldId::Text.idx()].input.buffer, "grown");
        assert!(app.status.contains("refused"), "status: {}", app.status);
        app.field_key_down(FieldId::Text, &key("escape"), window, cx);
        assert_eq!(app.active_field, None);
        assert_eq!(app.doc, before);
        assert_eq!(app.history.undo_depth(), 0);
    });
}

/// Valid component document whose expanded-byte total sits
/// `margin` bytes below the 256 MiB §6.2 cap, so a 200-char
/// rename of the plain target (delta +195 over "Plain") crosses
/// the cap iff `margin < 195`. Accounting (NODE_OVERHEAD 384):
/// master label text is exactly 1 MiB, so one instance expands
/// to 384 + (384+4) + (384+5+1MiB) + name 1 = 1,049,738 bytes;
/// 255 instances + plain target (384+5) + filler (384+1+text)
/// leaves a 751,492-byte margin before the filler text, which
/// is sized to leave exactly `margin`. Authored/serialized
/// totals stay far below their caps, so expanded bytes bind.
/// No resolve runs in these tests, so nothing materializes.
fn component_doc_near_expanded_cap(margin: usize) -> (Document, u64) {
    let json = include_str!("../../../examples/components.craft.json");
    let mut doc = Document::from_json(json).expect("components fixture loads");
    doc.components[0].variants[0].root.children[1].text = "x".repeat(1024 * 1024);
    let mut template = doc.nodes[0].clone();
    template.name = "I".into();
    template.children.clear();
    if let Some(inst) = &mut template.instance {
        inst.overrides.clear();
    }
    doc.nodes = (0..255u64)
        .map(|i| {
            let mut inst = template.clone();
            inst.id = 20_000 + i;
            inst
        })
        .collect();
    let plain_id = 10_000u64;
    doc.nodes.push(Node::new(
        plain_id,
        NodeKind::Rectangle,
        "Plain".into(),
        600.0,
        400.0,
        100.0,
        40.0,
    ));
    let mut filler = Node::new(
        10_001,
        NodeKind::Rectangle,
        "F".into(),
        600.0,
        500.0,
        100.0,
        40.0,
    );
    filler.text = "x".repeat(751_492 - margin);
    doc.nodes.push(filler);
    doc.next_id = 30_000;
    (doc, plain_id)
}

#[gpui::test]
fn properties_and_layers_rename_refusal_unchanged(cx: &mut TestAppContext) {
    // Dot PR29 P2: a rename crossing the caps is refused
    // transactionally from both entry points — the Properties
    // Name field and Layers double-click rename, which activates
    // that same field. Document, selection, and history stay
    // untouched; the field stays active with its buffer, and a
    // live IME composition keeps its marked range (P3).
    let (doc, plain) = component_doc_near_expanded_cap(100);
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.selection = vec![plain];
        app.activate_field(FieldId::Name, window, cx);
        let before = app.doc.clone();
        let selection = app.selection.clone();
        // Compose the 200-char name as marked IME text, then Tab:
        // commit flushes the composition and must refuse.
        app.replace_and_mark_text_in_range(None, &"x".repeat(200), None, window, cx);
        assert_eq!(app.fields[FieldId::Name.idx()].input.marked, Some(0..200));
        app.field_key_down(FieldId::Name, &key("tab"), window, cx);
        assert_eq!(app.doc, before, "refused rename mutates nothing");
        assert_eq!(app.selection, selection);
        assert_eq!(app.history.undo_depth(), 0, "no history on refusal");
        assert_eq!(app.history.redo_depth(), 0);
        assert_eq!(app.active_field, Some(FieldId::Name), "field stays active");
        assert!(app.fields[FieldId::Name.idx()].error);
        assert_eq!(app.fields[FieldId::Name.idx()].input.buffer.len(), 200);
        assert_eq!(
            app.fields[FieldId::Name.idx()].input.marked,
            Some(0..200),
            "marked range preserved on refusal"
        );
        assert!(app.status.contains("refused"), "status: {}", app.status);
        // Escape cancels the preserved composition, then the field.
        app.field_key_down(FieldId::Name, &key("escape"), window, cx);
        assert_eq!(app.active_field, Some(FieldId::Name));
        assert!(app.fields[FieldId::Name.idx()].input.marked.is_none());
        app.field_key_down(FieldId::Name, &key("escape"), window, cx);
        assert_eq!(app.active_field, None);
        assert_eq!(app.doc, before);
        assert_eq!(app.history.undo_depth(), 0);

        // Layers double-click rename activates the same Name field
        // on the selected row; Enter refusal is identical.
        app.selection = vec![plain];
        app.activate_field(FieldId::Name, window, cx);
        type_text(app, window, cx, &"y".repeat(200));
        app.field_key_down(FieldId::Name, &key("enter"), window, cx);
        assert_eq!(app.doc, before, "refused layers rename mutates nothing");
        assert_eq!(app.selection, selection);
        assert_eq!(app.history.undo_depth(), 0, "no history on refusal");
        assert_eq!(app.history.redo_depth(), 0);
        assert_eq!(app.active_field, Some(FieldId::Name));
        assert!(app.status.contains("refused"), "status: {}", app.status);
        // Shortening the name recovers: exactly one undo entry.
        app.field_key_down(FieldId::Name, &ctrl_key("a"), window, cx);
        type_text(app, window, cx, "Ok");
        app.field_key_down(FieldId::Name, &key("enter"), window, cx);
        assert_eq!(app.active_field, None);
        assert_eq!(app.doc.find(plain).unwrap().name, "Ok");
        assert_eq!(app.history.undo_depth(), 1);
    });
}

#[gpui::test]
fn properties_rename_valid_near_cap_succeeds(cx: &mut TestAppContext) {
    // Dot PR29 P3 positive control: the same 200-char rename on
    // a valid document 300 bytes below the expanded cap fits
    // (delta +195), so it commits with exactly one undo entry —
    // refusal above is the cap crossing, not a blanket rejection
    // of near-cap documents.
    let (doc, plain) = component_doc_near_expanded_cap(300);
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.selection = vec![plain];
        app.activate_field(FieldId::Name, window, cx);
        type_text(app, window, cx, &"x".repeat(200));
        app.field_key_down(FieldId::Name, &key("enter"), window, cx);
        assert_eq!(app.active_field, None, "valid near-cap rename commits");
        assert_eq!(app.doc.find(plain).unwrap().name.len(), 200);
        assert_eq!(app.history.undo_depth(), 1);
        assert_eq!(app.history.redo_depth(), 0);
        assert!(app.status.contains("Renamed"), "status: {}", app.status);
    });
}

#[gpui::test]
fn create_component_and_insert_instance_ui(cx: &mut TestAppContext) {
    // PR30 basic wiring: selected frame -> component + instance,
    // insert second instance, each one undo step.
    let mut doc = Document::new();
    let frame = doc.create(NodeKind::Frame, 100.0, 80.0, 160.0, 48.0);
    doc.find_mut(frame).unwrap().name = "Card".into();
    let label = doc
        .create_child(frame, NodeKind::Text, 112.0, 92.0, 80.0, 20.0)
        .unwrap();
    doc.set_text(label, "Hello");
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, _window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        assert_eq!(app.doc.components.len(), 1);
        assert!(app.doc.is_instance(frame));
        assert_eq!(app.doc.find(frame).unwrap().children[0].text, "Hello");
        assert_eq!(app.history.undo_depth(), 1);
        assert!(app.status.contains("created"), "status: {}", app.status);

        let comp = app.doc.components[0].id;
        app.insert_instance_of(comp, cx);
        assert_eq!(app.selection.len(), 1);
        let second = app.selection[0];
        assert_ne!(second, frame);
        assert!(app.doc.is_instance(second));
        assert_eq!(app.doc.find(second).unwrap().children[0].text, "Hello");
        assert_eq!(app.history.undo_depth(), 2);

        // SVG export parity: both instances render master text.
        assert_eq!(app.doc.to_svg().matches("Hello").count(), 2);
    });
}

#[gpui::test]
fn copy_paste_instance_closure_ui(cx: &mut TestAppContext) {
    // PR35 clipboard closure: copy instance (and cache selection),
    // paste beside it with definition reuse, one undo per paste;
    // copy/paste inside master with fresh keys.
    let (doc, frame, _label) = component_doc();
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, _window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        let comp = app.doc.components[0].id;
        let variant = app.doc.components[0].default_variant;
        assert_eq!(app.history.undo_depth(), 1);

        // Copy the instance; paste with it selected redirects to
        // its parent (root) with a hint, reusing the definition.
        app.selection = vec![frame];
        app.copy_selection(cx);
        assert_eq!(app.clipboard.nodes.len(), 1);
        assert_eq!(app.clipboard.components.len(), 1, "closure captured");
        app.paste_clipboard(cx);
        assert_eq!(app.selection.len(), 1);
        let pasted = app.selection[0];
        assert_ne!(pasted, frame);
        assert!(app.doc.is_instance(pasted));
        assert_eq!(
            app.doc.components.len(),
            1,
            "definition reused, not duplicated"
        );
        assert_eq!(app.doc.find(pasted).unwrap().children[0].text, "Hello");
        assert!(app.status.contains("beside the instance"), "{}", app.status);
        assert_eq!(app.history.undo_depth(), 2, "paste is one undo step");
        app.undo(cx);
        assert!(app.doc.find(pasted).is_none());
        app.redo(cx);
        assert!(app.doc.find(pasted).is_some());

        // Cache selection copies its instance.
        let cache_label = app.doc.find(frame).unwrap().children[0].id;
        app.selection = vec![cache_label];
        app.copy_selection(cx);
        assert_eq!(
            app.clipboard.nodes[0].id, frame,
            "cache normalized to instance"
        );
        assert!(app.status.contains("cache selection"), "{}", app.status);
        assert_eq!(app.selection, vec![frame], "selection normalized");

        // Copy/paste inside the master: label clones with a fresh key.
        app.enter_master(comp, variant, cx);
        let label_id = app.doc.components[0].variants[0].root.children[0].id;
        let label_key = app.doc.master_node(comp, variant, label_id).unwrap().key;
        app.master_selection = vec![label_id];
        app.copy_selection(cx);
        assert_eq!(app.clipboard.nodes.len(), 1);
        app.paste_clipboard(cx);
        assert_eq!(app.master_selection.len(), 1);
        let pasted_label = app.master_selection[0];
        assert_ne!(pasted_label, label_id);
        let pasted_node = app.doc.master_node(comp, variant, pasted_label).unwrap();
        assert_ne!(pasted_node.key, label_key, "fresh destination key");
        assert_eq!(pasted_node.text, "Hello");
        assert!(app.status.contains("in master"), "{}", app.status);
        let depth = app.history.undo_depth();
        app.undo(cx);
        assert_eq!(app.history.undo_depth(), depth - 1, "master paste one undo");
        assert!(app.doc.master_node(comp, variant, pasted_label).is_none());
    });
}

fn component_doc() -> (Document, u64, u64) {
    // Frame + label; caller creates the component through the UI.
    let mut doc = Document::new();
    let frame = doc.create(NodeKind::Frame, 100.0, 80.0, 160.0, 48.0);
    doc.find_mut(frame).unwrap().name = "Card".into();
    let label = doc
        .create_child(frame, NodeKind::Text, 112.0, 92.0, 80.0, 20.0)
        .unwrap();
    doc.set_text(label, "Hello");
    (doc, frame, label)
}

#[gpui::test]
fn picker_insert_rename_delete_detach_all_ui(cx: &mut TestAppContext) {
    let (doc, frame, _label) = component_doc();
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        let comp = app.doc.components[0].id;
        assert!(app.picker_open, "picker opens on create");

        // Picker insert chooses this component, one undo step.
        app.insert_instance_of(comp, cx);
        let second = app.selection[0];
        assert!(app.doc.is_instance(second));
        assert_eq!(app.history.undo_depth(), 2);

        // Rename via the picker field; collision keeps it active.
        app.activate_component_rename(comp, window, cx);
        type_text(app, window, cx, "Panel");
        app.field_key_down(FieldId::ComponentName, &key("enter"), window, cx);
        assert_eq!(app.doc.components[0].name, "Panel");
        assert_eq!(app.history.undo_depth(), 3);
        assert_eq!(app.active_field, None);

        // Delete with instances arms detach-all-or-cancel, no mutation.
        let before = app.doc.clone();
        app.request_delete_component(comp, cx);
        assert_eq!(app.pending_delete_component, Some(comp));
        assert_eq!(app.doc, before);
        assert_eq!(app.history.undo_depth(), 3);
        app.cancel_delete_component(cx);
        assert_eq!(app.pending_delete_component, None);
        assert_eq!(app.doc, before);

        // Confirm: both instances detach, definition gone, one undo.
        app.request_delete_component(comp, cx);
        app.delete_component_action(comp, true, cx);
        assert!(app.doc.components.is_empty(), "status: {}", app.status);
        assert!(!app.doc.is_instance(frame));
        assert!(!app.doc.is_instance(second));
        assert_eq!(app.doc.find(frame).unwrap().children[0].text, "Hello");
        assert_eq!(app.history.undo_depth(), 4);
        app.undo(cx);
        assert_eq!(app.doc.components.len(), 1);
        assert!(app.doc.is_instance(frame));
    });
}

#[gpui::test]
fn master_edit_ui_updates_instances_and_reconciles(cx: &mut TestAppContext) {
    let (doc, frame, _label) = component_doc();
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        let comp = app.doc.components[0].id;
        let variant = app.doc.components[0].default_variant;
        let label_id = app.doc.components[0].variants[0].root.children[0].id;

        // Double-click the instance frame itself (padding, not the
        // label cache) enters master-edit (§13); double-clicking
        // cache content enters instance context instead (PR32).
        let mut dbl = down(104.0, 84.0);
        dbl.click_count = 2;
        app.canvas_mouse_down(&dbl, window, cx);
        assert!(app.in_master(), "double-click enters master");
        assert_eq!(app.master_target(), Some((comp, variant)));

        // Edit master label text through Properties; instance updates.
        app.master_selection = vec![label_id];
        app.activate_field(FieldId::Text, window, cx);
        type_text(app, window, cx, "World");
        app.field_key_down(FieldId::Text, &key("enter"), window, cx);
        assert_eq!(app.doc.find(frame).unwrap().children[0].text, "World");
        assert_eq!(app.history.undo_depth(), 2, "one undo per master edit");

        // Unchanged field commit records no history.
        app.activate_field(FieldId::Text, window, cx);
        app.field_key_down(FieldId::Text, &key("enter"), window, cx);
        assert_eq!(app.history.undo_depth(), 2);

        // Esc exits, canvas selection restored.
        app.on_key_down(&key("escape"), window, cx);
        assert!(!app.in_master());
        assert_eq!(app.selection, vec![frame]);

        // Undo that removes the component exits master mode (§9.1).
        app.enter_master(comp, variant, cx);
        assert!(app.in_master());
        app.undo(cx); // undoes master text edit, still in master
        assert!(app.in_master());
        assert_eq!(app.doc.find(frame).unwrap().children[0].text, "Hello");
        app.undo(cx); // undoes create-component: target vanishes
        assert!(!app.in_master(), "stale master target exits");
        assert!(app.status.contains("Master edit exited"), "{}", app.status);
    });
}

#[gpui::test]
fn master_canvas_drag_create_delete_ui(cx: &mut TestAppContext) {
    let (doc, frame, _label) = component_doc();
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        let comp = app.doc.components[0].id;
        let variant = app.doc.components[0].default_variant;
        let label_id = app.doc.components[0].variants[0].root.children[0].id;
        app.enter_master(comp, variant, cx);
        reset_viewport(app); // preview root at origin, screen == master coords

        // Drag the label (+20,+10): offset intent moves, instance follows.
        app.canvas_mouse_down(&down(20.0, 20.0), window, cx);
        assert_eq!(app.master_selection, vec![label_id]);
        app.canvas_mouse_move(&moved(40.0, 30.0), window, cx);
        app.canvas_mouse_up(&up(40.0, 30.0), window, cx);
        let offset = app
            .doc
            .master_node(comp, variant, label_id)
            .unwrap()
            .offset
            .unwrap();
        assert_eq!((offset.x, offset.y), (32.0, 22.0));
        assert_eq!(app.doc.find(frame).unwrap().children[0].x, 132.0);
        assert_eq!(app.history.undo_depth(), 2, "drag is one undo step");

        // Shape tool creates a child inside the master root.
        app.set_tool(Tool::Rectangle, cx);
        app.canvas_mouse_down(&down(10.0, 34.0), window, cx);
        app.canvas_mouse_move(&moved(30.0, 44.0), window, cx);
        app.canvas_mouse_up(&up(30.0, 44.0), window, cx);
        assert_eq!(app.doc.components[0].variants[0].root.children.len(), 2);
        assert_eq!(app.doc.find(frame).unwrap().children.len(), 2);
        assert_eq!(app.history.undo_depth(), 3);

        // Delete key removes the created master node, one undo step.
        app.on_key_down(&key("delete"), window, cx);
        assert_eq!(app.doc.components[0].variants[0].root.children.len(), 1);
        assert_eq!(app.doc.find(frame).unwrap().children.len(), 1);
        assert_eq!(app.history.undo_depth(), 4);
        app.undo(cx);
        assert_eq!(app.doc.components[0].variants[0].root.children.len(), 2);

        // Creating outside the root is refused with no history.
        app.set_tool(Tool::Rectangle, cx);
        app.canvas_mouse_down(&down(400.0, 400.0), window, cx);
        app.canvas_mouse_move(&moved(440.0, 440.0), window, cx);
        app.canvas_mouse_up(&up(440.0, 440.0), window, cx);
        assert_eq!(app.doc.components[0].variants[0].root.children.len(), 2);
        assert_eq!(app.history.undo_depth(), 3);
    });
}

#[gpui::test]
fn master_reparent_into_frame_skips_descendant_and_rename_field_single_owner(
    cx: &mut TestAppContext,
) {
    // Gemini pre-push P1/P2 regressions.
    let (doc, frame, _label) = component_doc();
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        let comp = app.doc.components[0].id;
        let variant = app.doc.components[0].default_variant;
        let root = app.doc.components[0].variants[0].root.id;
        // Master tree: root > label, A > SubA, B (sibling of A).
        let (_, a) =
            app.doc
                .master_add_child(comp, variant, root, NodeKind::Frame, 8.0, 8.0, 60.0, 30.0);
        let a = a.unwrap();
        let (_, sub_a) =
            app.doc
                .master_add_child(comp, variant, a, NodeKind::Frame, 4.0, 4.0, 20.0, 10.0);
        let _sub_a = sub_a.unwrap();
        let (_, b) =
            app.doc
                .master_add_child(comp, variant, root, NodeKind::Frame, 80.0, 8.0, 60.0, 30.0);
        let b = b.unwrap();

        app.enter_master(comp, variant, cx);
        assert!(app.picker_open, "picker stays open in master mode");
        // Rename from the banner: the picker must not also render the
        // ComponentName field (duplicate id/focus) — render gate is
        // `!in_master()`; state side: exactly one active field.
        app.activate_component_rename(comp, window, cx);
        assert_eq!(app.active_field, Some(FieldId::ComponentName));
        assert!(app.in_master());
        app.field_key_down(FieldId::ComponentName, &key("escape"), window, cx);
        assert_eq!(app.active_field, None);
        assert!(app.in_master(), "Esc cancels rename, stays in master");

        // Move A into a frame: SubA (descendant) must be skipped in
        // favour of sibling B, one undo step.
        app.master_selection = vec![a];
        let depth = app.history.undo_depth();
        app.reparent_selection_into_frame(cx);
        assert_eq!(app.master_parent_id(a), Some(b));
        assert_eq!(app.history.undo_depth(), depth + 1);
    });
}

#[gpui::test]
fn override_via_properties_fields_and_reset_ui(cx: &mut TestAppContext) {
    // PR32: cache-node Properties fields write overrides on the
    // owning instance, one undo step each; per-field and reset-all
    // return fields to master tracking.
    let (doc, frame, _label) = component_doc();
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        let comp = app.doc.components[0].id;
        app.insert_instance_of(comp, cx);
        let second = app.selection[0];
        let depth = app.history.undo_depth();

        // Enter instance context on the first instance's label.
        let label_cache = app.doc.find(frame).unwrap().children[0].id;
        app.select_cache_node(label_cache, cx);
        assert_eq!(app.selection, vec![label_cache]);
        assert!(app.field_enabled(FieldId::Text));
        assert!(app.field_enabled(FieldId::FontSize));
        assert!(app.field_enabled(FieldId::Hex));
        assert!(!app.field_enabled(FieldId::X), "geometry is master intent");
        assert!(!app.field_enabled(FieldId::Name), "name is master intent");

        app.activate_field(FieldId::Text, window, cx);
        type_text(app, window, cx, "Save");
        app.field_key_down(FieldId::Text, &key("enter"), window, cx);
        assert_eq!(app.doc.find(frame).unwrap().children[0].text, "Save");
        assert_eq!(
            app.doc.find(second).unwrap().children[0].text,
            "Hello",
            "sibling instance follows master"
        );
        assert_eq!(app.history.undo_depth(), depth + 1);
        assert!(app.status.contains("Override"), "status: {}", app.status);
        assert!(app.cache_field_overridden(OverrideKind::Text));

        app.activate_field(FieldId::FontSize, window, cx);
        type_text(app, window, cx, "20");
        app.field_key_down(FieldId::FontSize, &key("enter"), window, cx);
        assert_eq!(app.doc.find(frame).unwrap().children[0].font_size, 20.0);
        assert_eq!(app.history.undo_depth(), depth + 2);

        app.activate_field(FieldId::Hex, window, cx);
        type_text(app, window, cx, "#010203");
        app.field_key_down(FieldId::Hex, &key("enter"), window, cx);
        assert_eq!(
            app.doc.find(frame).unwrap().children[0].fill,
            Color::rgb(1, 2, 3)
        );
        assert_eq!(app.history.undo_depth(), depth + 3);

        // Per-field reset: text follows master, other overrides stay.
        app.reset_cache_override(OverrideKind::Text, cx);
        assert_eq!(app.doc.find(frame).unwrap().children[0].text, "Hello");
        assert_eq!(app.doc.find(frame).unwrap().children[0].font_size, 20.0);
        assert_eq!(app.history.undo_depth(), depth + 4);

        // Reset all from the cache selection (owner resolved).
        app.reset_all_overrides_selection(cx);
        assert!(app.status.contains("Reset 2"), "status: {}", app.status);
        assert_eq!(app.doc.find(frame).unwrap().children[0].font_size, 16.0);
        assert_eq!(app.history.undo_depth(), depth + 5);
        app.reset_all_overrides_selection(cx);
        assert_eq!(app.history.undo_depth(), depth + 5, "no-op records nothing");

        // One undo restores the reset-all transaction.
        app.undo(cx);
        let overrides = &app
            .doc
            .find(frame)
            .unwrap()
            .instance
            .as_ref()
            .unwrap()
            .overrides;
        assert_eq!(overrides.len(), 2);
    });
}

#[gpui::test]
fn inline_text_override_double_click_ui(cx: &mut TestAppContext) {
    // PR32 §9: double-click cache text edits via one Text override;
    // Esc cancels, empty text is a valid override.
    let (doc, frame, _label) = component_doc();
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        let depth = app.history.undo_depth();
        let label_cache = app.doc.find(frame).unwrap().children[0].id;

        let mut dbl = down(120.0, 100.0);
        dbl.click_count = 2;
        app.canvas_mouse_down(&dbl, window, cx);
        assert!(!app.in_master(), "cache double-click is not master edit");
        assert!(app.text_edit.is_some(), "inline override session opens");
        // Sol PR32: an override session retains no opening
        // document snapshot (the commit transaction snapshots
        // itself); only the override identity and text.
        let session = app.text_edit.as_ref().unwrap();
        assert!(session.is_override);
        assert!(session.snapshot.is_none(), "cache session clones no doc");
        assert!(session.override_target.is_some());
        assert_eq!(app.selection, vec![label_cache]);
        app.on_key_down(&ctrl_key("a"), window, cx);
        type_text(app, window, cx, "World");
        app.on_key_down(&key("enter"), window, cx);
        assert!(app.text_edit.is_none());
        assert_eq!(app.doc.find(frame).unwrap().children[0].text, "World");
        assert_eq!(
            app.doc.components[0].variants[0].root.children[0].text, "Hello",
            "master text untouched"
        );
        assert_eq!(app.history.undo_depth(), depth + 1, "one undo per session");
        assert!(app.status.contains("override"), "status: {}", app.status);

        // Esc cancels with no document/history change.
        let before = app.doc.clone();
        app.canvas_mouse_down(&dbl, window, cx);
        assert!(app.text_edit.is_some());
        type_text(app, window, cx, "X");
        app.on_key_down(&key("escape"), window, cx);
        assert!(app.text_edit.is_none());
        assert_eq!(app.doc, before);
        assert_eq!(app.history.undo_depth(), depth + 1);

        // Empty text commits as an override, node stays.
        app.canvas_mouse_down(&dbl, window, cx);
        app.on_key_down(&ctrl_key("a"), window, cx);
        app.on_key_down(&key("backspace"), window, cx);
        app.on_key_down(&key("enter"), window, cx);
        assert_eq!(app.doc.find(frame).unwrap().children[0].text, "");
        assert_eq!(
            app.doc
                .find(frame)
                .unwrap()
                .instance
                .as_ref()
                .unwrap()
                .overrides
                .len(),
            1
        );
        assert_eq!(app.history.undo_depth(), depth + 2);
    });
}

#[gpui::test]
fn detach_and_swap_ui(cx: &mut TestAppContext) {
    // PR32 §7.5/§9.3: swap drops overrides (count surfaced),
    // detach bakes appearance into a plain frame; one undo each.
    let mut doc = Document::new();
    let frame = doc.create(NodeKind::Frame, 100.0, 80.0, 160.0, 48.0);
    doc.find_mut(frame).unwrap().name = "Card".into();
    let label = doc
        .create_child(frame, NodeKind::Text, 112.0, 92.0, 80.0, 20.0)
        .unwrap();
    doc.set_text(label, "Hello");
    let other_frame = doc.create(NodeKind::Frame, 400.0, 80.0, 160.0, 48.0);
    doc.find_mut(other_frame).unwrap().name = "Panel".into();
    let other_label = doc
        .create_child(other_frame, NodeKind::Text, 412.0, 92.0, 80.0, 20.0)
        .unwrap();
    doc.set_text(other_label, "Other");
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, _window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        app.selection = vec![other_frame];
        app.create_component_selection(cx);
        let card = app.doc.components[0].id;
        let panel = app.doc.components[1].id;
        assert_ne!(card, panel);

        // Override on the Card instance, then swap it to Panel.
        let label_cache = app.doc.find(frame).unwrap().children[0].id;
        app.select_cache_node(label_cache, cx);
        assert!(app.apply_cache_override(OverrideValue::Text("Save".into()), "Text"));
        let depth = app.history.undo_depth();
        app.selection = vec![frame];
        app.swap_selection_component(panel, cx);
        assert!(
            app.status.contains("1 override(s) dropped"),
            "{}",
            app.status
        );
        assert_eq!(
            app.doc
                .find(frame)
                .unwrap()
                .instance
                .as_ref()
                .unwrap()
                .component,
            panel
        );
        assert_eq!(app.doc.find(frame).unwrap().children[0].text, "Other");
        assert_eq!(app.selection, vec![frame]);
        assert_eq!(app.history.undo_depth(), depth + 1);
        app.swap_selection_component(panel, cx);
        assert_eq!(
            app.history.undo_depth(),
            depth + 1,
            "same-component swap is a no-op"
        );

        // Detach: plain frame, appearance preserved, one undo.
        app.detach_selection(cx);
        assert!(!app.doc.is_instance(frame));
        assert_eq!(app.doc.find(frame).unwrap().children[0].text, "Other");
        assert_eq!(app.history.undo_depth(), depth + 2);
        app.undo(cx);
        assert!(app.doc.is_instance(frame), "undo restores the instance");
        app.redo(cx);
        assert!(!app.doc.is_instance(frame));
        let depth = app.history.undo_depth();
        app.detach_selection(cx);
        assert_eq!(app.history.undo_depth(), depth, "plain frame cannot detach");
    });
}

#[gpui::test]
fn measured_detach_non_auto_hug_exact_rects_before_after_undo(cx: &mut TestAppContext) {
    // Dot PR32 P2: detach bakes with the paint measurer. A
    // non-auto Hug instance with a Hug text override paints at
    // shaped-text metrics (line height 1.3em, not the
    // approximate measurer's 1.2em); the old approximate
    // pre-bake resolve froze the approximate extent as the
    // detached frame's Fixed size, so the child overflowed /
    // the root snapped on the next measured relayout. Exact
    // root/child rects must survive detach, relayout, undo,
    // and redo unchanged.
    let mut doc = Document::new();
    let frame = doc.create(NodeKind::Frame, 100.0, 80.0, 160.0, 48.0);
    doc.find_mut(frame).unwrap().name = "Badge".into();
    let label = doc
        .create_child(frame, NodeKind::Text, 112.0, 92.0, 80.0, 20.0)
        .unwrap();
    doc.set_text(label, "Hello");
    doc.find_mut(label).unwrap().sizing = figcraft_doc::LayoutSizing {
        width: figcraft_doc::AxisSizing::hug(),
        height: figcraft_doc::AxisSizing::hug(),
    };
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, _window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        assert!(app.doc.is_instance(frame), "frame became an instance");
        assert!(
            app.doc.find(frame).unwrap().layout.is_none(),
            "non-auto root"
        );
        app.doc.find_mut(frame).unwrap().sizing = figcraft_doc::LayoutSizing {
            width: figcraft_doc::AxisSizing::hug(),
            height: figcraft_doc::AxisSizing::hug(),
        };
        assert!(app.relayout(cx));
        let label_cache = app.doc.find(frame).unwrap().children[0].id;
        app.select_cache_node(label_cache, cx);
        assert!(
            app.apply_cache_override(OverrideValue::Text("Detach measured please".into()), "Text")
        );
        assert!(app.relayout(cx), "painted baseline resolves");
        let rects = |app: &CraftApp| {
            let root = app.doc.find(frame).unwrap();
            let child = &root.children[0];
            (
                (root.x, root.y, root.w, root.h),
                (child.x, child.y, child.w, child.h),
            )
        };
        let before = rects(app);
        assert_eq!(before.0 .0, 100.0);
        assert_eq!(before.0 .1, 80.0);
        assert_eq!(before.1 .0, 112.0, "child at its authored offset");
        assert_eq!(before.1 .1, 92.0);
        assert!(
            (before.1 .3 - 20.8).abs() < 0.01,
            "paint line height 1.3em, not approximate 1.2em: {}",
            before.1 .3
        );
        assert_eq!(
            before.0 .2,
            12.0 + before.1 .2,
            "Hug extent = offset + child"
        );
        assert_eq!(
            before.0 .3,
            12.0 + before.1 .3,
            "Hug extent = offset + child"
        );

        let depth = app.history.undo_depth();
        app.selection = vec![frame];
        app.detach_selection(cx);
        assert!(!app.doc.is_instance(frame), "detached to a plain frame");
        assert_eq!(app.history.undo_depth(), depth + 1, "one undo entry");
        assert_eq!(rects(app), before, "exact rects after detach");
        assert!(app.relayout(cx));
        assert_eq!(rects(app), before, "measured relayout does not move them");
        assert_eq!(
            app.doc.find(frame).unwrap().children[0].text,
            "Detach measured please",
            "override baked into the authored child"
        );

        app.undo(cx);
        assert!(app.doc.is_instance(frame), "undo restores the instance");
        assert_eq!(rects(app), before, "exact rects after undo");
        app.redo(cx);
        assert!(!app.doc.is_instance(frame), "redo detaches again");
        assert_eq!(rects(app), before, "exact rects after redo");
    });
}

#[gpui::test]
fn swap_chooser_controls_bounded_closed_and_open(cx: &mut TestAppContext) {
    // Sol PR32: selecting an instance in a document with many
    // tiny component families must not clone every other
    // family name and build a button + listener per family on
    // every Properties render. Closed, the Swap chooser is
    // ONE toggle control; open, one bounded page of targets
    // plus Prev/Next. Controls built = toggle + targets +
    // pager buttons, exactly what render_instance_actions
    // constructs from swap_chooser's window.
    use crate::panels::properties::SWAP_PAGE_SIZE;
    let mut doc = Document::new();
    let frame = doc.create(NodeKind::Frame, 100.0, 80.0, 160.0, 48.0);
    doc.find_mut(frame).unwrap().name = "Card".into();
    let label = doc
        .create_child(frame, NodeKind::Text, 112.0, 92.0, 80.0, 20.0)
        .unwrap();
    doc.set_text(label, "Hello");
    let other_frame = doc.create(NodeKind::Frame, 400.0, 80.0, 160.0, 48.0);
    doc.find_mut(other_frame).unwrap().name = "Panel".into();
    let other_label = doc
        .create_child(other_frame, NodeKind::Text, 412.0, 92.0, 80.0, 20.0)
        .unwrap();
    doc.set_text(other_label, "Other");
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, _window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        app.selection = vec![other_frame];
        app.create_component_selection(cx);
        let card = app.doc.components[0].id;
        let panel = app.doc.components[1].id;
        // 119 more tiny families beside Panel: 120 swap targets.
        // Every clone needs fresh variant/root/label ids, not
        // just a fresh component id: validation registers all of
        // them document-wide, and duplicate ids would make the
        // swap at the end refuse on an invalid document.
        let template = app.doc.components[1].clone();
        for i in 0..119u64 {
            let mut def = template.clone();
            def.id = 10_000 + i;
            def.name = format!("Family {i}");
            def.variants[0].id = 20_000 + i;
            def.default_variant = 20_000 + i;
            def.variants[0].root.id = 30_000 + 2 * i;
            def.variants[0].root.children[0].id = 30_001 + 2 * i;
            app.doc.components.push(def);
        }
        let controls = |targets: usize, page: usize, has_more: bool| {
            1 + targets + if page > 0 || has_more { 2 } else { 0 }
        };

        // Closed (the default on selecting the instance, no
        // overrides, 120 targets): one toggle, zero targets.
        app.selection = vec![frame];
        let _ = app.render_properties(cx);
        assert!(!app.swap_picker_open, "chooser starts closed");
        let (total, targets, page, has_more) = app.swap_chooser(card);
        assert_eq!(total, 120);
        assert!(targets.is_empty(), "closed builds no target controls");
        assert_eq!(controls(targets.len(), page, has_more), 1);

        // Open: one bounded page, not 120 buttons.
        app.toggle_swap_picker(cx);
        assert!(app.swap_picker_open);
        let _ = app.render_properties(cx);
        let (total, targets, page, has_more) = app.swap_chooser(card);
        assert_eq!(total, 120);
        assert_eq!(targets.len(), SWAP_PAGE_SIZE);
        assert_eq!(targets[0].0, panel, "first target is Panel");
        assert_eq!(page, 0);
        assert!(has_more);
        assert_eq!(
            controls(targets.len(), page, has_more),
            1 + SWAP_PAGE_SIZE + 2,
            "open controls stay page-bounded"
        );

        // Next replaces the window; the last page clamps from
        // a deep raw index and Prev steps from the effective
        // page — controls bounded on every page.
        app.step_swap_page(true, page, cx);
        let (_, targets, page, has_more) = app.swap_chooser(card);
        assert_eq!(targets.len(), SWAP_PAGE_SIZE);
        assert_eq!(targets[0].0, 10_019, "second window, earlier rows gone");
        assert_eq!(page, 1);
        assert!(has_more);
        app.swap_page_idx = 99;
        let (_, targets, page, has_more) = app.swap_chooser(card);
        assert_eq!(page, 5, "120 targets / page size = 6 pages, clamped");
        assert_eq!(targets.len(), SWAP_PAGE_SIZE);
        assert!(!has_more);
        assert_eq!(
            controls(targets.len(), page, has_more),
            1 + SWAP_PAGE_SIZE + 2
        );
        app.step_swap_page(false, page, cx);
        let (_, _, page, _) = app.swap_chooser(card);
        assert_eq!(page, 4, "Prev steps from the effective page");

        // Selection change closes the chooser; returning does
        // not resurrect it open or on its old page.
        app.selection = Vec::new();
        let _ = app.render_properties(cx);
        assert!(!app.swap_picker_open, "selection change closes chooser");
        assert_eq!(app.swap_page_idx, 0);
        app.selection = vec![frame];
        let _ = app.render_properties(cx);
        assert!(!app.swap_picker_open, "returning stays closed");
        let (_, targets, _, _) = app.swap_chooser(card);
        assert!(targets.is_empty());

        // Swapping from the open chooser closes it.
        app.toggle_swap_picker(cx);
        assert!(app.swap_picker_open);
        app.swap_selection_component(panel, cx);
        assert_eq!(
            app.doc
                .find(frame)
                .unwrap()
                .instance
                .as_ref()
                .unwrap()
                .component,
            panel
        );
        assert!(!app.swap_picker_open, "swap closes the chooser");
        assert_eq!(app.swap_page_idx, 0);
    });
}

#[gpui::test]
fn cache_selection_guards_ui(cx: &mut TestAppContext) {
    // PR32 §9 matrix: first click selects instance, double-click
    // cache selects the cache node, drag/delete on cache are
    // rejected, marquee/Ctrl+A normalize cache to the instance.
    let mut doc = Document::new();
    let frame = doc.create(NodeKind::Frame, 100.0, 80.0, 200.0, 80.0);
    doc.find_mut(frame).unwrap().name = "Card".into();
    doc.create_child(frame, NodeKind::Rectangle, 112.0, 92.0, 32.0, 32.0)
        .unwrap();
    let label = doc
        .create_child(frame, NodeKind::Text, 156.0, 92.0, 80.0, 20.0)
        .unwrap();
    doc.set_text(label, "Hello");
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        let rect_cache = app.doc.find(frame).unwrap().children[0].id;

        // First click on cache selects the instance.
        app.canvas_mouse_down(&down(120.0, 100.0), window, cx);
        app.canvas_mouse_up(&up(120.0, 100.0), window, cx);
        assert_eq!(app.selection, vec![frame]);

        // Double-click cache rect enters instance context.
        let mut dbl = down(120.0, 100.0);
        dbl.click_count = 2;
        app.canvas_mouse_down(&dbl, window, cx);
        assert_eq!(app.selection, vec![rect_cache]);
        assert!(!app.in_master());
        assert!(app.text_edit.is_none());

        // Dragging the cache node is rejected, document untouched.
        let before = app.doc.clone();
        let depth = app.history.undo_depth();
        app.canvas_mouse_down(&down(120.0, 100.0), window, cx);
        app.canvas_mouse_move(&moved(180.0, 160.0), window, cx);
        app.canvas_mouse_up(&up(180.0, 160.0), window, cx);
        assert_eq!(app.doc, before);
        assert_eq!(app.history.undo_depth(), depth);
        assert!(
            app.status.contains("master intent"),
            "status: {}",
            app.status
        );

        // Delete on cache selection is rejected.
        app.on_key_down(&key("delete"), window, cx);
        assert_eq!(app.doc, before);
        assert!(
            app.status.contains("Cannot delete"),
            "status: {}",
            app.status
        );

        // Marquee normalizes cache hits to the instance.
        app.canvas_mouse_down(&down(50.0, 50.0), window, cx);
        app.canvas_mouse_move(&moved(400.0, 300.0), window, cx);
        app.canvas_mouse_up(&up(400.0, 300.0), window, cx);
        assert!(app.selection.contains(&frame));
        assert!(
            app.selection
                .iter()
                .all(|&id| !app.doc.is_cache_descendant(id)),
            "no cache ids in marquee selection: {:?}",
            app.selection
        );

        // Ctrl+A likewise excludes cache descendants.
        app.on_key_down(&ctrl_key("a"), window, cx);
        assert!(app
            .selection
            .iter()
            .all(|&id| !app.doc.is_cache_descendant(id)));
    });
}

#[gpui::test]
fn inline_override_commits_to_captured_node_on_target_navigation(cx: &mut TestAppContext) {
    // Sol PR32 P2: start inline-editing cache label A, then click
    // label B in the Properties override-target list
    // (select_cache_node). The edit must land on A, B stays
    // untouched, and selection ends on B. Same for a Layers click
    // while editing B.
    let mut doc = Document::new();
    let frame = doc.create(NodeKind::Frame, 100.0, 80.0, 220.0, 90.0);
    doc.find_mut(frame).unwrap().name = "Card".into();
    let a = doc
        .create_child(frame, NodeKind::Text, 112.0, 92.0, 80.0, 20.0)
        .unwrap();
    doc.set_text(a, "Alpha");
    let b = doc
        .create_child(frame, NodeKind::Text, 112.0, 120.0, 80.0, 20.0)
        .unwrap();
    doc.set_text(b, "Beta");
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        let depth = app.history.undo_depth();
        let label_a = app.doc.find(frame).unwrap().children[0].id;
        let label_b = app.doc.find(frame).unwrap().children[1].id;

        // Double-click A (inline override session), retype, then
        // navigate to B through the override-target action.
        let mut dbl_a = down(120.0, 100.0);
        dbl_a.click_count = 2;
        app.canvas_mouse_down(&dbl_a, window, cx);
        assert!(app.text_edit.is_some(), "inline session on A opens");
        assert_eq!(app.selection, vec![label_a]);
        app.on_key_down(&ctrl_key("a"), window, cx);
        type_text(app, window, cx, "Edited");
        app.select_cache_node(label_b, cx);
        assert!(app.text_edit.is_none(), "navigation finishes the session");
        assert_eq!(app.selection, vec![label_b], "selection ends on B");
        assert_eq!(
            app.doc.find(frame).unwrap().children[0].text,
            "Edited",
            "buffer commits to captured A, not to B"
        );
        assert_eq!(app.doc.find(frame).unwrap().children[1].text, "Beta");
        assert_eq!(app.history.undo_depth(), depth + 1, "one undo entry");
        // §13 dot set (one traversal): A dotted, B not.
        let dotted = app.overridden_cache_ids();
        assert!(dotted.contains(&label_a) && !dotted.contains(&label_b));

        // Reverse route: edit B inline, click A's Layers row.
        let mut dbl_b = down(120.0, 128.0);
        dbl_b.click_count = 2;
        app.canvas_mouse_down(&dbl_b, window, cx);
        assert!(app.text_edit.is_some(), "inline session on B opens");
        app.on_key_down(&ctrl_key("a"), window, cx);
        type_text(app, window, cx, "Bravo");
        app.layer_row_click(label_a, false, 1, window, cx);
        assert!(app.text_edit.is_none());
        assert_eq!(
            app.selection,
            vec![frame],
            "plain Layers cache click selects the instance"
        );
        assert_eq!(app.doc.find(frame).unwrap().children[0].text, "Edited");
        assert_eq!(app.doc.find(frame).unwrap().children[1].text, "Bravo");
        assert_eq!(app.history.undo_depth(), depth + 2);
        let dotted = app.overridden_cache_ids();
        assert!(dotted.contains(&label_a) && dotted.contains(&label_b));
    });
}

#[gpui::test]
fn layers_shift_click_normalizes_existing_cache_selection(cx: &mut TestAppContext) {
    // Sol PR32 P2: double-click a cache row (instance context),
    // then Shift-click an unrelated authored row — the existing
    // cache id must normalize to its instance (deduped), never
    // ride along in a mixed multi-selection.
    let (mut doc, frame, _label) = component_doc();
    let rect = doc.create(NodeKind::Rectangle, 400.0, 80.0, 60.0, 40.0);
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        let label_cache = app.doc.find(frame).unwrap().children[0].id;

        app.layer_row_click(label_cache, false, 2, window, cx);
        assert_eq!(app.selection, vec![label_cache], "instance context");
        app.layer_row_click(rect, true, 1, window, cx);
        assert_eq!(
            app.selection,
            vec![frame, rect],
            "cache normalized to instance before toggle"
        );
        assert!(app
            .selection
            .iter()
            .all(|&id| !app.doc.is_cache_descendant(id)));

        // Toggle rect back off, then Shift-click the instance row
        // from instance context: normalize-then-toggle empties it
        // instead of selecting [cache, instance].
        app.layer_row_click(rect, true, 1, window, cx);
        assert_eq!(app.selection, vec![frame]);
        app.layer_row_click(label_cache, false, 2, window, cx);
        assert_eq!(app.selection, vec![label_cache]);
        app.layer_row_click(frame, true, 1, window, cx);
        assert!(app.selection.is_empty(), "got {:?}", app.selection);

        // Duplicated/stale pre-existing selection dedupes too.
        app.selection = vec![label_cache, label_cache, frame, 999_999];
        app.layer_row_click(rect, true, 1, window, cx);
        assert_eq!(app.selection, vec![frame, rect]);

        // Canvas Shift-click obeys the same invariant.
        app.layer_row_click(label_cache, false, 2, window, cx);
        assert_eq!(app.selection, vec![label_cache]);
        app.canvas_mouse_down(&down_shift(430.0, 100.0), window, cx);
        app.canvas_mouse_up(&up(430.0, 100.0), window, cx);
        assert_eq!(app.selection, vec![frame, rect]);
        assert!(app
            .selection
            .iter()
            .all(|&id| !app.doc.is_cache_descendant(id)));
    });
}

#[gpui::test]
fn pin_current_text_override_survives_master_edit(cx: &mut TestAppContext) {
    // Sol PR32 P3: untouched focus/blur (Properties and inline)
    // and even retyping the same text record nothing; the
    // explicit Pin action stores equal-to-master text, which then
    // survives a master edit while a sibling instance follows.
    let (doc, frame, _label) = component_doc();
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        let comp = app.doc.components[0].id;
        let variant = app.doc.components[0].default_variant;
        let master_label = app.doc.components[0].variants[0].root.children[0].id;
        app.insert_instance_of(comp, cx);
        let second = app.selection[0];
        let depth = app.history.undo_depth();
        let label_cache = app.doc.find(frame).unwrap().children[0].id;
        let overrides = |app: &CraftApp| {
            app.doc
                .find(frame)
                .unwrap()
                .instance
                .as_ref()
                .unwrap()
                .overrides
                .len()
        };

        app.select_cache_node(label_cache, cx);
        // Untouched Properties focus/blur: no-op.
        app.activate_field(FieldId::Text, window, cx);
        app.flush_active_field();
        assert_eq!(app.active_field, None);
        assert_eq!(overrides(app), 0, "untouched blur pins nothing");
        assert_eq!(app.history.undo_depth(), depth);
        // Retyping the identical text: still no override (the
        // editors short-circuit; pinning is the explicit action).
        app.activate_field(FieldId::Text, window, cx);
        type_text(app, window, cx, "Hello");
        app.field_key_down(FieldId::Text, &key("enter"), window, cx);
        assert_eq!(overrides(app), 0);
        assert_eq!(app.history.undo_depth(), depth);
        // Untouched inline session: no-op.
        let mut dbl = down(120.0, 100.0);
        dbl.click_count = 2;
        app.canvas_mouse_down(&dbl, window, cx);
        assert!(app.text_edit.is_some());
        app.on_key_down(&key("enter"), window, cx);
        assert!(app.text_edit.is_none());
        assert_eq!(overrides(app), 0, "untouched inline commit pins nothing");
        assert_eq!(app.history.undo_depth(), depth);

        // Explicit pin of the equal-to-master value.
        app.select_cache_node(label_cache, cx);
        app.pin_cache_text_override(cx);
        assert_eq!(overrides(app), 1, "pin stores Hello == master");
        assert_eq!(app.history.undo_depth(), depth + 1, "one undo entry");
        assert!(app.cache_field_overridden(OverrideKind::Text));
        assert!(app.overridden_cache_ids().contains(&label_cache));
        let (owner, path) = app.doc.cache_override_path(label_cache).unwrap();
        assert_eq!(owner, frame);
        assert_eq!(
            app.doc.override_value(owner, &path, OverrideKind::Text),
            Some(OverrideValue::Text("Hello".to_string()))
        );
        // Pinning again is a no-op.
        app.pin_cache_text_override(cx);
        assert_eq!(overrides(app), 1);
        assert_eq!(app.history.undo_depth(), depth + 1);

        // Master edit: pinned instance keeps Hello, sibling follows.
        app.enter_master(comp, variant, cx);
        assert!(app.in_master());
        app.master_selection = vec![master_label];
        app.activate_field(FieldId::Text, window, cx);
        type_text(app, window, cx, "World");
        app.field_key_down(FieldId::Text, &key("enter"), window, cx);
        app.on_key_down(&key("escape"), window, cx);
        assert!(!app.in_master());
        assert_eq!(
            app.doc.find(frame).unwrap().children[0].text,
            "Hello",
            "pinned text survives the master edit"
        );
        assert_eq!(
            app.doc.find(second).unwrap().children[0].text,
            "World",
            "unpinned sibling follows the master"
        );
    });
}

#[gpui::test]
fn nested_instance_edit_master_opens_nested_component(cx: &mut TestAppContext) {
    // Sol PR32 P3: double-clicking a nested instance's padding
    // advertises "Edit master from Properties"; that action must
    // open the NESTED component/variant, not the outer owner's.
    let json = include_str!("../../../examples/components.craft.json");
    let doc = Document::from_json(json).expect("components fixture loads");
    let outer = doc.nodes[1].id;
    let nested_node = doc.nodes[1].children[1].clone();
    let nested = nested_node.id;
    let nested_inst = nested_node.instance.clone().expect("nested instance");
    let outer_inst = doc.nodes[1].instance.clone().expect("outer instance");
    assert_ne!(nested_inst.component, outer_inst.component);
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        // Guards: outer instance and plain cache node are no-ops.
        app.selection = vec![outer];
        app.edit_nested_instance_master(cx);
        assert!(!app.in_master(), "outer instance is not nested");
        let plain_cache = app.doc.find(outer).unwrap().children[0].id;
        app.selection = vec![plain_cache];
        app.edit_nested_instance_master(cx);
        assert!(!app.in_master(), "plain cache node has no master");

        // Double-click nested padding selects the nested instance
        // and advertises the Properties action.
        let mut dbl = down(nested_node.x + 4.0, nested_node.y + 4.0);
        dbl.click_count = 2;
        app.canvas_mouse_down(&dbl, window, cx);
        assert_eq!(app.selection, vec![nested]);
        assert!(
            app.status.contains("Edit master from Properties"),
            "status: {}",
            app.status
        );

        // The advertised action opens the nested master.
        app.edit_nested_instance_master(cx);
        assert!(app.in_master());
        assert_eq!(
            app.master_target(),
            Some((nested_inst.component, nested_inst.variant)),
            "nested component/variant, not the outer owner's"
        );
        assert!(
            app.status
                .contains(&app.component_name(nested_inst.component)),
            "status: {}",
            app.status
        );

        // Esc returns to the canvas with the nested selection.
        app.on_key_down(&key("escape"), window, cx);
        assert!(!app.in_master());
        assert_eq!(app.selection, vec![nested]);
    });
}

#[gpui::test]
fn reset_revealing_nested_override_status_is_neutral(cx: &mut TestAppContext) {
    // Sol PR32: an authored nested Button instance carrying its
    // own text override ("Nested save"), overridden again from
    // the outer canvas instance and then reset, reveals the
    // nested override, NOT the master — so neither per-field
    // reset nor Reset All may claim the field/instance "follows
    // master again"; they report only that this instance's
    // override was removed.
    let json = include_str!("../../../examples/components.craft.json");
    let mut doc = Document::from_json(json).expect("components fixture loads");
    let outer = doc.nodes[1].id;
    let nested_label = doc.nodes[1].children[1].children[1].id;
    assert_eq!(doc.find(nested_label).unwrap().text, "Nested save");
    let (owner, path) = doc.cache_override_path(nested_label).unwrap();
    assert_eq!(owner, outer);
    // The fixture's "Nested save" is only the OUTER instance's
    // override; the nested Button authored inside the Card
    // master carries none, so resetting the outer override
    // alone would reveal the Button master ("Button"). Author
    // the override on the nested instance itself (path[1] is
    // the label segment inside the nested Button family), then
    // drop the fixture's outer copy: the label must still read
    // "Nested save", now solely from the authored nested
    // override — the premise the resets below rely on.
    doc.components[1].variants[0].root.children[1]
        .instance
        .as_mut()
        .unwrap()
        .overrides
        .push(Override {
            path: vec![path[1]],
            value: OverrideValue::Text("Nested save".into()),
        });
    assert!(doc.reset_override(owner, &path, OverrideKind::Text));
    assert_eq!(
        doc.nodes[1].children[1].children[1].text, "Nested save",
        "authored nested override alone sustains the label"
    );
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, _window, cx| {
        reset_viewport(app);
        let label_text = |app: &CraftApp| {
            app.doc.find(outer).unwrap().children[1].children[1]
                .text
                .clone()
        };
        // Outer override masks the nested one.
        assert_eq!(
            app.doc
                .set_override(owner, &path, OverrideValue::Text("Outer save".into())),
            figcraft_doc::SetOverrideOutcome::Set
        );
        assert_eq!(label_text(app), "Outer save");

        // Per-field reset reveals the nested override.
        app.selection = vec![outer];
        app.reset_override_at(owner, path.clone(), OverrideKind::Text, cx);
        assert_eq!(
            label_text(app),
            "Nested save",
            "reset reveals the authored nested override, not the master"
        );
        assert!(
            app.status.contains("override removed from this instance"),
            "status: {}",
            app.status
        );
        assert!(
            !app.status.contains("follows master"),
            "status must not promise master tracking: {}",
            app.status
        );

        // Reset All makes the same honest claim.
        assert_eq!(
            app.doc
                .set_override(owner, &path, OverrideValue::Text("Outer save".into())),
            figcraft_doc::SetOverrideOutcome::Set
        );
        assert_eq!(label_text(app), "Outer save");
        app.selection = vec![outer];
        app.reset_all_overrides_selection(cx);
        assert_eq!(label_text(app), "Nested save");
        assert!(
            app.status.contains("from this instance"),
            "status: {}",
            app.status
        );
        assert!(
            !app.status.contains("follows master"),
            "status must not promise master tracking: {}",
            app.status
        );
    });
}

#[gpui::test]
fn measured_override_commits_and_resets_keep_measured_bounds(cx: &mut TestAppContext) {
    // Sol PR32: Properties override commits and resets resolve
    // with the app's paint measurer inside the transaction, so
    // the committed Hug/auto-layout bounds are already the
    // rendered bounds — an explicit relayout (what render does)
    // must not move them. Fixture: Button instance (id 1) with a
    // Hug label cache (id 3) in an auto-layout root.
    let json = include_str!("../../../examples/components.craft.json");
    let doc = Document::from_json(json).expect("components fixture loads");
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        assert!(app.relayout(cx), "measured baseline resolves");
        let widths = |app: &CraftApp| (app.doc.find(1).unwrap().w, app.doc.find(3).unwrap().w);
        app.select_cache_node(3, cx);
        assert_eq!(app.selection, vec![3]);

        // Text override through Properties.
        app.activate_field(FieldId::Text, window, cx);
        type_text(app, window, cx, "Measured override");
        app.field_key_down(FieldId::Text, &key("enter"), window, cx);
        assert_eq!(app.doc.find(3).unwrap().text, "Measured override");
        assert_eq!(app.history.undo_depth(), 1, "one undo entry");
        let committed = widths(app);
        assert!(app.relayout(cx));
        assert_eq!(widths(app), committed, "committed bounds are measured");

        // Font-size override likewise.
        app.activate_field(FieldId::FontSize, window, cx);
        type_text(app, window, cx, "20");
        app.field_key_down(FieldId::FontSize, &key("enter"), window, cx);
        assert_eq!(app.doc.find(3).unwrap().font_size, 20.0);
        assert_eq!(app.history.undo_depth(), 2);
        let committed = widths(app);
        assert!(app.relayout(cx));
        assert_eq!(widths(app), committed, "font-size bounds are measured");

        // Per-field reset: text follows master again, measured.
        app.reset_cache_override(OverrideKind::Text, cx);
        assert_eq!(app.doc.find(3).unwrap().text, "Button");
        assert_eq!(
            app.doc.find(3).unwrap().font_size,
            20.0,
            "other override stays"
        );
        assert_eq!(app.history.undo_depth(), 3);
        let committed = widths(app);
        assert!(app.relayout(cx));
        assert_eq!(widths(app), committed, "reset bounds are measured");

        // Reset-all: font size follows master again, measured.
        app.reset_all_overrides_selection(cx);
        assert!(app.status.contains("Reset 1"), "status: {}", app.status);
        assert_eq!(app.doc.find(3).unwrap().font_size, 16.0);
        assert_eq!(app.history.undo_depth(), 4);
        let committed = widths(app);
        assert!(app.relayout(cx));
        assert_eq!(widths(app), committed, "reset-all bounds are measured");
    });
}

#[gpui::test]
fn inline_override_refusal_preserves_buffer_and_history(cx: &mut TestAppContext) {
    // Sol PR32: the inline editor closes only after the measured
    // transaction succeeds. With the allocator exhausted and the
    // card instance's cache stripped, the measured resolve inside
    // the override transaction refuses; the session must stay
    // open with its buffer, and document/selection/history must
    // be exactly as before the commit.
    let json = include_str!("../../../examples/components.craft.json");
    let mut doc = Document::from_json(json).expect("components fixture loads");
    doc.nodes[1].children.clear();
    doc.next_id = u64::MAX;
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let before = app.doc.clone();

        // Double-click the Button label cache (id 3).
        let mut dbl = down(140.0, 95.0);
        dbl.click_count = 2;
        app.canvas_mouse_down(&dbl, window, cx);
        assert!(app.text_edit.is_some(), "inline override session opens");
        assert_eq!(app.selection, vec![3]);

        app.on_key_down(&ctrl_key("a"), window, cx);
        type_text(app, window, cx, "Nope");
        app.on_key_down(&key("enter"), window, cx);

        assert!(
            app.text_edit.is_some(),
            "refused commit keeps the editor open"
        );
        assert_eq!(
            app.text_edit.as_ref().unwrap().buffer,
            "Nope",
            "buffer preserved on refusal"
        );
        assert_eq!(app.doc, before, "refused commit mutates nothing");
        assert_eq!(app.selection, vec![3]);
        assert_eq!(app.history.undo_depth(), 0, "no history on refusal");
        assert_eq!(app.history.redo_depth(), 0);
        assert!(app.status.contains("refused"), "status: {}", app.status);

        // Esc still cancels the preserved session cleanly.
        app.on_key_down(&key("escape"), window, cx);
        assert!(app.text_edit.is_none());
        assert_eq!(app.doc, before);
        assert_eq!(app.history.undo_depth(), 0);
    });
}

#[gpui::test]
fn fill_swatch_click_commits_inline_edit_first(cx: &mut TestAppContext) {
    // Sol PR32 (-4): clicking a Properties fill swatch during
    // an inline cache-text edit finishes the edit first, then
    // applies Fill — both overrides land, editor closed, one
    // undo entry each. Driven through fill_swatch_click, the
    // exact handler both swatch rows call.
    let json = include_str!("../../../examples/components.craft.json");
    let doc = Document::from_json(json).expect("components fixture loads");
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let mut dbl = down(140.0, 95.0);
        dbl.click_count = 2;
        app.canvas_mouse_down(&dbl, window, cx);
        assert!(app.text_edit.is_some(), "inline override session opens");
        app.on_key_down(&ctrl_key("a"), window, cx);
        type_text(app, window, cx, "Swatch commit");

        let red = crate::panels::properties::SWATCHES[1];
        app.fill_swatch_click(red, cx);

        assert!(app.text_edit.is_none(), "inline edit finished by swatch");
        let label = app.doc.find(3).unwrap();
        assert_eq!(label.text, "Swatch commit", "text committed first");
        assert_eq!(label.fill, red, "fill override applied after");
        assert_eq!(app.selection, vec![3]);
        assert_eq!(app.history.undo_depth(), 2, "text + fill, one undo each");
        assert!(app.status.contains("Fill"), "status: {}", app.status);
    });
}

#[gpui::test]
fn fill_swatch_click_aborts_on_inline_refusal(cx: &mut TestAppContext) {
    // Sol PR32 (-4): same swatch handler, but the inline commit
    // is refused (allocator exhausted, as in
    // inline_override_refusal_preserves_buffer_and_history):
    // the swatch must abort — no Fill commit over the pending
    // buffer, session/buffer/selection/history preserved.
    let json = include_str!("../../../examples/components.craft.json");
    let mut doc = Document::from_json(json).expect("components fixture loads");
    doc.nodes[1].children.clear();
    doc.next_id = u64::MAX;
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        let before = app.doc.clone();
        let fill_before = app.doc.find(3).unwrap().fill;
        let mut dbl = down(140.0, 95.0);
        dbl.click_count = 2;
        app.canvas_mouse_down(&dbl, window, cx);
        assert!(app.text_edit.is_some(), "inline override session opens");
        app.on_key_down(&ctrl_key("a"), window, cx);
        type_text(app, window, cx, "Nope");

        app.fill_swatch_click(crate::panels::properties::SWATCHES[1], cx);

        assert!(
            app.text_edit.is_some(),
            "refused commit keeps the editor open"
        );
        assert_eq!(app.text_edit.as_ref().unwrap().buffer, "Nope");
        assert_eq!(app.doc, before, "swatch aborted: nothing mutated");
        assert_eq!(app.doc.find(3).unwrap().fill, fill_before, "no Fill commit");
        assert_eq!(app.selection, vec![3]);
        assert_eq!(app.history.undo_depth(), 0, "no history on refusal");
        assert!(app.status.contains("refused"), "status: {}", app.status);
    });
}

#[gpui::test]
fn cache_double_click_in_resize_handle_zone_two_clicks(cx: &mut TestAppContext) {
    // Sol PR32: actual two-click sequence, not a lone
    // click_count=2. A 4x4 cache rect sits entirely inside the
    // instance's top-left resize-handle zone (2px inside the
    // corner at 100% zoom): click 1 selects the instance, click 2
    // must enter instance context instead of starting a resize.
    let mut doc = Document::new();
    let frame = doc.create(NodeKind::Frame, 100.0, 80.0, 160.0, 48.0);
    doc.find_mut(frame).unwrap().name = "Card".into();
    doc.create_child(frame, NodeKind::Rectangle, 102.0, 82.0, 4.0, 4.0)
        .unwrap();
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        let rect_cache = app.doc.find(frame).unwrap().children[0].id;
        let rect = app.doc.find(rect_cache).unwrap();
        assert_eq!((rect.x, rect.y, rect.w, rect.h), (102.0, 82.0, 4.0, 4.0));
        app.selection.clear();
        let before = app.doc.clone();
        let depth = app.history.undo_depth();

        // Click 1 on the cache child selects the instance.
        app.canvas_mouse_down(&down(102.0, 82.0), window, cx);
        app.canvas_mouse_up(&up(102.0, 82.0), window, cx);
        assert_eq!(app.selection, vec![frame], "first click selects instance");

        // Click 2 at the same point (now inside the selected
        // instance's handle zone) enters instance context.
        let mut dbl = down(102.0, 82.0);
        dbl.click_count = 2;
        app.canvas_mouse_down(&dbl, window, cx);
        assert_eq!(
            app.selection,
            vec![rect_cache],
            "second click selects the cache child, not resize capture"
        );
        assert!(matches!(app.drag, Drag::None), "no resize drag started");
        app.canvas_mouse_up(&up(102.0, 82.0), window, cx);
        assert_eq!(app.doc, before, "double-click mutates nothing");
        assert_eq!(app.history.undo_depth(), depth);

        // A single click in the handle zone still resizes.
        app.selection = vec![frame];
        app.canvas_mouse_down(&down(102.0, 82.0), window, cx);
        assert!(
            matches!(app.drag, Drag::Resize { .. }),
            "single click in handle zone still captures resize"
        );
        app.drag = Drag::None;
    });
}

#[gpui::test]
fn shift_double_click_cache_in_resize_handle_zone_toggles_twice(cx: &mut TestAppContext) {
    // Sol PR32: Shift precedence over resize capture, actual
    // two-mouse-down sequence. The instance is already
    // selected and its 4x4 cache child sits entirely inside
    // the top-left resize-handle zone at (102, 82): both
    // Shift presses must toggle the owner off and back on —
    // neither may capture the resize handle.
    let mut doc = Document::new();
    let frame = doc.create(NodeKind::Frame, 100.0, 80.0, 160.0, 48.0);
    doc.find_mut(frame).unwrap().name = "Card".into();
    doc.create_child(frame, NodeKind::Rectangle, 102.0, 82.0, 4.0, 4.0)
        .unwrap();
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        let rect_cache = app.doc.find(frame).unwrap().children[0].id;
        assert_eq!(app.doc.hit_test(102.0, 82.0), Some(rect_cache));
        assert_eq!(
            app.doc.outermost_instance_ancestor(rect_cache),
            Some(frame),
            "point is the selected instance's cache child"
        );
        let before = app.doc.clone();
        let depth = app.history.undo_depth();

        // Mouse-down 1 (Shift): toggles the owner off instead
        // of capturing its resize handle.
        app.selection = vec![frame];
        app.canvas_mouse_down(&down_shift(102.0, 82.0), window, cx);
        assert!(
            app.selection.is_empty(),
            "first Shift press toggles owner off, selection: {:?}",
            app.selection
        );
        assert!(
            !matches!(app.drag, Drag::Resize { .. }),
            "first Shift press does not capture resize"
        );
        app.canvas_mouse_up(&up(102.0, 82.0), window, cx);

        // Mouse-down 2 (Shift, click_count 2): toggles the
        // owner back on — no resize, no cache entry.
        let mut shift_dbl = down_shift(102.0, 82.0);
        shift_dbl.click_count = 2;
        app.canvas_mouse_down(&shift_dbl, window, cx);
        assert_eq!(
            app.selection,
            vec![frame],
            "second Shift press toggles owner back on"
        );
        assert!(
            !matches!(app.drag, Drag::Resize { .. }),
            "second Shift press does not capture resize"
        );
        assert!(!app.in_master(), "no master-edit entry");
        app.canvas_mouse_up(&up(102.0, 82.0), window, cx);
        assert_eq!(app.doc, before, "shift toggles mutate nothing");
        assert_eq!(app.history.undo_depth(), depth);

        // Positive controls: a plain single click in the
        // handle zone still resizes, and so does a Shift-click
        // in the handle tolerance that hits no node (96, 82 is
        // outside the frame, inside its 6px tolerance).
        app.selection = vec![frame];
        app.canvas_mouse_down(&down(102.0, 82.0), window, cx);
        assert!(
            matches!(app.drag, Drag::Resize { id, .. } if id == frame),
            "plain single click in handle zone still resizes"
        );
        app.drag = Drag::None;
        assert_eq!(app.doc.hit_test(96.0, 82.0), None);
        app.canvas_mouse_down(&down_shift(96.0, 82.0), window, cx);
        assert!(
            matches!(app.drag, Drag::Resize { id, .. } if id == frame),
            "Shift-click hitting no node still captures resize"
        );
        app.drag = Drag::None;
        assert_eq!(app.doc, before);
        assert_eq!(app.history.undo_depth(), depth);
    });
}

#[gpui::test]
fn override_sections_paginate_bounded_and_reset_on_selection_change(cx: &mut TestAppContext) {
    // Sol PR32: a large instance must not build a Properties
    // control per override target on every render. Each
    // section renders ONE bounded page window (Prev/Next
    // replaces the window, earlier pages are not retained),
    // and moving selection to another instance and back
    // (A → B → A) resets both sections to the first page.
    use crate::panels::properties::OVERRIDE_PAGE_SIZE;
    let mut doc = Document::new();
    let frame = doc.create(NodeKind::Frame, 100.0, 80.0, 400.0, 400.0);
    doc.find_mut(frame).unwrap().name = "Grid".into();
    for i in 0..120 {
        let x = 110.0 + (i % 10) as f32 * 30.0;
        let y = 90.0 + (i / 10) as f32 * 30.0;
        doc.create_child(frame, NodeKind::Rectangle, x, y, 20.0, 20.0)
            .unwrap();
    }
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, _window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        let comp = app.doc.components[0].id;
        app.insert_instance_of(comp, cx);
        let second = app.selection[0];
        assert_ne!(second, frame);
        let all_ids: Vec<u64> = app
            .doc
            .override_targets(frame)
            .iter()
            .map(|t| t.cache_id)
            .collect();
        assert_eq!(all_ids.len(), 120);
        // 120 stored overrides on A, so the stored-override
        // window pages over a real total.
        let overrides: Vec<Override> = app
            .doc
            .override_targets(frame)
            .iter()
            .map(|t| Override {
                path: t.path.clone(),
                value: OverrideValue::Fill(Color::rgb(1, 2, 3)),
            })
            .collect();
        app.doc
            .find_mut(frame)
            .unwrap()
            .instance
            .as_mut()
            .unwrap()
            .overrides = overrides;
        let total = app
            .doc
            .find(frame)
            .unwrap()
            .instance
            .as_ref()
            .unwrap()
            .overrides
            .len();
        assert_eq!(total, 120);

        // Selecting A and rendering adopts its page context.
        app.selection = vec![frame];
        let _ = app.render_properties(cx);

        // First window is bounded, with more behind it.
        let (page, has_more, page_idx) = app.override_targets_page(frame);
        assert_eq!(page.len(), OVERRIDE_PAGE_SIZE);
        assert_eq!(
            page.iter().map(|t| t.cache_id).collect::<Vec<_>>(),
            all_ids[..OVERRIDE_PAGE_SIZE]
        );
        assert!(has_more);
        assert_eq!(page_idx, 0);
        assert_eq!(
            app.override_list_window(frame, total),
            (0, OVERRIDE_PAGE_SIZE, 0)
        );

        // Next REPLACES the window: still one page of rows,
        // the second slice — earlier rows are not retained.
        app.step_override_page(frame, true, true, 0, cx);
        let (page, has_more, page_idx) = app.override_targets_page(frame);
        assert_eq!(page.len(), OVERRIDE_PAGE_SIZE, "window stays bounded");
        assert_eq!(
            page.iter().map(|t| t.cache_id).collect::<Vec<_>>(),
            all_ids[OVERRIDE_PAGE_SIZE..OVERRIDE_PAGE_SIZE * 2]
        );
        assert!(has_more);
        assert_eq!(page_idx, 1);
        app.step_override_page(frame, true, true, 1, cx);
        let (page, has_more, page_idx) = app.override_targets_page(frame);
        assert_eq!(page.len(), 20);
        assert_eq!(
            page.iter().map(|t| t.cache_id).collect::<Vec<_>>(),
            all_ids[OVERRIDE_PAGE_SIZE * 2..]
        );
        assert!(!has_more, "last page reports no more");
        assert_eq!(page_idx, 2);

        // Prev returns to the previous window, same bound.
        app.step_override_page(frame, true, false, 2, cx);
        let (page, has_more, page_idx) = app.override_targets_page(frame);
        assert_eq!(page.len(), OVERRIDE_PAGE_SIZE);
        assert_eq!(
            page.iter().map(|t| t.cache_id).collect::<Vec<_>>(),
            all_ids[OVERRIDE_PAGE_SIZE..OVERRIDE_PAGE_SIZE * 2]
        );
        assert!(has_more);
        assert_eq!(page_idx, 1);

        // Stored-override window pages the same bounded way
        // and clamps to the last page.
        app.step_override_page(frame, false, true, 0, cx);
        assert_eq!(
            app.override_list_window(frame, total),
            (OVERRIDE_PAGE_SIZE, OVERRIDE_PAGE_SIZE * 2, 1)
        );
        app.step_override_page(frame, false, true, 1, cx);
        assert_eq!(
            app.override_list_window(frame, total),
            (OVERRIDE_PAGE_SIZE * 2, total, 2)
        );
        app.step_override_page(frame, false, true, 2, cx);
        assert_eq!(
            app.override_list_window(frame, total),
            (OVERRIDE_PAGE_SIZE * 2, total, 2),
            "past-the-end page clamps to the last window"
        );
        // Shrink under the deep raw index (Sol PR32): undoing
        // half the overrides leaves 60, so the panel displays
        // the clamped page 1 — and the FIRST Prev click must
        // leave it for page 0, not redisplay page 1 by
        // decrementing the raw index (3 → 2, still clamped).
        app.doc
            .find_mut(frame)
            .unwrap()
            .instance
            .as_mut()
            .unwrap()
            .overrides
            .truncate(60);
        assert_eq!(
            app.override_list_window(frame, 60),
            (OVERRIDE_PAGE_SIZE, 60, 1),
            "shrunk list displays the clamped page"
        );
        app.step_override_page(frame, false, false, 1, cx);
        assert_eq!(
            app.override_list_window(frame, 60),
            (0, OVERRIDE_PAGE_SIZE, 0),
            "first Prev after shrink steps from the effective page"
        );

        // A → B: selecting the other instance and rendering
        // resets both sections to the first page, however far
        // A was paged — without any pager click on B.
        app.selection = vec![second];
        let _ = app.render_properties(cx);
        let (page, has_more, page_idx) = app.override_targets_page(second);
        assert_eq!(page.len(), OVERRIDE_PAGE_SIZE);
        assert!(has_more);
        assert_eq!(page_idx, 0);
        assert_eq!(
            app.override_list_window(second, total),
            (0, OVERRIDE_PAGE_SIZE, 0)
        );

        // B → A (the return trip): A does NOT resurrect the
        // page it was left on; both sections start over.
        app.selection = vec![frame];
        let _ = app.render_properties(cx);
        let (page, has_more, page_idx) = app.override_targets_page(frame);
        assert_eq!(page.len(), OVERRIDE_PAGE_SIZE);
        assert_eq!(
            page.iter().map(|t| t.cache_id).collect::<Vec<_>>(),
            all_ids[..OVERRIDE_PAGE_SIZE],
            "A → B → A renders A's first window again"
        );
        assert!(has_more);
        assert_eq!(page_idx, 0);
        assert_eq!(
            app.override_list_window(frame, total),
            (0, OVERRIDE_PAGE_SIZE, 0)
        );
    });
}

#[gpui::test]
fn override_targets_page_clamps_after_shrink_via_undo_same_selection(cx: &mut TestAppContext) {
    // Sol PR32: page deep into an instance's targets, then
    // undo the master edits that added the descendants while
    // the SAME instance stays selected. Owner/component/
    // variant are unchanged, so pagination does not reset —
    // the rendered window must clamp to the last valid page
    // (effective page), not strand on an empty page that
    // Prev leaves one empty page at a time.
    use crate::panels::properties::OVERRIDE_PAGE_SIZE;
    let (doc, frame, _label) = component_doc();
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, _window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        let comp = app.doc.components[0].id;
        let variant = app.doc.components[0].default_variant;
        let root = app.doc.components[0].variants[0].root.id;
        assert_eq!(app.doc.override_targets(frame).len(), 1);

        // Two master edits, one undo entry each: 1 -> 60 -> 120
        // targets.
        for count in [59usize, 60] {
            app.history.commit(&app.doc);
            for _ in 0..count {
                let (outcome, created) = app.doc.master_add_child(
                    comp,
                    variant,
                    root,
                    NodeKind::Rectangle,
                    8.0,
                    8.0,
                    4.0,
                    4.0,
                );
                assert!(outcome.is_changed(), "master add refused");
                assert!(created.is_some());
            }
        }
        assert_eq!(app.doc.override_targets(frame).len(), 120);

        // Select the instance, render (adopts its page key),
        // and page to the last window.
        app.selection = vec![frame];
        let _ = app.render_properties(cx);
        app.step_override_page(frame, true, true, 0, cx);
        app.step_override_page(frame, true, true, 1, cx);
        let (page, has_more, page_idx) = app.override_targets_page(frame);
        assert_eq!(page.len(), 20);
        assert!(!has_more);
        assert_eq!(page_idx, 2);

        // Undo the second master edit: 60 targets remain, the
        // same instance is still selected, and the raw page
        // index (2) is past the end. The window clamps to
        // effective page 1 with the final 10 targets.
        app.undo(cx);
        assert_eq!(app.selection, vec![frame], "same instance selected");
        assert!(!app.in_master());
        let _ = app.render_properties(cx);
        let remaining: Vec<u64> = app
            .doc
            .override_targets(frame)
            .iter()
            .map(|t| t.cache_id)
            .collect();
        assert_eq!(remaining.len(), 60);
        let (page, has_more, page_idx) = app.override_targets_page(frame);
        assert_eq!(page_idx, 1, "clamped to the last valid page");
        assert_eq!(page.len(), 10);
        assert_eq!(
            page.iter().map(|t| t.cache_id).collect::<Vec<_>>(),
            remaining[OVERRIDE_PAGE_SIZE..]
        );
        assert!(!has_more);

        // Undo the first master edit too: one target remains
        // under the same selection and deep raw index. The
        // window clamps all the way to page 0 — no empty
        // pages to step back through.
        app.undo(cx);
        assert_eq!(app.selection, vec![frame], "same instance selected");
        let _ = app.render_properties(cx);
        let (page, has_more, page_idx) = app.override_targets_page(frame);
        assert_eq!(page_idx, 0, "clamped to the only valid page");
        assert_eq!(page.len(), 1);
        assert!(!has_more);

        // Redo restores 60 targets; still clamped to page 1,
        // and the FIRST Prev steps from that effective page
        // to page 0 (not from the raw index 2 to another
        // clamped/empty page).
        app.redo(cx);
        assert_eq!(app.selection, vec![frame], "same instance selected");
        let _ = app.render_properties(cx);
        let (page, has_more, page_idx) = app.override_targets_page(frame);
        assert_eq!((page.len(), has_more, page_idx), (10, false, 1));
        app.step_override_page(frame, true, false, page_idx, cx);
        let (page, has_more, page_idx) = app.override_targets_page(frame);
        assert_eq!(page_idx, 0, "Prev steps from the effective page");
        assert_eq!(page.len(), OVERRIDE_PAGE_SIZE);
        assert!(has_more);
    });
}

#[gpui::test]
fn layers_override_dots_skip_no_override_owner_work(cx: &mut TestAppContext) {
    // Sol PR32: Layers dots must not enter a no-override
    // owner's cache at all — a flat 60,000-child instance
    // with zero overrides examines only the owner node, not
    // 60,000 temporary path vectors for an empty dot set.
    // With an override, the same cache is walked with
    // borrowed stored paths and one reused path buffer
    // (push/pop), and the dotted node is still found.
    let json = include_str!("../../../examples/components.craft.json");
    let doc = Document::from_json(json).expect("components fixture loads");
    let (fixture_app, fixture_cx) =
        cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    fixture_app.update_in(fixture_cx, |app, _window, _cx| {
        // Nested boundary paths still dot exactly the
        // overridden cache nodes (fixture ids: Label 3,
        // Title 5, nested Label 8; not Icon 2/7 or the
        // nested instance node 6 itself).
        let dotted = app.overridden_cache_ids();
        assert_eq!(dotted, HashSet::from([3, 5, 8]));
    });

    let (doc, frame, _label) = component_doc();
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, _window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        let comp = app.doc.components[0].id;
        // Expanded-cache stand-in: 60,000 flat cache children,
        // keys 2..=60,001, ids 100,000..=159,999.
        app.doc.find_mut(frame).unwrap().children = (0..60_000u64)
            .map(|i| {
                let mut node = Node::new(
                    100_000 + i,
                    NodeKind::Rectangle,
                    "c".into(),
                    0.0,
                    0.0,
                    1.0,
                    1.0,
                );
                node.key = i + 2;
                node
            })
            .collect();

        // Zero overrides: the owner is examined, its cache
        // subtree is skipped whole.
        let mut work = 0;
        let dotted = app.overridden_cache_ids_counted(&mut work);
        assert!(dotted.is_empty());
        assert_eq!(
            work, 1,
            "no-override owner skipped: cache children never examined"
        );

        // One override on the last cache child: the cache is
        // walked (owner + 60,000 children) and only that
        // child is dotted.
        app.doc
            .find_mut(frame)
            .unwrap()
            .instance
            .as_mut()
            .unwrap()
            .overrides
            .push(Override {
                path: vec![OverrideSegment {
                    key: 60_001,
                    component: comp,
                }],
                value: OverrideValue::Fill(Color::rgb(1, 2, 3)),
            });
        let mut work = 0;
        let dotted = app.overridden_cache_ids_counted(&mut work);
        assert_eq!(dotted, HashSet::from([159_999]));
        assert_eq!(work, 60_001, "owner + every cache child examined once");
    });
}

#[gpui::test]
fn numeric_reformat_unchanged_does_not_pin_layout_override(cx: &mut TestAppContext) {
    // Sol PR32: on an unoverridden cache frame with gap 8,
    // entering `8.0` (or padding `4.00`) is a reformat, not an
    // edit — no Layout override, no undo entry, and a later
    // master padding edit still reaches the instance.
    let mut doc = Document::new();
    let outer = doc.create(NodeKind::Frame, 100.0, 80.0, 240.0, 120.0);
    doc.find_mut(outer).unwrap().name = "Card".into();
    let inner = doc
        .create_child(outer, NodeKind::Frame, 112.0, 92.0, 200.0, 80.0)
        .unwrap();
    doc.find_mut(inner).unwrap().name = "Stack".into();
    let label = doc
        .create_child(inner, NodeKind::Text, 124.0, 104.0, 80.0, 20.0)
        .unwrap();
    doc.set_text(label, "Hello");
    let layout = AutoLayout {
        gap: 8.0,
        padding: figcraft_doc::Insets::uniform(4.0),
        ..Default::default()
    };
    // set_auto_layout only edits an existing auto frame; a plain
    // frame must be enabled first or the edit is refused.
    assert!(doc.enable_auto_layout(inner));
    assert!(doc.set_auto_layout(inner, layout));
    assert!(doc.resolve());
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.selection = vec![outer];
        app.create_component_selection(cx);
        let comp = app.doc.components[0].id;
        let variant = app.doc.components[0].default_variant;
        let overrides = |app: &CraftApp| {
            app.doc
                .find(outer)
                .unwrap()
                .instance
                .as_ref()
                .unwrap()
                .overrides
                .len()
        };
        let inner_cache = app.doc.find(outer).unwrap().children[0].id;
        let layout = app.doc.find(inner_cache).unwrap().layout.unwrap();
        assert_eq!((layout.gap, layout.padding.left), (8.0, 4.0));
        let depth = app.history.undo_depth();

        app.select_cache_node(inner_cache, cx);
        assert!(app.field_enabled(FieldId::Gap));
        app.activate_field(FieldId::Gap, window, cx);
        type_text(app, window, cx, "8.0");
        app.field_key_down(FieldId::Gap, &key("enter"), window, cx);
        assert_eq!(app.active_field, None);
        assert_eq!(app.status, "Unchanged");
        assert_eq!(overrides(app), 0, "reformat pins no Layout override");
        assert_eq!(app.history.undo_depth(), depth, "reformat records no undo");

        app.activate_field(FieldId::PadLeft, window, cx);
        type_text(app, window, cx, "4.00");
        app.field_key_down(FieldId::PadLeft, &key("enter"), window, cx);
        assert_eq!(overrides(app), 0);
        assert_eq!(app.history.undo_depth(), depth);

        // Master tracking: a master padding edit reaches the
        // instance because nothing was pinned.
        let master_inner = app.doc.components[0].variants[0].root.children[0].id;
        app.enter_master(comp, variant, cx);
        assert!(app.in_master());
        app.master_selection = vec![master_inner];
        app.activate_field(FieldId::PadLeft, window, cx);
        type_text(app, window, cx, "12");
        app.field_key_down(FieldId::PadLeft, &key("enter"), window, cx);
        app.on_key_down(&key("escape"), window, cx);
        assert!(!app.in_master());
        let layout = app.doc.find(outer).unwrap().children[0].layout.unwrap();
        assert_eq!(layout.padding.left, 12.0, "instance follows master padding");
        assert_eq!(layout.gap, 8.0);
        assert_eq!(overrides(app), 0);
    });
}

#[gpui::test]
fn double_click_neighbor_cache_does_not_steal_plain_resize_handle(cx: &mut TestAppContext) {
    // Sol PR32: the cache double-click exception applies only
    // to cache owned by the selected instance. A plain
    // rectangle's handle tolerance overlaps a neighboring
    // instance's cache at (203, 84) — outside the rectangle
    // (right edge 200), inside its top-right handle tolerance
    // and inside the neighbor's cache child. Both clicks of
    // the two-click sequence must capture the resize handle.
    let mut doc = Document::new();
    let frame = doc.create(NodeKind::Frame, 202.0, 80.0, 160.0, 48.0);
    doc.find_mut(frame).unwrap().name = "Card".into();
    doc.create_child(frame, NodeKind::Rectangle, 202.0, 82.0, 40.0, 20.0)
        .unwrap();
    let plain = doc.create(NodeKind::Rectangle, 100.0, 80.0, 100.0, 48.0);
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        let cache = app.doc.find(frame).unwrap().children[0].id;
        let rect = app.doc.find(cache).unwrap();
        assert_eq!((rect.x, rect.y, rect.w, rect.h), (202.0, 82.0, 40.0, 20.0));
        assert_eq!(
            app.doc.outermost_instance_ancestor(cache),
            Some(frame),
            "point is in the neighboring instance's cache"
        );
        let before = app.doc.clone();
        let depth = app.history.undo_depth();

        app.selection = vec![plain];
        // Click 1 captures the plain rectangle's resize handle.
        app.canvas_mouse_down(&down(203.0, 84.0), window, cx);
        assert!(
            matches!(app.drag, Drag::Resize { id, .. } if id == plain),
            "first click captures the plain handle"
        );
        assert_eq!(app.selection, vec![plain]);
        app.canvas_mouse_up(&up(203.0, 84.0), window, cx);

        // Click 2 must not enter the neighboring instance.
        let mut dbl = down(203.0, 84.0);
        dbl.click_count = 2;
        app.canvas_mouse_down(&dbl, window, cx);
        assert!(
            matches!(app.drag, Drag::Resize { id, .. } if id == plain),
            "second click still resizes, not neighbor cache entry"
        );
        assert_eq!(app.selection, vec![plain]);
        app.canvas_mouse_up(&up(203.0, 84.0), window, cx);
        assert_eq!(app.doc, before, "handle clicks mutate nothing");
        assert_eq!(app.history.undo_depth(), depth);

        // Positive control: with the owning instance selected,
        // the same double-click still enters its cache.
        app.selection = vec![frame];
        app.canvas_mouse_down(&dbl, window, cx);
        assert_eq!(app.selection, vec![cache]);
        assert!(matches!(app.drag, Drag::None));
        app.canvas_mouse_up(&up(203.0, 84.0), window, cx);
    });
}

#[gpui::test]
fn instance_frame_padding_double_click_in_resize_handle_zone_two_clicks(cx: &mut TestAppContext) {
    // Sol PR32: actual two-click sequence on the instance's own
    // frame/padding, not a cache child. The child sits away from
    // the top-left corner, so (102, 82) hits the instance itself
    // inside its resize-handle zone at 100% zoom: click 1 selects
    // the instance, click 2 must enter master-edit instead of
    // being swallowed by resize capture.
    let mut doc = Document::new();
    let frame = doc.create(NodeKind::Frame, 100.0, 80.0, 160.0, 48.0);
    doc.find_mut(frame).unwrap().name = "Card".into();
    doc.create_child(frame, NodeKind::Rectangle, 140.0, 92.0, 40.0, 20.0)
        .unwrap();
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        assert_eq!(
            app.doc.hit_test(102.0, 82.0),
            Some(frame),
            "padding point hits the instance itself, no cache owner"
        );
        assert_eq!(app.doc.outermost_instance_ancestor(frame), None);
        let before = app.doc.clone();
        let depth = app.history.undo_depth();

        // A single click in the handle zone still resizes.
        app.selection = vec![frame];
        app.canvas_mouse_down(&down(102.0, 82.0), window, cx);
        assert!(
            matches!(app.drag, Drag::Resize { id, .. } if id == frame),
            "single click in handle zone still captures resize"
        );
        app.drag = Drag::None;

        // Click 1 on the exposed padding selects the instance.
        app.selection.clear();
        app.canvas_mouse_down(&down(102.0, 82.0), window, cx);
        app.canvas_mouse_up(&up(102.0, 82.0), window, cx);
        assert_eq!(app.selection, vec![frame], "first click selects instance");
        assert!(!app.in_master(), "first click is not master-edit");

        // Click 2 at the same point (now inside the selected
        // instance's handle zone) enters master-edit.
        let mut dbl = down(102.0, 82.0);
        dbl.click_count = 2;
        app.canvas_mouse_down(&dbl, window, cx);
        assert!(
            app.in_master(),
            "second click on own frame padding enters master-edit, not resize"
        );
        assert!(
            !matches!(app.drag, Drag::Resize { .. }),
            "no resize drag started"
        );
        app.canvas_mouse_up(&up(102.0, 82.0), window, cx);
        assert_eq!(app.doc, before, "double-click mutates nothing");
        assert_eq!(app.history.undo_depth(), depth);
    });
}

#[gpui::test]
fn normalize_selection_empty_and_early_stop_work_bounded(cx: &mut TestAppContext) {
    // Sol PR32: Shift-click normalization must not build
    // whole-document indexes. Empty selection examines nothing;
    // a nonempty selection retains only requested ids and stops
    // once they are all resolved, even with a 60,000-child
    // expanded instance later in the document. Stale-id,
    // deduplication, and ordering behavior is preserved.
    let mut doc = Document::new();
    let plain = doc.create(NodeKind::Rectangle, 400.0, 80.0, 60.0, 40.0);
    let frame = doc.create(NodeKind::Frame, 100.0, 80.0, 160.0, 48.0);
    doc.find_mut(frame).unwrap().name = "Card".into();
    doc.create_child(frame, NodeKind::Text, 112.0, 92.0, 80.0, 20.0)
        .unwrap();
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, _window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        let label_cache = app.doc.find(frame).unwrap().children[0].id;

        // Preservation: cache -> instance, first-occurrence
        // order, duplicates collapse, stale ids drop.
        app.selection = vec![label_cache, plain, label_cache, 999_999, frame];
        app.normalize_selection_to_authored();
        assert_eq!(app.selection, vec![frame, plain]);

        // Expanded-cache stand-in: 60,000 flat cache children,
        // keys 2..=60,001, ids 100,000..=159,999.
        app.doc.find_mut(frame).unwrap().children = (0..60_000u64)
            .map(|i| {
                let mut node = Node::new(
                    100_000 + i,
                    NodeKind::Rectangle,
                    "c".into(),
                    0.0,
                    0.0,
                    1.0,
                    1.0,
                );
                node.key = i + 2;
                node
            })
            .collect();

        // Empty selection (Shift-click from no selection):
        // fast path, zero nodes examined.
        app.selection.clear();
        let mut work = 0;
        app.normalize_selection_to_authored_counted(&mut work);
        assert!(app.selection.is_empty());
        assert_eq!(work, 0, "empty selection never walks the document");

        // Nonempty, all requested ids resolve early: plain,
        // the instance, and its first cache child are the only
        // nodes examined — the remaining 59,999 cache children
        // are never visited.
        app.selection = vec![100_000, plain, 100_000, frame];
        let mut work = 0;
        app.normalize_selection_to_authored_counted(&mut work);
        assert_eq!(app.selection, vec![frame, plain]);
        assert_eq!(
            work, 3,
            "early stop once requested ids resolve (plain + instance + first cache child)"
        );
    });
}

#[gpui::test]
fn shift_double_click_cache_toggles_authored_canvas_and_layers(cx: &mut TestAppContext) {
    // Sol PR32: Shift-double-click a cache text node with an
    // unrelated rectangle selected. Click one adds the owner;
    // click two must toggle it back off — never discard the
    // multi-selection for inline editing (Canvas) or instance
    // context (Layers).
    let (mut doc, frame, _label) = component_doc();
    let rect = doc.create(NodeKind::Rectangle, 400.0, 80.0, 60.0, 40.0);
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        let label_cache = app.doc.find(frame).unwrap().children[0].id;
        let before = app.doc.clone();
        let depth = app.history.undo_depth();

        // Canvas two-click sequence on the cache label
        // (112..192, 92..112), away from any resize handle.
        app.selection = vec![rect];
        app.canvas_mouse_down(&down_shift(120.0, 100.0), window, cx);
        app.canvas_mouse_up(&up(120.0, 100.0), window, cx);
        assert_eq!(app.selection, vec![rect, frame], "click one adds owner");
        assert!(app.text_edit.is_none());
        let mut shift_dbl = down_shift(120.0, 100.0);
        shift_dbl.click_count = 2;
        app.canvas_mouse_down(&shift_dbl, window, cx);
        assert_eq!(
            app.selection,
            vec![rect],
            "click two toggles owner off, multi-selection kept"
        );
        assert!(app.text_edit.is_none(), "no inline cache editing");
        assert!(!app.in_master(), "no master-edit entry");
        app.canvas_mouse_up(&up(120.0, 100.0), window, cx);
        assert_eq!(app.doc, before, "shift toggles mutate nothing");
        assert_eq!(app.history.undo_depth(), depth);

        // Layers two-click sequence on the cache row.
        app.selection = vec![rect];
        app.layer_row_click(label_cache, true, 1, window, cx);
        assert_eq!(app.selection, vec![rect, frame], "click one adds owner");
        app.layer_row_click(label_cache, true, 2, window, cx);
        assert_eq!(
            app.selection,
            vec![rect],
            "click two toggles owner off, not instance context"
        );
        assert_eq!(app.active_field, None, "no rename activation");
        assert_eq!(app.doc, before);
        assert_eq!(app.history.undo_depth(), depth);

        // Positive controls: plain double-click still enters
        // instance context in Layers and inline editing on
        // Canvas.
        app.layer_row_click(label_cache, false, 2, window, cx);
        assert_eq!(app.selection, vec![label_cache], "plain dbl enters context");
        app.selection = vec![rect];
        let mut dbl = down(120.0, 100.0);
        dbl.click_count = 2;
        app.canvas_mouse_down(&dbl, window, cx);
        assert!(app.text_edit.is_some(), "plain dbl edits cache text");
        app.on_key_down(&key("escape"), window, cx);
        assert!(app.text_edit.is_none());
        assert_eq!(app.doc, before);
        assert_eq!(app.history.undo_depth(), depth);
    });
}

#[gpui::test]
fn override_targets_last_page_reuses_retained_index_across_renders(cx: &mut TestAppContext) {
    // Sol PR32: repeated Properties renders of the last
    // override-target page reuse the retained authored index
    // (same authored revision) instead of rebuilding it.
    let mut doc = Document::new();
    let frame = doc.create(NodeKind::Frame, 100.0, 80.0, 400.0, 400.0);
    doc.find_mut(frame).unwrap().name = "Grid".into();
    for i in 0..120 {
        let x = 110.0 + (i % 10) as f32 * 30.0;
        let y = 90.0 + (i / 10) as f32 * 30.0;
        doc.create_child(frame, NodeKind::Rectangle, x, y, 20.0, 20.0)
            .unwrap();
    }
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, _window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        app.selection = vec![frame];
        let _ = app.render_properties(cx);
        app.step_override_page(frame, true, true, 0, cx);
        app.step_override_page(frame, true, true, 1, cx);
        let (page, has_more, page_idx) = app.override_targets_page(frame);
        assert_eq!(
            (page.len(), has_more, page_idx),
            (20, false, 2),
            "last page"
        );
        let page_ids: Vec<u64> = page.iter().map(|t| t.cache_id).collect();
        let built = app.override_target_index.authored_work();
        assert!(built > 0, "first last-page fetch built the index");
        // Cache visits (Sol PR32): authored-work reuse alone
        // still recounted past ~100 cache entries per render;
        // the retained window must make repeats visit-free.
        let visits = app.override_target_index.cache_visits();
        assert!(visits > 100, "first last-page fetch walked the cache");

        for render in 0..3 {
            let _ = app.render_properties(cx);
            let (again, has_more, page_idx) = app.override_targets_page(frame);
            assert_eq!((again.len(), has_more, page_idx), (20, false, 2));
            assert_eq!(
                again.iter().map(|t| t.cache_id).collect::<Vec<_>>(),
                page_ids,
                "render {render}: same last page"
            );
            assert_eq!(
                app.override_target_index.authored_work(),
                built,
                "render {render}: retained index reused, no authored rebuild"
            );
            assert_eq!(
                app.override_target_index.cache_visits(),
                visits,
                "render {render}: retained window, zero cache visits"
            );
        }
    });
}

#[gpui::test]
fn variant_axis_duplicate_switch_remove_ui(cx: &mut TestAppContext) {
    // PR33 §7.5/§9.2 Properties flow: Add axis -> Duplicate
    // variant (switches onto the copy, one undo) -> axis
    // selectors -> Add value -> missing-combination no-op ->
    // duplicate into the new value -> Remove variant
    // (reassigns, one undo) -> last variant rejected.
    let (doc, frame, _label) = component_doc();
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, _window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        let comp = app.doc.components[0].id;
        let first_variant = app.doc.components[0].default_variant;

        // Text override on the instance: it must survive every
        // switch between duplicated variants (keys preserved).
        let label_cache = app.doc.find(frame).unwrap().children[0].id;
        app.select_cache_node(label_cache, cx);
        assert!(app.apply_cache_override(OverrideValue::Text("Save".into()), "Text"));
        app.selection = vec![frame];
        let mut depth = app.history.undo_depth();

        // Add axis: existing variant reads Value 1.
        app.add_axis_selection(cx);
        assert_eq!(
            app.history.undo_depth(),
            depth + 1,
            "one undo: {}",
            app.status
        );
        depth += 1;
        assert_eq!(app.doc.components[0].axes.len(), 1);
        assert_eq!(app.doc.components[0].axes[0].name, "Axis 1");
        assert_eq!(
            app.doc.components[0].variants[0].props,
            vec![("Axis 1".to_string(), "Value 1".to_string())]
        );
        assert!(app.status.contains("Axis 'Axis 1' added"), "{}", app.status);

        // Duplicate variant: copy created AND selected, still
        // one undo step for both halves, override kept.
        app.duplicate_selection_variant(cx);
        assert_eq!(
            app.history.undo_depth(),
            depth + 1,
            "one undo: {}",
            app.status
        );
        depth += 1;
        assert_eq!(app.doc.components[0].variants.len(), 2);
        let second_variant = app
            .doc
            .find(frame)
            .unwrap()
            .instance
            .as_ref()
            .unwrap()
            .variant;
        assert_ne!(second_variant, first_variant, "switched onto the copy");
        assert_eq!(app.variant_label(comp, second_variant), "Axis 1: Value 2");
        assert_eq!(app.doc.find(frame).unwrap().children[0].text, "Save");
        assert!(
            app.status.contains("duplicated and selected"),
            "{}",
            app.status
        );
        assert_eq!(app.selection, vec![frame]);

        // Axis selector back to Value 1, then Value 2 again;
        // re-clicking the current value is a no-op.
        app.switch_selection_axis("Axis 1".to_string(), "Value 1".to_string(), cx);
        assert_eq!(app.history.undo_depth(), depth + 1);
        depth += 1;
        assert_eq!(
            app.doc
                .find(frame)
                .unwrap()
                .instance
                .as_ref()
                .unwrap()
                .variant,
            first_variant
        );
        assert_eq!(app.doc.find(frame).unwrap().children[0].text, "Save");
        app.switch_selection_axis("Axis 1".to_string(), "Value 2".to_string(), cx);
        assert_eq!(app.history.undo_depth(), depth + 1);
        depth += 1;
        app.switch_selection_axis("Axis 1".to_string(), "Value 2".to_string(), cx);
        assert_eq!(app.history.undo_depth(), depth, "same value: no history");
        assert!(
            app.status.contains("Already on that variant"),
            "{}",
            app.status
        );

        // Add value creates no variant; switching to it is the
        // §7.5 missing-combination no-op (status, no history).
        app.add_axis_value_selection("Axis 1".to_string(), cx);
        assert_eq!(app.history.undo_depth(), depth + 1);
        depth += 1;
        assert_eq!(
            app.doc.components[0].variants.len(),
            2,
            "no variant created"
        );
        assert_eq!(app.doc.components[0].axes[0].values.len(), 3);
        let before = app.doc.clone();
        app.switch_selection_axis("Axis 1".to_string(), "Value 3".to_string(), cx);
        assert_eq!(app.history.undo_depth(), depth, "missing combo: no history");
        assert_eq!(app.doc, before, "missing combo mutates nothing");
        assert!(
            app.status.contains("No variant with Axis 1: Value 3"),
            "{}",
            app.status
        );

        // Duplicate now materializes Value 3 and selects it.
        app.duplicate_selection_variant(cx);
        assert_eq!(app.history.undo_depth(), depth + 1);
        depth += 1;
        assert_eq!(app.doc.components[0].variants.len(), 3);
        let third_variant = app
            .doc
            .find(frame)
            .unwrap()
            .instance
            .as_ref()
            .unwrap()
            .variant;
        assert_eq!(app.variant_label(comp, third_variant), "Axis 1: Value 3");

        // Remove this variant: instance reassigns to the
        // earliest remaining (Value 1), one undo; undo/redo
        // restore/remove it exactly.
        app.remove_selection_variant(cx);
        assert_eq!(
            app.history.undo_depth(),
            depth + 1,
            "one undo: {}",
            app.status
        );
        depth += 1;
        assert_eq!(app.doc.components[0].variants.len(), 2);
        assert_eq!(
            app.doc
                .find(frame)
                .unwrap()
                .instance
                .as_ref()
                .unwrap()
                .variant,
            first_variant,
            "reassigned to earliest remaining"
        );
        assert!(app.status.contains("removed"), "{}", app.status);
        assert!(
            app.status.contains("1 instance(s) reassigned"),
            "{}",
            app.status
        );
        app.undo(cx);
        assert_eq!(
            app.doc.components[0].variants.len(),
            3,
            "undo restores variant"
        );
        assert_eq!(
            app.doc
                .find(frame)
                .unwrap()
                .instance
                .as_ref()
                .unwrap()
                .variant,
            third_variant
        );
        app.redo(cx);
        assert_eq!(
            app.doc.components[0].variants.len(),
            2,
            "redo removes again"
        );
        assert_eq!(app.history.undo_depth(), depth);

        // Remove down to one variant, then the last is refused.
        app.selection = vec![frame];
        app.remove_selection_variant(cx);
        assert_eq!(app.doc.components[0].variants.len(), 1);
        assert_eq!(
            app.doc
                .find(frame)
                .unwrap()
                .instance
                .as_ref()
                .unwrap()
                .variant,
            second_variant
        );
        assert_eq!(
            app.doc.components[0].default_variant, second_variant,
            "earliest remaining became default"
        );
        let depth = app.history.undo_depth();
        let before = app.doc.clone();
        app.remove_selection_variant(cx);
        assert_eq!(app.history.undo_depth(), depth, "last variant: no history");
        assert_eq!(app.doc, before);
        assert!(
            app.status.contains("Cannot remove the only variant"),
            "{}",
            app.status
        );
    });
}

#[gpui::test]
fn variant_switch_dropped_override_status_ui(cx: &mut TestAppContext) {
    // §7.5 at the app boundary: switching to a variant whose
    // tree no longer carries the override target drops the
    // override and surfaces the count in the status line.
    let (doc, frame, _label) = component_doc();
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, _window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        let comp = app.doc.components[0].id;
        let first_variant = app.doc.components[0].default_variant;
        app.add_axis_selection(cx);
        app.duplicate_selection_variant(cx);
        let second_variant = app
            .doc
            .find(frame)
            .unwrap()
            .instance
            .as_ref()
            .unwrap()
            .variant;
        assert_ne!(second_variant, first_variant);

        // Back on Value 1 with a text override; delete the
        // label from the Value 2 master tree directly (the
        // master-edit op), so the override cannot resolve
        // there.
        app.switch_selection_variant(first_variant, cx);
        let label_cache = app.doc.find(frame).unwrap().children[0].id;
        app.select_cache_node(label_cache, cx);
        assert!(app.apply_cache_override(OverrideValue::Text("Save".into()), "Text"));
        app.selection = vec![frame];
        let second_label = app.doc.components[0]
            .variants
            .iter()
            .find(|v| v.id == second_variant)
            .unwrap()
            .root
            .children[0]
            .id;
        assert_eq!(
            app.doc
                .master_delete_nodes(comp, second_variant, &[second_label]),
            MasterEditOutcome::Changed { pruned: 0 },
            "instance is on Value 1: its override is not pruned yet"
        );

        let depth = app.history.undo_depth();
        app.switch_selection_variant(second_variant, cx);
        assert_eq!(app.history.undo_depth(), depth + 1, "one undo");
        assert!(
            app.status.contains("1 override(s) dropped"),
            "{}",
            app.status
        );
        let inst = app.doc.find(frame).unwrap().instance.as_ref().unwrap();
        assert_eq!(inst.variant, second_variant);
        assert!(inst.overrides.is_empty(), "override dropped on switch");
        assert!(
            app.doc.find(frame).unwrap().children.is_empty(),
            "Value 2 cache has no label"
        );
        app.undo(cx);
        assert_eq!(
            app.doc
                .find(frame)
                .unwrap()
                .instance
                .as_ref()
                .unwrap()
                .variant,
            first_variant,
            "undo restores the pre-switch variant"
        );
        assert_eq!(app.doc.find(frame).unwrap().children[0].text, "Save");
    });
}

#[gpui::test]
fn variant_list_window_bounded_paged_and_reset_on_selection(cx: &mut TestAppContext) {
    // PR33 bounded rendering: the direct variant list builds
    // one page window however many variants exist, Prev/Next
    // move that window, and leaving the instance resets the
    // page so it never resurrects for another selection.
    use crate::panels::properties::VARIANT_PAGE_SIZE;
    let (doc, frame, _label) = component_doc();
    let (app, cx) = cx.add_window_view(|_window, cx| CraftApp::with_document(cx, doc, "test"));
    app.update_in(cx, |app, _window, cx| {
        reset_viewport(app);
        app.selection = vec![frame];
        app.create_component_selection(cx);
        let comp = app.doc.components[0].id;
        let first_variant = app.doc.components[0].default_variant;
        app.add_axis_selection(cx);
        app.duplicate_selection_variant(cx);
        // Grow to 27 variants through the doc ops directly.
        for n in 3..=27 {
            assert_eq!(
                app.doc
                    .add_axis_value(comp, "Axis 1", &format!("Value {n}")),
                AddAxisValueOutcome::Added
            );
            assert!(matches!(
                app.doc.duplicate_variant(
                    comp,
                    first_variant,
                    &[("Axis 1".to_string(), format!("Value {n}"))],
                ),
                DuplicateVariantOutcome::Duplicated { .. }
            ));
        }
        assert_eq!(app.doc.components[0].variants.len(), 27);
        app.selection = vec![frame];
        let current = app
            .doc
            .find(frame)
            .unwrap()
            .instance
            .as_ref()
            .unwrap()
            .variant;

        let window = app.variant_list_window(frame, comp, current);
        assert_eq!(
            (
                window.total,
                window.rows.len(),
                window.page,
                window.has_more
            ),
            (27, VARIANT_PAGE_SIZE, 0, true)
        );
        assert!(window.rows.iter().any(|row| row.is_current));
        assert!(window.rows.iter().any(|row| row.is_default));

        app.step_variant_page(frame, comp, true, window.page, cx);
        let window = app.variant_list_window(frame, comp, current);
        assert_eq!(
            (
                window.total,
                window.rows.len(),
                window.page,
                window.has_more
            ),
            (27, 7, 1, false)
        );

        // Rendering Properties with the deep page keeps it
        // (same owner/component), switching variant keeps it
        // too, but deselecting resets it.
        let _ = app.render_properties(cx);
        assert_eq!(app.variant_list_window(frame, comp, current).page, 1);
        app.selection = Vec::new();
        let _ = app.render_properties(cx);
        app.selection = vec![frame];
        let _ = app.render_properties(cx);
        assert_eq!(
            app.variant_list_window(frame, comp, current).page,
            0,
            "page reset after leaving the instance"
        );

        // Axis selectors page instead of dropping axes past
        // the limit (Sol PR33 P2): 9 axes -> page 2 holds the
        // ninth axis with its Add-value control, and a deep
        // raw index clamps to that last page.
        assert_eq!(app.axis_page_window(9), (0, 0, 8, true));
        app.step_axis_page(true, 0, cx);
        assert_eq!(app.axis_page_window(9), (1, 8, 9, false));
        app.axis_page_idx = 99;
        assert_eq!(app.axis_page_window(9), (1, 8, 9, false));
        assert_eq!(app.axis_page_window(0), (0, 0, 0, false));

        // Delimiter collision (Sol PR33 turn 2 P2): two sparse
        // combos whose joined labels would be identical keep
        // distinct structured pairs in the direct list.
        app.doc.components[0].variants[0].props = vec![
            ("A".to_string(), "x, B: y".to_string()),
            ("B".to_string(), "z".to_string()),
        ];
        app.doc.components[0].variants[1].props = vec![
            ("A".to_string(), "x".to_string()),
            ("B".to_string(), "y, B: z".to_string()),
        ];
        let window = app.variant_list_window(frame, comp, current);
        assert_ne!(window.rows[0].pairs, window.rows[1].pairs);
        assert_eq!(window.rows[0].pairs[0].1, "x, B: y");
        assert_eq!(window.rows[1].pairs[1].1, "y, B: z");

        // Reverse stored order (Sol PR33 turn 3 P2): rows
        // render in axis declaration order with name/value
        // as separate elements, so these stay distinct.
        app.doc.components[0].axes = vec![
            figcraft_doc::VariantAxis {
                name: "A".to_string(),
                values: vec!["x: y".to_string(), "x: z".to_string()],
            },
            figcraft_doc::VariantAxis {
                name: "A: x".to_string(),
                values: vec!["z".to_string(), "y".to_string()],
            },
        ];
        app.doc.components[0].variants[0].props = vec![
            ("A".to_string(), "x: y".to_string()),
            ("A: x".to_string(), "z".to_string()),
        ];
        app.doc.components[0].variants[1].props = vec![
            ("A: x".to_string(), "y".to_string()),
            ("A".to_string(), "x: z".to_string()),
        ];
        let window = app.variant_list_window(frame, comp, current);
        assert_eq!(window.rows[0].pairs[0].0, "A");
        assert_eq!(window.rows[1].pairs[0].0, "A");
        assert_ne!(window.rows[0].pairs, window.rows[1].pairs);

        // Value selectors page (Sol PR33 turn 4 P2): the
        // 21st value is reachable, per-axis pages are
        // independent, deep raw pages clamp.
        assert_eq!(app.value_page_window("A", 21), (0, 0, 20, true));
        app.step_value_page("A".to_string(), true, 0, cx);
        assert_eq!(app.value_page_window("A", 21), (1, 20, 21, false));
        assert_eq!(app.value_page_window("B", 21), (0, 0, 20, true));
        app.axis_value_pages.push(("B".to_string(), 99));
        assert_eq!(app.value_page_window("B", 21), (1, 20, 21, false));
        assert_eq!(app.value_page_window("A", 0), (0, 0, 0, false));
    });
}
