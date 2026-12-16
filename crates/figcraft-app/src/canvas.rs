#[allow(unused_imports)]
use crate::*;
use gpui::TestSupportExt;

#[derive(Clone)]
pub(crate) struct PaintItem {
    pub(crate) id: u64,
    pub(crate) kind: NodeKind,
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) w: f32,
    pub(crate) h: f32,
    pub(crate) fill: Rgba,
    /// Inherited clip from ancestor frames, in world coords.
    /// `None` = unclipped. Applied via GPUI `with_content_mask`.
    pub(crate) clip: Option<Rect>,
    /// True when ancestor clips intersect to nothing: paint nothing
    /// (selection outline is still drawn so the node stays selectable).
    pub(crate) clipped_out: bool,
    /// Instance frame: distinct outline tint (§13).
    pub(crate) is_instance: bool,
}

#[derive(Clone)]
pub(crate) struct PaintData {
    pub(crate) items: Vec<PaintItem>,
    pub(crate) selection: Vec<u64>,
    pub(crate) pan: (f32, f32),
    pub(crate) zoom: f32,
    pub(crate) preview: Option<(NodeKind, (f32, f32, f32, f32))>,
    pub(crate) marquee: Option<(f32, f32, f32, f32)>,
    pub(crate) guides: Vec<SnapGuide>,
    /// Managed-drag ghost rect (world) + insertion indicator line
    /// (vertical?, pos, start, end) in world coords (RFC §9).
    pub(crate) ghost: Option<Rect>,
    pub(crate) insertion: Option<(bool, f32, f32, f32)>,
}

// ---------------------------------------------------------------------------
// App state
// ---------------------------------------------------------------------------

impl CraftApp {
    pub(crate) fn canvas_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.flush_active_field();
        let root = self.focus_handle.clone();
        window.focus(&root, cx);

        let (sx, sy) = pt(ev.position);
        let (wx, wy) = self.screen_to_world(sx, sy);

        if let Some(session) = &self.text_edit {
            let inside = self
                .doc
                .find(session.id)
                .map(|n| wx >= n.x && wx <= n.right() && wy >= n.y && wy <= n.bottom())
                .unwrap_or(false);
            if inside {
                // Click inside editor: place cursor from actual text
                // layout (Shift extends selection), drag selects.
                let (ox, oy, _, _) = self.canvas_rect.get();
                self.text_click_at(window, sx - ox, sy - oy, ev.modifiers.shift, cx);
                self.drag = Drag::TextSelect;
                cx.notify();
                return;
            }
            // Click outside commits, then handle click. A refused
            // commit (caps) keeps the session open and swallows
            // the click: selection/document/history stay untouched.
            if !self.commit_text_edit(cx) {
                cx.notify();
                return;
            }
        }
        // Flush/commit may have changed intent; hit-test resolved rects.
        self.relayout(cx);

        if self.space_held {
            self.drag = Drag::Pan { last: (sx, sy) };
            cx.notify();
            return;
        }

        if self.in_master() {
            self.master_canvas_mouse_down(ev, window, cx);
            return;
        }

        match self.tool {
            Tool::Select => {
                // Instance double-click takes precedence over
                // resize capture (Sol PR32): the first click
                // selects the instance, so a cache child entirely
                // inside the selected instance's handle zone (e.g.
                // 2px inside the top-left corner at 100% zoom)
                // would otherwise have its second click swallowed
                // by the handle and could never enter instance
                // context. The same applies to the instance's own
                // frame/padding in that zone (raw hit is the
                // selected instance itself, no cache owner): its
                // second click must reach master-edit below.
                // Single clicks in the handle zone still resize.
                // The exception is ONLY for the selected instance
                // itself or cache it owns: a neighboring
                // instance's cache overlapping a plain node's
                // handle tolerance must not steal its resize, and
                // a plain node's own double-click still resizes.
                let raw_hit = self.doc.hit_test(wx, wy);
                // Shift takes precedence over every double-click
                // entry (Sol PR32): a Shift-double-click is two
                // authored toggles, never cache entry / inline
                // editing / master-edit / plain-text editing
                // discarding the multi-selection on click two.
                let cache_double_click = !ev.modifiers.shift
                    && ev.click_count >= 2
                    && self.selection.len() == 1
                    && raw_hit.is_some_and(|hit| {
                        self.doc.outermost_instance_ancestor(hit) == Some(self.selection[0])
                            || (hit == self.selection[0] && self.doc.is_instance(hit))
                    });
                // Shift-click on a node also takes precedence
                // over resize capture (Sol PR32): with the
                // instance already selected, both presses of a
                // Shift-double-click on its cache child inside
                // the handle zone must toggle the owner off and
                // back on, not capture the handle twice. A
                // Shift-click that hits no node (handle
                // tolerance outside every node) still resizes,
                // as does any plain single click.
                let shift_toggle = ev.modifiers.shift && raw_hit.is_some();
                // Resize handle next (single selection only).
                // Cache nodes have no resize handles (§9: geometry is
                // master intent).
                let handle_hit = if !cache_double_click
                    && !shift_toggle
                    && self.selection.len() == 1
                    && !self.doc.is_cache_descendant(self.selection[0])
                {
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
                        orig_offset: self.doc.find(id).and_then(|n| n.offset),
                        orig_sizing: self.doc.find(id).map(|n| n.sizing).unwrap_or_default(),
                        start_world: (wx, wy),
                        valid: true,
                        id,
                        snapshot: self.doc.clone(),
                    };
                    cx.notify();
                    return;
                }

                if let Some(raw_hit) = raw_hit {
                    // RFC 0002 §9: first click on cache selects the
                    // instance; double-click enters instance context
                    // and selects the cache node for override editing
                    // (double-click cache text edits it via override).
                    // Double-click on the instance frame itself (its
                    // border/padding, §13) enters master-edit.
                    let owner = self.doc.outermost_instance_ancestor(raw_hit);
                    if ev.click_count >= 2 && !ev.modifiers.shift {
                        if owner.is_some() {
                            // Borrowed kind/instance only (Sol
                            // PR32): cloning the hit node would
                            // deep-copy its whole cache subtree
                            // just to pick editor vs selection.
                            let hit = self
                                .doc
                                .find(raw_hit)
                                .map(|node| (node.kind, node.instance.is_some()));
                            if let Some((kind, is_instance)) = hit {
                                if kind == NodeKind::Text && !is_instance {
                                    // No document snapshot clone
                                    // (Sol PR32): the override
                                    // session captures only the
                                    // override identity and text.
                                    self.begin_cache_text_edit(raw_hit, cx);
                                    let (ox, oy, _, _) = self.canvas_rect.get();
                                    self.text_click_at(window, sx - ox, sy - oy, false, cx);
                                    self.drag = Drag::TextSelect;
                                } else {
                                    self.selection = vec![raw_hit];
                                    self.drag = Drag::None;
                                    self.status = if is_instance {
                                        "Nested instance — double-click its children to override, or Edit master from Properties"
                                            .to_string()
                                    } else {
                                        "Inside instance — edit Properties fields to set overrides"
                                            .to_string()
                                    };
                                }
                                cx.notify();
                                return;
                            }
                        }
                        if self.doc.is_instance(raw_hit) {
                            // Borrowed scalars only: cloning the
                            // InstanceRef would copy every stored
                            // override just to enter master-edit.
                            if let Some((component, variant)) = self
                                .doc
                                .find(raw_hit)
                                .and_then(|n| n.instance.as_ref())
                                .map(|inst| (inst.component, inst.variant))
                            {
                                self.selection = vec![raw_hit];
                                self.enter_master(component, variant, cx);
                                return;
                            }
                        }
                    }
                    // Already inside this instance's context: a plain
                    // click selects the cache node directly (and the
                    // drag guard below rejects moving it, §9).
                    let in_context = owner.is_some()
                        && self.selection.len() == 1
                        && self.doc.outermost_instance_ancestor(self.selection[0]) == owner;
                    let hit = if in_context {
                        raw_hit
                    } else {
                        owner.unwrap_or(raw_hit)
                    };
                    if ev.click_count >= 2
                        && !ev.modifiers.shift
                        && hit == raw_hit
                        && owner.is_none()
                        && self.doc.find(hit).map(|n| n.kind) == Some(NodeKind::Text)
                    {
                        let snapshot = self.doc.clone();
                        self.begin_text_edit(hit, false, snapshot, cx);
                        // Cursor lands where the user double-clicked.
                        let (ox, oy, _, _) = self.canvas_rect.get();
                        self.text_click_at(window, sx - ox, sy - oy, false, cx);
                        self.drag = Drag::TextSelect;
                        return;
                    }
                    if ev.modifiers.shift {
                        // Multi-selection is authored-only (Sol
                        // PR32 P2, same invariant as Layers):
                        // normalize the existing selection and
                        // toggle the authored identity, never a
                        // cache descendant.
                        self.normalize_selection_to_authored();
                        let toggle = owner.unwrap_or(raw_hit);
                        if self.selection.contains(&toggle) {
                            self.selection.retain(|&i| i != toggle);
                        } else {
                            self.selection.push(toggle);
                        }
                    } else if !self.selection.contains(&hit) {
                        self.selection = vec![hit];
                    }
                    let roots = self.top_level_selection();
                    let managed: Vec<u64> = roots
                        .iter()
                        .copied()
                        .filter(|&id| self.doc.is_managed(id))
                        .collect();
                    if roots.iter().any(|&id| self.doc.is_cache_descendant(id)) {
                        // §9: cache nodes cannot move/reorder; the
                        // selection stays for override editing.
                        self.status =
                            "Inside a component instance: position is master intent (override via Properties, or detach)"
                                .to_string();
                        self.drag = Drag::None;
                    } else if managed.len() == 1 && roots.len() == 1 {
                        let id = managed[0];
                        let parent = self.doc.parent_id(id).unwrap();
                        let n = self.doc.find(id).unwrap();
                        self.drag = Drag::Reorder {
                            id,
                            parent,
                            start_world: (wx, wy),
                            orig: (n.x, n.y, n.w, n.h),
                            cur: (wx, wy),
                            snapshot: self.doc.clone(),
                        };
                    } else if !managed.is_empty() {
                        // Multi-selection drag containing managed
                        // children: rejected as a whole (RFC §9).
                        self.status =
                            "Drag rejected: multi-selection contains a managed child".to_string();
                        self.drag = Drag::None;
                    } else {
                        let orig_bbox = self.selection_bbox().unwrap_or((wx, wy, 0.0, 0.0));
                        self.drag = Drag::Move {
                            start_world: (wx, wy),
                            orig_bbox,
                            snapshot: self.doc.clone(),
                            valid: true,
                        };
                    }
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
                    snapshot: self.doc.clone(),
                };
            }
        }
        cx.notify();
    }

    /// Hit-test the master preview: deepest node at the point,
    /// resolved to its authored ancestor (cache nodes inside nested
    /// instances select the nested instance). Frame clipping is
    /// respected like canvas hit-testing.
    pub(crate) fn master_hit(&self, preview: &Node, wx: f32, wy: f32) -> Option<u64> {
        fn walk(
            node: &Node,
            authored: Option<u64>,
            clip: Option<Rect>,
            wx: f32,
            wy: f32,
        ) -> Option<u64> {
            if let Some((cx0, cy0, cw, ch)) = clip {
                if wx < cx0 || wx > cx0 + cw || wy < cy0 || wy > cy0 + ch {
                    return None;
                }
            }
            let authored = if node.id != 0 {
                Some(node.id)
            } else {
                authored
            };
            if node.kind == NodeKind::Frame {
                let child_clip = combine_clip(clip, (node.x, node.y, node.w, node.h));
                if child_clip.is_some() || clip.is_none() && node.children.is_empty() {
                    for child in node.children.iter().rev() {
                        if let Some(hit) = walk(child, authored, child_clip, wx, wy) {
                            return Some(hit);
                        }
                    }
                }
            }
            if node.contains(wx, wy) {
                return authored;
            }
            None
        }
        walk(preview, None, None, wx, wy)
    }

    /// Master-edit canvas mouse-down: select authored nodes, drag
    /// freeform nodes, resize via handles, create children with
    /// shape tools, double-click nested instance to edit it or text
    /// to edit its content in Properties.
    pub(crate) fn master_canvas_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (sx, sy) = pt(ev.position);
        let (wx, wy) = self.screen_to_world(sx, sy);
        let Some((component, variant)) = self.master_target() else {
            return;
        };
        let Some(preview) = self.master_preview(cx) else {
            self.status = "Master preview unavailable (document invalid)".to_string();
            cx.notify();
            return;
        };
        match self.tool {
            Tool::Select => {
                let hit = self.master_hit(&preview.root, wx, wy);
                // Resize handle first (single selection only),
                // except Shift-click on a node toggles it
                // (Sol PR32, same precedence as the canvas):
                // both presses of a Shift-double-click inside
                // the handle zone toggle, never capture resize.
                if self.master_selection.len() == 1 && !(ev.modifiers.shift && hit.is_some()) {
                    let sel = self.master_selection[0];
                    fn find(node: &Node, id: u64) -> Option<Rect> {
                        if node.id == id {
                            return Some((node.x, node.y, node.w, node.h));
                        }
                        node.children.iter().find_map(|c| find(c, id))
                    }
                    if let Some(rect) = find(&preview.root, sel) {
                        let probe = Node::new(
                            sel,
                            NodeKind::Frame,
                            String::new(),
                            rect.0,
                            rect.1,
                            rect.2,
                            rect.3,
                        );
                        let tol = 6.0 / self.zoom;
                        if let Some(handle) = hit_handle(&probe, wx, wy, tol) {
                            let authored = self.doc.master_node(component, variant, sel);
                            self.drag = Drag::MasterResize {
                                handle,
                                orig: rect,
                                orig_offset: authored.as_ref().and_then(|n| n.offset),
                                orig_sizing: authored.map(|n| n.sizing).unwrap_or_default(),
                                start_world: (wx, wy),
                                id: sel,
                                snapshot: self.doc.clone(),
                            };
                            cx.notify();
                            return;
                        }
                    }
                }
                if let Some(hit) = hit {
                    // Shift-double-click is two toggles (Sol
                    // PR32), never nested-master entry or text
                    // field activation discarding the selection.
                    if ev.click_count >= 2 && !ev.modifiers.shift {
                        // Borrowed kind/instance scalars only:
                        // master_node() would deep-clone the
                        // authored subtree (and instance.clone()
                        // every stored override) to decide this.
                        let authored = self.doc.master_node_ref(component, variant, hit).map(|n| {
                            (
                                n.kind,
                                n.instance
                                    .as_ref()
                                    .map(|inst| (inst.component, inst.variant)),
                            )
                        });
                        if let Some((_, Some((component, variant)))) = authored {
                            self.master_selection = vec![hit];
                            self.enter_master(component, variant, cx);
                            return;
                        }
                        if authored.map(|(kind, _)| kind) == Some(NodeKind::Text) {
                            self.master_selection = vec![hit];
                            self.activate_field(FieldId::Text, window, cx);
                            return;
                        }
                    }
                    if ev.modifiers.shift {
                        if self.master_selection.contains(&hit) {
                            self.master_selection.retain(|&i| i != hit);
                        } else {
                            self.master_selection.push(hit);
                        }
                    } else if !self.master_selection.contains(&hit) {
                        self.master_selection = vec![hit];
                    }
                    // Drag-move freeform non-root selection as a unit;
                    // managed/root selections only select.
                    let mut movable: Vec<(u64, DocPoint)> = Vec::new();
                    let mut blocked = false;
                    for &id in &self.master_top_level_selection() {
                        if Some(id) == self.master_root_id() {
                            blocked = true;
                            continue;
                        }
                        match self
                            .doc
                            .master_node(component, variant, id)
                            .and_then(|n| n.offset)
                        {
                            Some(offset) => movable.push((id, offset)),
                            None => blocked = true,
                        }
                    }
                    if !movable.is_empty()
                        && movable.len() == self.master_top_level_selection().len()
                    {
                        self.drag = Drag::MasterMove {
                            ids: movable,
                            start_world: (wx, wy),
                            snapshot: self.doc.clone(),
                        };
                    } else {
                        if blocked && self.master_selection.len() == 1 {
                            self.status = if Some(hit) == self.master_root_id() {
                                "Master root: drag handles to resize, children to move".to_string()
                            } else {
                                "Position managed by master auto-layout (reorder via Layers)"
                                    .to_string()
                            };
                        }
                        self.drag = Drag::None;
                    }
                } else {
                    if !ev.modifiers.shift {
                        self.master_selection.clear();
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
                    snapshot: self.doc.clone(),
                };
            }
        }
        cx.notify();
    }

    pub(crate) fn canvas_mouse_down_middle(
        &mut self,
        ev: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (sx, sy) = pt(ev.position);
        self.drag = Drag::Pan { last: (sx, sy) };
        cx.notify();
    }
    pub(crate) fn canvas_mouse_move(
        &mut self,
        ev: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (sx, sy) = pt(ev.position);
        let (wx, wy) = self.screen_to_world(sx, sy);
        if matches!(self.drag, Drag::TextSelect) {
            // Drag-select: anchor fixed, cursor follows pointer
            // (clamped to nearest line/offset outside the text).
            let (ox, oy, _, _) = self.canvas_rect.get();
            self.text_click_at(window, sx - ox, sy - oy, true, cx);
            return;
        }
        let top_ids = self.top_level_selection();
        let managed_drag = matches!(self.drag, Drag::Reorder { .. })
            || match &self.drag {
                Drag::Resize { id, .. } => self.doc.is_managed(*id),
                _ => false,
            };
        // Managed children are never snap-moved (RFC §9); resolved
        // rects remain snap targets for free nodes via snap_targets.
        let snap_on = self.snap_enabled && !ev.modifiers.alt && !managed_drag;
        let snap_targets = if snap_on {
            self.snap_targets()
        } else {
            Vec::new()
        };
        let snap_threshold = 6.0 / self.zoom;
        let cur_bbox = self.selection_bbox();
        let master_target = self.master_target();
        let master_root = self.master_root_id();
        let mut new_guides: Vec<SnapGuide> = Vec::new();
        match &mut self.drag {
            Drag::None | Drag::TextSelect => return,
            Drag::Pan { last } => {
                self.pan.0 += sx - last.0;
                self.pan.1 += sy - last.1;
                *last = (sx, sy);
            }
            Drag::Create { cur, .. } => {
                *cur = (wx, wy);
            }
            Drag::Reorder { cur, .. } => {
                *cur = (wx, wy);
            }
            Drag::Move {
                start_world,
                orig_bbox,
                valid,
                ..
            } => {
                // Proposed bbox from drag start (not incremental), so
                // snapping cannot oscillate between nearby targets.
                let proposed = (
                    orig_bbox.0 + (wx - start_world.0),
                    orig_bbox.1 + (wy - start_world.1),
                    orig_bbox.2,
                    orig_bbox.3,
                );
                let (mut corr_x, mut corr_y) = (0.0, 0.0);
                // Zero displacement is a click, not a drag: snapping
                // the untouched bbox to a nearby target would move
                // the node on mouse-up (the final synthesized move
                // runs at the release point) with no pointer motion.
                if snap_on && (wx != start_world.0 || wy != start_world.1) {
                    let (dx, dy, guides) = snap_move(proposed, &snap_targets, snap_threshold);
                    corr_x = dx;
                    corr_y = dy;
                    new_guides = guides;
                }
                if let Some(cur) = cur_bbox {
                    let mx = proposed.0 + corr_x - cur.0;
                    let my = proposed.1 + corr_y - cur.1;
                    // Atomic batch preview (Astra P2-02): partial
                    // rejection never distorts relative geometry.
                    let deltas: std::collections::HashMap<u64, (f32, f32)> =
                        top_ids.iter().map(|&id| (id, (mx, my))).collect();
                    *valid = (mx == 0.0 && my == 0.0) || self.doc.move_nodes(&deltas);
                    self.relayout(cx);
                }
            }
            Drag::Resize {
                handle,
                orig,
                orig_offset,
                orig_sizing,
                start_world,
                valid,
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
                // Zero displacement is a handle click, not a resize:
                // snapping the untouched edge to a neighbor within
                // the threshold would resize on mouse-up with no
                // pointer motion (Sol PR32 neighbor-cache test).
                if snap_on && (dx != 0.0 || dy != 0.0) {
                    // Snap only the moving edge(s) to target lines.
                    let (ml2, mt2, mr2, mb2) = (ml, mt, mr, mb);
                    let probe = (
                        if ml2 {
                            x
                        } else if mr2 {
                            x + w
                        } else {
                            x
                        },
                        if mt2 {
                            y
                        } else if mb2 {
                            y + h
                        } else {
                            y
                        },
                        0.0,
                        0.0,
                    );
                    let (dx, dy, guides) = snap_move(probe, &snap_targets, snap_threshold);
                    let mut snapped_x = false;
                    let mut snapped_y = false;
                    if ml2 && w - dx >= 1.0 {
                        x += dx;
                        w -= dx;
                        snapped_x = true;
                    } else if mr2 && w + dx >= 1.0 {
                        w += dx;
                        snapped_x = true;
                    }
                    if mt2 && h - dy >= 1.0 {
                        y += dy;
                        h -= dy;
                        snapped_y = true;
                    } else if mb2 && h + dy >= 1.0 {
                        h += dy;
                        snapped_y = true;
                    }
                    // No ghost guides for snaps the min-size clamp ate.
                    new_guides = guides
                        .into_iter()
                        .filter(|g| (g.vertical && snapped_x) || (!g.vertical && snapped_y))
                        .collect();
                }
                let (id, orig_rect, orig_off, orig_sz) = (*id, *orig, *orig_offset, *orig_sizing);
                // Intent translation (RFC §9): Hug/Fill axis ->
                // Fixed at dragged size, siblings reflow. A
                // rejected final target restores the snapshot on
                // mouse-up (Astra P2-01).
                *valid = self
                    .doc
                    .resize_node(id, orig_rect, (x, y, w, h), orig_off, orig_sz);
                if *valid {
                    self.relayout(cx);
                }
            }
            Drag::MasterMove {
                ids, start_world, ..
            } => {
                if let Some((component, variant)) = master_target {
                    let (dx, dy) = (wx - start_world.0, wy - start_world.1);
                    for (id, orig_offset) in ids.clone() {
                        self.doc.master_move_node_to(
                            component,
                            variant,
                            id,
                            DocPoint {
                                x: orig_offset.x + dx,
                                y: orig_offset.y + dy,
                            },
                        );
                    }
                }
            }
            Drag::MasterResize {
                handle,
                orig,
                orig_offset,
                orig_sizing,
                start_world,
                id,
                snapshot,
                ..
            } => {
                if let Some((component, variant)) = master_target {
                    let (ox, oy, ow, oh) = *orig;
                    let dx = wx - start_world.0;
                    let dy = wy - start_world.1;
                    let (ml, mt, mr, mb) = handle.edges();
                    let (mut x, mut y, mut w, mut h) = (ox, oy, ow, oh);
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
                    // Master root origin is fixed: left/top drags
                    // resize from the origin edge.
                    let is_root = master_root == Some(*id);
                    if is_root {
                        x = 0.0;
                        y = 0.0;
                    }
                    let (id, orig_rect, orig_off, orig_sz) =
                        (*id, *orig, *orig_offset, *orig_sizing);
                    if (x, y, w, h) == orig_rect {
                        // Dragged back to the start (or zero-delta
                        // click): restore the exact pre-gesture
                        // document so no phantom undo step is
                        // recorded for intermediate preview sizes.
                        self.doc = snapshot.clone();
                    } else {
                        self.doc.master_resize_node(
                            component,
                            variant,
                            id,
                            orig_rect,
                            (x, y, w, h),
                            orig_off,
                            orig_sz,
                        );
                    }
                }
            }
            Drag::Marquee { cur, .. } => {
                *cur = (wx, wy);
            }
        }
        self.guides = new_guides;
        cx.notify();
    }
    pub(crate) fn canvas_mouse_up(
        &mut self,
        ev: &MouseUpEvent,
        window: &mut Window,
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
        // Evaluate the release target independently of the last
        // preview (Astra P2-01): synthesize a final move at the
        // mouse-up coordinates for move/resize gestures.
        if matches!(
            self.drag,
            Drag::Move { .. }
                | Drag::Resize { .. }
                | Drag::MasterMove { .. }
                | Drag::MasterResize { .. }
        ) {
            let final_move = MouseMoveEvent {
                position: ev.position,
                pressed_button: Some(MouseButton::Left),
                modifiers: ev.modifiers,
            };
            self.canvas_mouse_move(&final_move, window, cx);
        }
        self.guides.clear();
        let drag = std::mem::replace(&mut self.drag, Drag::None);
        match drag {
            Drag::None | Drag::Pan { .. } | Drag::TextSelect => {}
            Drag::Create {
                kind,
                start,
                cur,
                snapshot,
            } => {
                if let Some((component, variant)) = self.master_target() {
                    let (x, y, mut w, mut h) = normalize(start, cur);
                    if kind == NodeKind::Text && (w < 4.0 || h < 4.0) {
                        w = 320.0;
                        h = 40.0;
                    }
                    if w >= 4.0 && h >= 4.0 {
                        // Parent: deepest authored frame at the drag
                        // start; nested instances reject (structure
                        // is the nested master's).
                        let preview = self.master_preview(cx);
                        let hit = preview
                            .as_ref()
                            .and_then(|p| self.master_hit(&p.root, start.0, start.1));
                        let parent = match hit {
                            None => None,
                            Some(hit_id) => {
                                let authored = self.doc.master_node(component, variant, hit_id);
                                match authored {
                                    Some(n) if n.instance.is_some() => {
                                        self.status =
                                            "Cannot create inside a nested instance (edit its master)"
                                                .to_string();
                                        cx.notify();
                                        return;
                                    }
                                    Some(n) if n.kind == NodeKind::Frame => Some(hit_id),
                                    Some(_) => self.master_parent_id(hit_id),
                                    None => None,
                                }
                            }
                        };
                        let Some(parent) = parent else {
                            self.status = "Create inside the master root frame".to_string();
                            cx.notify();
                            return;
                        };
                        let measurer = self.paint_measurer();
                        let (outcome, created) = self.doc.master_add_child_with(
                            component, variant, parent, kind, x, y, w, h, &measurer,
                        );
                        if outcome.is_changed() {
                            self.history.push_snapshot(snapshot);
                            self.relayout(cx);
                            if let Some(created) = created {
                                self.master_selection = vec![created];
                            }
                            self.status = format!("Created {} in master", kind.label());
                            if kind == NodeKind::Text {
                                self.tool = Tool::Select;
                                self.activate_field(FieldId::Text, window, cx);
                            }
                        } else {
                            self.status =
                                "Create refused in master: component caps or allocator".to_string();
                        }
                    }
                    cx.notify();
                    return;
                }
                let (x, y, mut w, mut h) = normalize(start, cur);
                // Text tool click (no real drag) creates a default-size
                // text node at the click point and starts editing.
                if kind == NodeKind::Text && (w < 4.0 || h < 4.0) {
                    w = 320.0;
                    h = 40.0;
                }
                if w >= 4.0 && h >= 4.0 {
                    // Creating inside an instance is master structure
                    // (RFC 0002 §9): reject instead of falling through
                    // to a root node over the instance.
                    if kind != NodeKind::Frame {
                        if let Some(hit) = self.doc.hit_test(start.0, start.1) {
                            if self.doc.is_instance(hit) || self.doc.is_cache_descendant(hit) {
                                self.status =
                                    "Cannot create inside a component instance".to_string();
                                cx.notify();
                                return;
                            }
                        }
                    }
                    // Parent into the deepest frame containing the
                    // drag start (auto frame: appended at end of
                    // flow, Fixed/Fixed at drawn size, RFC §9).
                    let parent = if kind == NodeKind::Frame {
                        None
                    } else {
                        match self.doc.drop_destination(u64::MAX, start.0, start.1) {
                            DropDestination::Frame(fid) => Some(fid),
                            _ => None,
                        }
                    };
                    // Growth is transactional (Dot PR29 P2): a
                    // refused insert (component caps / allocator)
                    // must not fall back to a root create, record
                    // history, change selection, or report success.
                    // History is pushed only after the node exists
                    // and resolves; `snapshot` is the pre-create
                    // document captured at drag start.
                    let created = match parent {
                        Some(pid) => self.doc.create_child(pid, kind, x, y, w, h),
                        None => match self.doc.create(kind, x, y, w, h) {
                            0 => None,
                            id => Some(id),
                        },
                    };
                    let Some(id) = created else {
                        self.status =
                            "Create refused: component caps or id allocator exhausted".to_string();
                        cx.notify();
                        return;
                    };
                    if !self.relayout(cx) {
                        self.doc = snapshot;
                        cx.notify();
                        return;
                    }
                    if kind != NodeKind::Text {
                        self.history.push_snapshot(snapshot.clone());
                    }
                    self.selection = vec![id];
                    self.status = format!("Created {}", kind.label());
                    if kind == NodeKind::Text {
                        // Editing session owns the undo transaction:
                        // commit pushes the pre-create snapshot once,
                        // cancel removes the node with no history.
                        self.tool = Tool::Select;
                        // Clearing the default text only shrinks
                        // the payload of a just-validated create,
                        // so caps cannot refuse it; if it ever
                        // did, roll the create back rather than
                        // edit over a stale default text.
                        if !self.doc.set_text(id, "") {
                            self.doc = snapshot;
                            self.prune_selection();
                            self.status = "Create refused: component caps exceeded".to_string();
                            cx.notify();
                            return;
                        }
                        self.begin_text_edit(id, true, snapshot, cx);
                    }
                }
            }
            Drag::MasterMove { snapshot, .. } => {
                if !self.relayout(cx) {
                    self.doc = snapshot;
                } else if self.doc != snapshot {
                    self.history.push_snapshot(snapshot);
                    self.status = "Moved in master — instances updated".to_string();
                }
            }
            Drag::MasterResize { snapshot, .. } => {
                if !self.relayout(cx) {
                    self.doc = snapshot;
                } else if self.doc != snapshot {
                    self.history.push_snapshot(snapshot);
                    self.status = "Resized in master — instances updated".to_string();
                }
            }
            Drag::Resize {
                snapshot, valid, ..
            } => {
                if !valid {
                    self.doc = snapshot;
                    self.status = "Resize rejected: out of domain".to_string();
                    cx.notify();
                    return;
                }
                if !self.relayout(cx) {
                    self.doc = snapshot;
                } else if self.doc != snapshot {
                    self.history.push_snapshot(snapshot);
                    self.status = "Resized".to_string();
                }
            }
            Drag::Move {
                snapshot, valid, ..
            } => {
                // Single free node drop: destination resolution
                // (RFC §9) — into an auto frame inserts at pointer
                // index, into freeform/root reparents preserving
                // the visual rect. Multi-node moves stay in place.
                let roots = self.top_level_selection();
                let mut rejected = !valid;
                if roots.len() == 1 && self.doc != snapshot {
                    let id = roots[0];
                    let old_parent = snapshot.parent_id(id);
                    match self.doc.drop_destination(id, wx, wy) {
                        DropDestination::Reject => rejected = true,
                        DropDestination::Frame(fid) if Some(fid) != old_parent => {
                            let is_auto = self
                                .doc
                                .find(fid)
                                .map(|n| n.layout.is_some())
                                .unwrap_or(false);
                            let index = if is_auto {
                                Some(self.doc.flow_insertion_index(fid, id, wx, wy))
                            } else {
                                None
                            };
                            if !self.doc.reparent_node(id, Some(fid), index) {
                                rejected = true;
                            }
                        }
                        DropDestination::Root
                            if old_parent.is_some() && !self.doc.reparent_node(id, None, None) =>
                        {
                            rejected = true;
                        }
                        _ => {}
                    }
                }
                if rejected {
                    self.doc = snapshot;
                    self.status = "Drop rejected: destination out of domain".to_string();
                } else if !self.relayout(cx) {
                    self.doc = snapshot;
                } else if self.doc != snapshot {
                    self.history.push_snapshot(snapshot);
                    self.status = "Moved".to_string();
                }
            }
            Drag::Reorder {
                id,
                parent,
                start_world,
                orig,
                cur,
                snapshot,
            } => {
                let (px, py) = (wx, wy);
                let _ = cur;
                if (px - start_world.0).abs() < 3.0 && (py - start_world.1).abs() < 3.0 {
                    self.status = "Selected".to_string();
                    cx.notify();
                    return;
                }
                let mut rejected = false;
                {
                    match self.doc.drop_destination(id, px, py) {
                        DropDestination::Reject => rejected = true,
                        DropDestination::Frame(fid) if fid == parent => {
                            let index = self.doc.flow_insertion_index(parent, id, px, py);
                            let old_index = self
                                .doc
                                .find(parent)
                                .and_then(|p| p.children.iter().position(|c| c.id == id))
                                .unwrap_or(0);
                            let target = if index > old_index { index + 1 } else { index };
                            self.doc.reparent_node(id, Some(parent), Some(target));
                        }
                        DropDestination::Frame(fid) => {
                            let is_auto = self
                                .doc
                                .find(fid)
                                .map(|n| n.layout.is_some())
                                .unwrap_or(false);
                            if is_auto {
                                let index = self.doc.flow_insertion_index(fid, id, px, py);
                                if !self.doc.reparent_node(id, Some(fid), Some(index)) {
                                    rejected = true;
                                }
                            } else {
                                // Preserve ghost visual rect.
                                let dx = (orig.0 + (px - start_world.0))
                                    - self.doc.find(id).map(|n| n.x).unwrap_or(orig.0);
                                let dy = (orig.1 + (py - start_world.1))
                                    - self.doc.find(id).map(|n| n.y).unwrap_or(orig.1);
                                if let Some(n) = self.doc.find_mut(id) {
                                    fn shift(n: &mut Node, dx: f32, dy: f32) {
                                        n.x += dx;
                                        n.y += dy;
                                        for c in &mut n.children {
                                            shift(c, dx, dy);
                                        }
                                    }
                                    shift(n, dx, dy);
                                }
                                if !self.doc.reparent_node(id, Some(fid), None) {
                                    rejected = true;
                                }
                            }
                        }
                        DropDestination::Root => {
                            let dx = (orig.0 + (px - start_world.0))
                                - self.doc.find(id).map(|n| n.x).unwrap_or(orig.0);
                            let dy = (orig.1 + (py - start_world.1))
                                - self.doc.find(id).map(|n| n.y).unwrap_or(orig.1);
                            if let Some(n) = self.doc.find_mut(id) {
                                fn shift(n: &mut Node, dx: f32, dy: f32) {
                                    n.x += dx;
                                    n.y += dy;
                                    for c in &mut n.children {
                                        shift(c, dx, dy);
                                    }
                                }
                                shift(n, dx, dy);
                            }
                            if !self.doc.reparent_node(id, None, None) {
                                rejected = true;
                            }
                        }
                    }
                }
                if rejected {
                    self.doc = snapshot;
                    self.status = "Drop rejected: destination out of domain".to_string();
                } else if !self.relayout(cx) {
                    self.doc = snapshot;
                } else if self.doc != snapshot {
                    self.history.push_snapshot(snapshot);
                    self.status = "Reordered".to_string();
                } else {
                    self.status = "Reorder unchanged".to_string();
                }
            }
            Drag::Marquee { start, cur } => {
                let (x, y, w, h) = normalize(start, cur);
                if self.in_master() {
                    if w >= 4.0 && h >= 4.0 {
                        if let Some(preview) = self.master_preview(cx) {
                            fn collect(node: &Node, rect: Rect, root: bool, out: &mut Vec<u64>) {
                                if !root
                                    && node.id != 0
                                    && node.x < rect.0 + rect.2
                                    && node.right() > rect.0
                                    && node.y < rect.1 + rect.3
                                    && node.bottom() > rect.1
                                {
                                    out.push(node.id);
                                }
                                for child in &node.children {
                                    collect(child, rect, false, out);
                                }
                            }
                            let mut hits = Vec::new();
                            collect(&preview.root, (x, y, w, h), true, &mut hits);
                            self.master_selection = hits;
                            self.status =
                                format!("Selected {} master nodes", self.master_selection.len());
                        }
                    }
                    cx.notify();
                    return;
                }
                if w >= 4.0 && h >= 4.0 {
                    // §9 mixed-selection normalization: one
                    // traversal carrying the instance owner, cache
                    // hits represented by it, HashSet-deduped in
                    // hit order (Sol PR32 P2).
                    self.selection = self.doc.marquee_selection((x, y, w, h));
                    self.status = format!("Selected {} nodes", self.selection.len());
                }
            }
        }
        cx.notify();
    }
    pub(crate) fn canvas_scroll(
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
    /// Collect paint items depth-first, carrying the inherited clip from
    /// ancestor frames so frame children are clipped to frame bounds.
    pub(crate) fn collect_paint_items(
        nodes: &[Node],
        clip: Option<Rect>,
        clipped_out: bool,
        out: &mut Vec<PaintItem>,
    ) {
        Self::collect_paint_items_marked(nodes, clip, clipped_out, out, &[])
    }

    pub(crate) fn collect_paint_items_marked(
        nodes: &[Node],
        clip: Option<Rect>,
        clipped_out: bool,
        out: &mut Vec<PaintItem>,
        instance_ids: &[u64],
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
                is_instance: n.instance.is_some() || instance_ids.contains(&n.id),
            });
            if n.kind == NodeKind::Frame && !n.children.is_empty() {
                let frame_rect = (n.x, n.y, n.w, n.h);
                if clipped_out {
                    Self::collect_paint_items_marked(&n.children, clip, true, out, instance_ids);
                } else {
                    match combine_clip(clip, frame_rect) {
                        Some(child_clip) => Self::collect_paint_items_marked(
                            &n.children,
                            Some(child_clip),
                            false,
                            out,
                            instance_ids,
                        ),
                        None => Self::collect_paint_items_marked(
                            &n.children,
                            clip,
                            true,
                            out,
                            instance_ids,
                        ),
                    }
                }
            }
        }
    }
    /// Text nodes are real text elements positioned over the canvas,
    /// clipped to ancestor frames via an overflow-hidden wrapper.
    pub(crate) fn collect_text_overlays(
        &self,
        nodes: &[Node],
        clip: Option<Rect>,
        clipped_out: bool,
        out: &mut Vec<Div>,
    ) {
        let zoom = self.zoom;
        for n in nodes {
            if n.kind == NodeKind::Text
                && !clipped_out
                && self.text_edit.as_ref().map(|s| s.id) != Some(n.id)
            {
                let (sx, sy) = self.world_to_screen(n.x, n.y);
                let text_el = div()
                    .w(px((n.w * zoom).max(1.0)))
                    .h(px((n.h * zoom).max(1.0)))
                    .text_size(px((n.font_size * zoom).max(1.0)))
                    .text_color(to_gpui(n.fill))
                    .child(n.text.clone());
                match clip {
                    None => out.push(div().absolute().left(px(sx)).top(px(sy)).child(text_el)),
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
    pub(crate) fn render_canvas(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let zoom = self.zoom;
        let pan = self.pan;

        // Data cloned into the paint closure. In master-edit the
        // canvas shows the solved master preview (root at origin,
        // nested instances expanded and tinted); otherwise the
        // canvas document.
        let master_preview = if self.in_master() {
            self.master_preview(cx)
        } else {
            None
        };
        let mut items: Vec<PaintItem> = Vec::new();
        match &master_preview {
            Some(preview) => {
                Self::collect_paint_items_marked(
                    std::slice::from_ref(&preview.root),
                    None,
                    false,
                    &mut items,
                    &preview.instance_ids,
                );
            }
            None => Self::collect_paint_items(&self.doc.nodes, None, false, &mut items),
        }
        let preview = match &self.drag {
            Drag::Create {
                kind, start, cur, ..
            } => Some((*kind, normalize(*start, *cur))),
            _ => None,
        };
        let marquee = match &self.drag {
            Drag::Marquee { start, cur } => Some(normalize(*start, *cur)),
            _ => None,
        };
        let (ghost, insertion) = match &self.drag {
            Drag::Reorder {
                id,
                parent: _parent,
                start_world,
                orig,
                cur,
                ..
            } => {
                let ghost = Some((
                    orig.0 + (cur.0 - start_world.0),
                    orig.1 + (cur.1 - start_world.1),
                    orig.2,
                    orig.3,
                ));
                let dest_parent = match self.doc.drop_destination(*id, cur.0, cur.1) {
                    DropDestination::Frame(fid)
                        if self
                            .doc
                            .find(fid)
                            .map(|n| n.layout.is_some())
                            .unwrap_or(false) =>
                    {
                        Some(fid)
                    }
                    _ => None,
                };
                let insertion = dest_parent.and_then(|dest_parent| {
                    self.doc.find(dest_parent).and_then(|frame| {
                        let layout = frame.layout?;
                        let horizontal = layout.axis == Axis::Horizontal;
                        let index = self
                            .doc
                            .flow_insertion_index(dest_parent, *id, cur.0, cur.1);
                        let siblings: Vec<&Node> =
                            frame.children.iter().filter(|c| c.id != *id).collect();
                        let pos = if siblings.is_empty() {
                            if horizontal {
                                frame.x
                            } else {
                                frame.y
                            }
                        } else if index == 0 {
                            let c = siblings[0];
                            if horizontal {
                                c.x
                            } else {
                                c.y
                            }
                        } else if index >= siblings.len() {
                            let c = siblings[siblings.len() - 1];
                            if horizontal {
                                c.x + c.w
                            } else {
                                c.y + c.h
                            }
                        } else {
                            let (a, b) = (siblings[index - 1], siblings[index]);
                            if horizontal {
                                (a.x + a.w + b.x) / 2.0
                            } else {
                                (a.y + a.h + b.y) / 2.0
                            }
                        };
                        Some(if horizontal {
                            (true, pos, frame.y, frame.y + frame.h)
                        } else {
                            (false, pos, frame.x, frame.x + frame.w)
                        })
                    })
                });
                (ghost, insertion)
            }
            _ => (None, None),
        };
        let data = PaintData {
            items,
            selection: if self.in_master() {
                self.master_selection.clone()
            } else {
                self.selection.clone()
            },
            pan,
            zoom,
            preview,
            marquee,
            guides: self.guides.clone(),
            ghost,
            insertion,
        };

        // Text nodes are real text elements positioned over the canvas.
        let mut text_overlays: Vec<Div> = Vec::new();
        match &master_preview {
            Some(preview) => {
                self.collect_text_overlays(
                    std::slice::from_ref(&preview.root),
                    None,
                    false,
                    &mut text_overlays,
                );
            }
            None => self.collect_text_overlays(&self.doc.nodes, None, false, &mut text_overlays),
        }

        let rect_cell = self.canvas_rect.clone();
        // Native IME/text-input registration (PR #10): only while a
        // text edit session is active, anchored at the editor rect
        // so the candidate window follows the canvas transform.
        let input_entity = cx.entity();
        let input_focus = self.focus_handle.clone();
        let editor_rect = self.text_editor_rect();
        let canvas_el = gpui::canvas(
            move |bounds, _, _| {
                rect_cell.set((
                    f32p(bounds.origin.x),
                    f32p(bounds.origin.y),
                    f32p(bounds.size.width),
                    f32p(bounds.size.height),
                ));
            },
            move |bounds, _, window, cx| {
                if let Some((sx, sy, w, h)) = editor_rect {
                    let editor_bounds = Bounds::new(
                        point(bounds.origin.x + px(sx), bounds.origin.y + px(sy)),
                        size(px(w.max(40.0)), px(h.max(20.0))),
                    );
                    window.handle_input(
                        &input_focus,
                        gpui::ElementInputHandler::new(editor_bounds, input_entity.clone()),
                        cx,
                    );
                }
                paint_canvas(bounds, &data, window);
            },
        )
        .size_full();

        div()
            .id("canvas")
            .flex_1()
            .relative()
            .overflow_hidden()
            .bg(rgb(if self.in_master() { 0x241f31 } else { BG_APP }))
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
            .children(self.render_text_editor())
            .test_support()
    }
}

// ---------------------------------------------------------------------------
// Canvas painting (GPU quads / paths via GPUI)
// ---------------------------------------------------------------------------

pub(crate) fn paint_canvas(bounds: Bounds<Pixels>, data: &PaintData, window: &mut Window) {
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
                    px(if item.is_instance { 1.5 } else { 1.0 }),
                    rgb(if item.is_instance { 0xa855f7 } else { 0x52525b }),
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
        let node = Node::new(
            item.id,
            item.kind,
            String::new(),
            item.x,
            item.y,
            item.w,
            item.h,
        );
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

    // Managed-drag ghost + insertion indicator (RFC §9).
    if let Some((gx, gy, gw, gh)) = data.ghost {
        let b = Bounds {
            origin: point(px(sx(gx)), px(sy(gy))),
            size: size(px(gw * zoom), px(gh * zoom)),
        };
        window.paint_quad(fill(
            b,
            Rgba {
                r: 0.05,
                g: 0.6,
                b: 1.0,
                a: 0.25,
            },
        ));
        window.paint_quad(quad(
            b,
            px(0.0),
            gpui::transparent_black(),
            px(1.5),
            accent,
            Default::default(),
        ));
    }
    if let Some((vertical, pos, start, end)) = data.insertion {
        let b = if vertical {
            Bounds {
                origin: point(px(sx(pos) - 1.0), px(sy(start))),
                size: size(px(2.0), px((end - start) * zoom)),
            }
        } else {
            Bounds {
                origin: point(px(sx(start)), px(sy(pos) - 1.0)),
                size: size(px((end - start) * zoom), px(2.0)),
            }
        };
        window.paint_quad(fill(b, accent));
    }

    // Smart guides (magenta, 1px) while a move/resize drag snaps.
    let guide_color = rgb(0xff00ff);
    for g in &data.guides {
        let b = if g.vertical {
            Bounds {
                origin: point(px(sx(g.pos) - 0.5), px(sy(g.start))),
                size: size(px(1.0), px((g.end - g.start) * zoom)),
            }
        } else {
            Bounds {
                origin: point(px(sx(g.start)), px(sy(g.pos) - 0.5)),
                size: size(px((g.end - g.start) * zoom), px(1.0)),
            }
        };
        window.paint_quad(fill(b, guide_color));
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------
