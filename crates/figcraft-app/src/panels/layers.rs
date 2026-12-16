#[allow(unused_imports)]
use crate::*;

impl CraftApp {
    /// Cache ids carrying any override (§13 dots), derived in ONE
    /// document traversal carrying owner/path context (Sol PR32
    /// P3) — previously each row re-walked the document from the
    /// root via `cache_override_path`, quadratic in row count.
    /// Path derivation mirrors `Document::cache_override_path`:
    /// segments accumulate only at instance boundaries, the final
    /// segment is the node itself in its boundary family.
    pub(crate) fn overridden_cache_ids(&self) -> HashSet<u64> {
        self.overridden_cache_ids_counted(&mut 0)
    }

    /// [`Self::overridden_cache_ids`] plus the traversal work
    /// it did — nodes examined — so tests can bound a Layers
    /// render against a near-cap cache (Sol PR32) instead of
    /// only checking the dot set.
    ///
    /// Two allocation rules keep that work honest:
    /// - An outermost instance with NO overrides is skipped
    ///   whole: its cache subtree is never entered, so a
    ///   60,000-child instance with zero overrides costs one
    ///   examined node, not 60,000 temporary path vectors
    ///   built to produce an empty dot set. (Dots are owner
    ///   overrides only, so nothing inside can be dotted.)
    /// - For an owner WITH overrides, stored paths are
    ///   borrowed as slices into one membership set — never
    ///   cloned per render — and ONE traversal path buffer is
    ///   pushed/popped across the whole walk instead of
    ///   cloning the prefix for every cache node. The buffer
    ///   holds boundary segments only; a node's own segment
    ///   is pushed for its membership check (and kept as the
    ///   prefix while walking a nested instance's cache),
    ///   then popped, so plain descendants never inherit it.
    pub(crate) fn overridden_cache_ids_counted(&self, work: &mut usize) -> HashSet<u64> {
        struct Ctx<'a, 'p> {
            family: u64,
            paths: &'a HashSet<&'p [OverrideSegment]>,
        }
        fn walk<'p>(
            nodes: &'p [Node],
            ctx: Option<&Ctx<'_, 'p>>,
            path: &mut Vec<OverrideSegment>,
            out: &mut HashSet<u64>,
            work: &mut usize,
        ) {
            for node in nodes {
                *work += 1;
                match (&node.instance, ctx) {
                    // Outermost authored instance: owner of
                    // every override into its cache. No
                    // overrides -> no dots inside; skip the
                    // cache subtree entirely.
                    (Some(inst), None) => {
                        if inst.overrides.is_empty() {
                            continue;
                        }
                        debug_assert!(path.is_empty(), "owner prefix starts empty");
                        let paths: HashSet<&[OverrideSegment]> =
                            inst.overrides.iter().map(|ov| ov.path.as_slice()).collect();
                        let child = Ctx {
                            family: inst.component,
                            paths: &paths,
                        };
                        walk(&node.children, Some(&child), path, out, work);
                    }
                    // Nested instance boundary inside an
                    // overridden owner's cache: the node itself
                    // is checked under the current family, then
                    // its segment stays on the shared buffer as
                    // the prefix for its cache, whose family
                    // becomes the nested component.
                    (Some(inst), Some(c)) => {
                        path.push(OverrideSegment {
                            key: node.key,
                            component: c.family,
                        });
                        if c.paths.contains(path.as_slice()) {
                            out.insert(node.id);
                        }
                        let child = Ctx {
                            family: inst.component,
                            paths: c.paths,
                        };
                        walk(&node.children, Some(&child), path, out, work);
                        path.pop();
                    }
                    // Plain node: checked under the current
                    // family when inside a cache, but its
                    // segment is not a boundary, so it is
                    // popped before walking its children.
                    (None, _) => {
                        if let Some(c) = ctx {
                            path.push(OverrideSegment {
                                key: node.key,
                                component: c.family,
                            });
                            if c.paths.contains(path.as_slice()) {
                                out.insert(node.id);
                            }
                            path.pop();
                        }
                        walk(&node.children, ctx, path, out, work);
                    }
                }
            }
        }
        let mut out = HashSet::new();
        if !self.in_master() {
            walk(&self.doc.nodes, None, &mut Vec::new(), &mut out, work);
        }
        out
    }

    pub(crate) fn layer_rows(
        &self,
        nodes: &[Node],
        depth: usize,
        overridden_ids: &HashSet<u64>,
        cx: &mut Context<Self>,
    ) -> Vec<Stateful<Div>> {
        let mut rows = Vec::new();
        for node in nodes {
            let id = node.id;
            let selected = if self.in_master() {
                self.master_selection.contains(&id)
            } else {
                self.selection.contains(&id)
            };
            // §13 override dot, from the one-traversal set.
            let overridden = overridden_ids.contains(&id);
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
                .hover(|this| this.bg(if selected { rgb(ACCENT) } else { rgb(0x2e2e32) }))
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
                        .child(if node.instance.is_some() {
                            "◈".to_string()
                        } else {
                            node.kind.icon().to_string()
                        }),
                )
                .child(
                    div()
                        .flex_1()
                        .text_sm()
                        .text_color(rgb(TEXT))
                        .truncate()
                        .child(node.name.clone()),
                )
                .children(overridden.then(|| {
                    div()
                        .w(px(7.0))
                        .h(px(7.0))
                        .rounded_md()
                        .bg(rgb(0xa855f7))
                        .flex_shrink_0()
                }))
                .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                    this.layer_row_click(id, ev.modifiers().shift, ev.click_count(), window, cx);
                }));
            rows.push(row);
            rows.extend(self.layer_rows(&node.children, depth + 1, overridden_ids, cx));
        }
        rows
    }

    /// Layers row click (extracted from the row closure so UI
    /// tests drive the exact handler): plain click selects the
    /// authored identity, double-click cache enters instance
    /// context, Shift-click toggles in a normalized multi-selection.
    pub(crate) fn layer_row_click(
        &mut self,
        id: u64,
        shift: bool,
        click_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Finish any inline edit against its captured node, then
        // commit/revert any Properties edit, before the selection
        // (their target) changes underneath them (Sol PR32 P2).
        if !self.finish_inline_edit(cx) {
            return;
        }
        self.flush_active_field();
        if self.in_master() {
            if shift {
                if self.master_selection.contains(&id) {
                    self.master_selection.retain(|&i| i != id);
                } else {
                    self.master_selection.push(id);
                }
            } else {
                self.master_selection = vec![id];
            }
            // Shift-double-click is two toggles (Sol PR32),
            // never a rename discarding the multi-selection.
            if click_count == 2 && !shift {
                self.master_selection = vec![id];
                self.activate_field(FieldId::Name, window, cx);
            }
            cx.notify();
            return;
        }
        // §9/§13: clicking a cache row selects its
        // instance; double-clicking enters instance
        // context and selects the cache node itself for
        // override editing (PR32).
        let outermost = self.doc.outermost_instance_ancestor(id);
        let select_id = outermost.unwrap_or(id);
        // Shift takes precedence over cache entry (Sol PR32):
        // a Shift-double-click on a cache row toggles its
        // authored owner twice instead of replacing the
        // multi-selection with the cache row on click two.
        if click_count == 2 && !shift && outermost.is_some() {
            self.selection = vec![id];
            self.status = "Inside instance — edit Properties fields to set overrides".to_string();
            cx.notify();
            return;
        }
        if shift {
            // Normalize + dedupe the EXISTING selection first
            // (Sol PR32 P2): a cache node left by double-click
            // instance context becomes its instance, so the
            // multi-selection never mixes cache + authored ids.
            self.normalize_selection_to_authored();
            if self.selection.contains(&select_id) {
                self.selection.retain(|&i| i != select_id);
            } else {
                self.selection.push(select_id);
            }
        } else {
            self.selection = vec![select_id];
        }
        // Double-click rename: activate the Name field on the
        // completed click, not on mouse-down. Activating on
        // mouse-down set active_field but focus was then lost,
        // so keystrokes never reached the field (MVP-2 live
        // test found this; field showed active but typing and
        // Backspace/Return had no effect).
        if click_count == 2 && !shift {
            self.selection = vec![select_id];
            self.activate_field(FieldId::Name, window, cx);
        }
        cx.notify();
    }

    /// Compact header control acting on the current selection
    /// (z-order / reparent). Always rendered; handlers no-op with a
    /// status message when the selection cannot move.
    pub(crate) fn layer_control(
        &self,
        id: &'static str,
        label: &'static str,
        cx: &mut Context<Self>,
        action: fn(&mut CraftApp, &mut Context<CraftApp>),
    ) -> Stateful<Div> {
        div()
            .id(id)
            .flex_1()
            .px_1()
            .py_1()
            .rounded_md()
            .bg(rgb(BG_FIELD))
            .border_1()
            .border_color(rgb(BORDER))
            .text_xs()
            .text_color(rgb(TEXT))
            .text_center()
            .hover(|this| this.bg(rgb(0x2e2e32)))
            .child(label.to_string())
            .on_click(cx.listener(move |this, _ev: &ClickEvent, _window, cx| {
                action(this, cx);
            }))
    }
    pub(crate) fn render_layer_controls(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .px_2()
            .pb_2()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_1()
                    .child(
                        self.layer_control("layer-forward", "\u{2191} Fwd", cx, |app, cx| {
                            app.apply_z_order(ZOrder::BringForward, cx)
                        }),
                    )
                    .child(
                        self.layer_control("layer-backward", "\u{2193} Back", cx, |app, cx| {
                            app.apply_z_order(ZOrder::SendBackward, cx)
                        }),
                    )
                    .child(
                        self.layer_control("layer-front", "\u{21d1} Front", cx, |app, cx| {
                            app.apply_z_order(ZOrder::BringToFront, cx)
                        }),
                    )
                    .child(
                        self.layer_control("layer-rear", "\u{21d3} Rear", cx, |app, cx| {
                            app.apply_z_order(ZOrder::SendToBack, cx)
                        }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_1()
                    .child(self.layer_control(
                        "layer-into-frame",
                        "\u{21e5} Into frame",
                        cx,
                        |app, cx| app.reparent_selection_into_frame(cx),
                    ))
                    .child(
                        self.layer_control("layer-out", "\u{21e4} Out", cx, |app, cx| {
                            app.reparent_selection_out(cx)
                        }),
                    ),
            )
    }
    pub(crate) fn render_layers(&self, cx: &mut Context<Self>) -> Div {
        let (rows, title, count) = if let Some((component, variant)) = self.master_target() {
            let root = self
                .doc
                .components
                .iter()
                .find(|c| c.id == component)
                .and_then(|d| d.variants.iter().find(|v| v.id == variant))
                .map(|v| vec![v.root.clone()])
                .unwrap_or_default();
            let count = self.master_authored_nodes().len();
            (
                self.layer_rows(&root, 0, &HashSet::new(), cx),
                "Master layers".to_string(),
                count,
            )
        } else {
            let overridden_ids = self.overridden_cache_ids();
            (
                self.layer_rows(&self.doc.nodes, 0, &overridden_ids, cx),
                "Layers".to_string(),
                self.doc.node_count(),
            )
        };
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
                    .child(title)
                    .child(format!("{count}")),
            )
            .child(self.render_layer_controls(cx))
            .child(
                div()
                    .id("layers-list")
                    .flex_1()
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .children(rows),
            )
            .children(self.render_components_picker(cx))
    }
}
