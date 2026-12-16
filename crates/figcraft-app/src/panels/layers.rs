#[allow(unused_imports)]
use crate::*;

impl CraftApp {
    pub(crate) fn layer_rows(
        &self,
        nodes: &[Node],
        depth: usize,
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
            // §13 override dot: cache node carrying any override.
            let overridden = !self.in_master()
                && self
                    .doc
                    .cache_override_path(id)
                    .map(|(owner, path)| {
                        self.doc
                            .find(owner)
                            .and_then(|n| n.instance.as_ref())
                            .map(|inst| inst.overrides.iter().any(|ov| ov.path == path))
                            .unwrap_or(false)
                    })
                    .unwrap_or(false);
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
                    // Commit/revert any Properties edit before the
                    // selection (its target) changes underneath it.
                    this.flush_active_field();
                    if this.in_master() {
                        if ev.modifiers().shift {
                            if this.master_selection.contains(&id) {
                                this.master_selection.retain(|&i| i != id);
                            } else {
                                this.master_selection.push(id);
                            }
                        } else {
                            this.master_selection = vec![id];
                        }
                        if ev.click_count() == 2 {
                            this.master_selection = vec![id];
                            this.activate_field(FieldId::Name, window, cx);
                        }
                        cx.notify();
                        return;
                    }
                    // §9/§13: clicking a cache row selects its
                    // instance; double-clicking enters instance
                    // context and selects the cache node itself for
                    // override editing (PR32).
                    let outermost = this.doc.outermost_instance_ancestor(id);
                    let select_id = outermost.unwrap_or(id);
                    if ev.click_count() == 2 && outermost.is_some() {
                        this.selection = vec![id];
                        this.status =
                            "Inside instance — edit Properties fields to set overrides".to_string();
                        cx.notify();
                        return;
                    }
                    if ev.modifiers().shift {
                        if this.selection.contains(&select_id) {
                            this.selection.retain(|&i| i != select_id);
                        } else {
                            this.selection.push(select_id);
                        }
                    } else {
                        this.selection = vec![select_id];
                    }
                    // Double-click rename: activate the Name field on the
                    // completed click, not on mouse-down. Activating on
                    // mouse-down set active_field but focus was then lost,
                    // so keystrokes never reached the field (MVP-2 live
                    // test found this; field showed active but typing and
                    // Backspace/Return had no effect).
                    if ev.click_count() == 2 {
                        this.selection = vec![select_id];
                        this.activate_field(FieldId::Name, window, cx);
                    }
                    cx.notify();
                }));
            rows.push(row);
            rows.extend(self.layer_rows(&node.children, depth + 1, cx));
        }
        rows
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
                self.layer_rows(&root, 0, cx),
                "Master layers".to_string(),
                count,
            )
        } else {
            (
                self.layer_rows(&self.doc.nodes.clone(), 0, cx),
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
