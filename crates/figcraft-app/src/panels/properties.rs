#[allow(unused_imports)]
use crate::*;
use gpui::TestSupportExt;

pub(crate) const SWATCHES: [Color; 8] = [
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
    pub(crate) fn field(
        &self,
        id: FieldId,
        display: String,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let f = &self.fields[id.idx()];
        let focus = f.focus.clone();
        let bounds_cell = f.bounds.clone();
        let active = f.active;
        let border = if f.error {
            rgb(0xef4444)
        } else if active {
            rgb(ACCENT)
        } else {
            rgb(BORDER)
        };
        // Content: plain display when inactive; buffer with
        // selection highlight, IME marked underline and cursor bar
        // when active (same rendering rules as the canvas editor).
        let mut content = div()
            .flex()
            .flex_row()
            .items_center()
            .flex_1()
            .overflow_hidden();
        if active {
            let input = &f.input;
            let (sel_a, sel_b) = input.selection_range();
            let marked = input.marked.clone().unwrap_or(0..0);
            let mut cuts = vec![0, input.buffer.len()];
            for cut in [sel_a, sel_b, input.cursor, marked.start, marked.end] {
                if cut > 0 && cut < input.buffer.len() {
                    cuts.push(cut);
                }
            }
            cuts.sort_unstable();
            cuts.dedup();
            for pair in cuts.windows(2) {
                let (from, to) = (pair[0], pair[1]);
                if input.cursor == from && sel_a == sel_b {
                    content =
                        content.child(div().w(px(1.5)).h(px(16.0)).bg(rgb(ACCENT)).flex_shrink_0());
                }
                if from < to {
                    let mut span = div()
                        .flex_shrink_0()
                        .child(input.buffer[from..to].to_string());
                    if from >= sel_a && to <= sel_b && sel_a != sel_b {
                        span = span.bg(rgb(ACCENT)).text_color(rgb(0xffffff));
                    }
                    if from >= marked.start && to <= marked.end && !marked.is_empty() {
                        span = span.underline();
                    }
                    content = content.child(span);
                }
            }
            if input.cursor == input.buffer.len() && sel_a == sel_b {
                content =
                    content.child(div().w(px(1.5)).h(px(16.0)).bg(rgb(ACCENT)).flex_shrink_0());
            }
        } else {
            content = content.child(div().truncate().child(display));
        }
        // IME registration during paint while active, anchored at
        // the field bounds so the candidate window follows the field
        // (PR #17; canvas editor registers the same way in PR #10).
        let input_entity = cx.entity();
        let input_focus = focus.clone();
        let ime_layer = gpui::canvas(
            move |bounds, _, _| {
                bounds_cell.set((
                    f32p(bounds.origin.x),
                    f32p(bounds.origin.y),
                    f32p(bounds.size.width),
                    f32p(bounds.size.height),
                ));
            },
            move |bounds, _, window, cx| {
                if active {
                    window.handle_input(
                        &input_focus,
                        gpui::ElementInputHandler::new(bounds, input_entity.clone()),
                        cx,
                    );
                }
            },
        )
        .absolute()
        .left_0()
        .top_0()
        .size_full();
        div()
            .id(format!("field-{id:?}"))
            .relative()
            .flex()
            .items_center()
            .px_2()
            .h(px(28.0))
            .flex_1()
            .bg(rgb(BG_FIELD))
            .rounded_md()
            .border_1()
            .border_color(border)
            .text_sm()
            .text_color(rgb(TEXT))
            .child(content)
            .child(ime_layer)
            .track_focus(&focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev, window, cx| {
                    this.field_mouse_down(id, ev, window, cx);
                }),
            )
            .on_key_down(cx.listener(move |this, ev, window, cx| {
                this.field_key_down(id, ev, window, cx);
            }))
            .test_support()
    }
    pub(crate) fn labeled_field(&self, label: &str, id: FieldId, cx: &mut Context<Self>) -> Div {
        let display = self.field_value(id);
        // Long labels ("Name", "Text") need a wider gutter than "X"/"Y"/"#".
        let label_w = match label {
            "Name" | "Text" => 40.0,
            "Gap" => 28.0,
            _ => 16.0,
        };
        let row = div().flex().flex_row().items_center().gap_2().child(
            div()
                .w(px(label_w))
                .text_sm()
                .text_color(rgb(TEXT_MUTED))
                .child(label.to_string()),
        );
        if self.field_enabled(id) {
            row.child(self.field(id, display, cx))
        } else {
            // Read-only resolved value (managed x/y, Hug/Fill w/h):
            // same geometry, muted, no focus/IME/click activation.
            row.child(
                div()
                    .id(format!("field-{id:?}-disabled"))
                    .flex()
                    .items_center()
                    .px_2()
                    .h(px(28.0))
                    .flex_1()
                    .bg(rgb(BG_PANEL))
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .text_sm()
                    .text_color(rgb(TEXT_MUTED))
                    .child(div().truncate().child(display))
                    .test_support(),
            )
        }
    }

    /// Segmented-control button (direction/align/sizing). Active is
    /// accent-filled; disabled is muted with no click handler added
    /// by the caller.
    pub(crate) fn segmented(
        &self,
        id: String,
        label: &str,
        active: bool,
        enabled: bool,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .flex_1()
            .px_1()
            .h(px(24.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .bg(if active {
                rgb(ACCENT)
            } else if enabled {
                rgb(0x3f3f46)
            } else {
                rgb(BG_PANEL)
            })
            .text_color(if enabled || active {
                rgb(0xffffff)
            } else {
                rgb(TEXT_MUTED)
            })
            .text_xs()
            .child(label.to_string())
    }
    pub(crate) fn section_label(&self, label: &str) -> Div {
        div()
            .text_xs()
            .text_color(rgb(TEXT_MUTED))
            .child(label.to_string())
    }
    /// Width/Height sizing selector row (Fixed/Hug/Fill). Hug is
    /// disabled where unsupported (leaf/freeform frame, RFC §5.2).
    pub(crate) fn sizing_row(&self, node: &Node, width_axis: bool, cx: &mut Context<Self>) -> Div {
        let mode = if width_axis {
            node.sizing.width.mode
        } else {
            node.sizing.height.mode
        };
        let axis_name = if width_axis { "W" } else { "H" };
        let mut row = div().flex().flex_row().items_center().gap_1().child(
            div()
                .w(px(16.0))
                .text_sm()
                .text_color(rgb(TEXT_MUTED))
                .child(axis_name.to_string()),
        );
        for (label, m) in [
            ("Fixed", SizeMode::Fixed),
            ("Hug", SizeMode::Hug),
            ("Fill", SizeMode::Fill),
        ] {
            let enabled = m != SizeMode::Hug || hug_offered(node);
            let btn = self.segmented(
                format!("sizing-{axis_name}-{label}"),
                label,
                mode == m,
                enabled,
            );
            row = row.child(if enabled {
                btn.on_click(cx.listener(move |this, _, _, cx| {
                    this.set_sizing(width_axis, m, cx);
                }))
            } else {
                btn
            });
        }
        row
    }
    /// Auto-layout section for a frame: enable/disable toggle plus,
    /// when enabled, direction/gap/padding/main+cross align controls.
    pub(crate) fn layout_section(&self, node: &Node, cx: &mut Context<Self>) -> Div {
        let mut section = div().flex().flex_col().gap_2();
        let Some(layout) = node.layout else {
            return section.child(self.section_label("Auto-layout")).child(
                self.segmented(
                    "layout-enable".to_string(),
                    "Enable auto-layout",
                    false,
                    true,
                )
                .on_click(cx.listener(|this, _, _, cx| this.toggle_auto_layout(cx))),
            );
        };
        section = section
            .child(self.section_label("Auto-layout"))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_1()
                    .child(
                        self.segmented(
                            "layout-axis-h".to_string(),
                            "Horizontal",
                            layout.axis == Axis::Horizontal,
                            true,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.update_layout(
                                |l| l.axis = Axis::Horizontal,
                                "Direction: Horizontal",
                                cx,
                            )
                        })),
                    )
                    .child(
                        self.segmented(
                            "layout-axis-v".to_string(),
                            "Vertical",
                            layout.axis == Axis::Vertical,
                            true,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.update_layout(
                                |l| l.axis = Axis::Vertical,
                                "Direction: Vertical",
                                cx,
                            )
                        })),
                    )
                    .child(
                        self.segmented("layout-disable".to_string(), "Off", false, true)
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_auto_layout(cx))),
                    ),
            )
            .child(self.labeled_field("Gap", FieldId::Gap, cx))
            .child(self.section_label("Padding"))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(self.labeled_field("L", FieldId::PadLeft, cx))
                    .child(self.labeled_field("R", FieldId::PadRight, cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(self.labeled_field("T", FieldId::PadTop, cx))
                    .child(self.labeled_field("B", FieldId::PadBottom, cx)),
            )
            .child(self.section_label("Main align"))
            .child({
                let mut row = div().flex().flex_row().gap_1();
                for (label, align) in [
                    ("Start", MainAlign::Start),
                    ("Center", MainAlign::Center),
                    ("End", MainAlign::End),
                    ("Space", MainAlign::SpaceBetween),
                ] {
                    row = row.child(
                        self.segmented(
                            format!("layout-main-{label}"),
                            label,
                            layout.main_align == align,
                            true,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.update_layout(|l| l.main_align = align, "Main align updated", cx)
                        })),
                    );
                }
                row
            })
            .child(self.section_label("Cross align"))
            .child({
                let mut row = div().flex().flex_row().gap_1();
                for (label, align) in [
                    ("Start", CrossAlign::Start),
                    ("Center", CrossAlign::Center),
                    ("End", CrossAlign::End),
                ] {
                    row = row.child(
                        self.segmented(
                            format!("layout-cross-{label}"),
                            label,
                            layout.cross_align == align,
                            true,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.update_layout(|l| l.cross_align = align, "Cross align updated", cx)
                        })),
                    );
                }
                row
            });
        section
    }

    pub(crate) fn align_button(
        &self,
        label: &str,
        align: Align,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(format!("align-{label}"))
            .px_2()
            .h(px(24.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .bg(rgb(0x3f3f46))
            .text_color(rgb(TEXT))
            .text_xs()
            .child(label.to_string())
            .hover(|this| this.bg(rgb(0x52525b)))
            .on_click(cx.listener(move |this, _, _, cx| this.align_selection(align, cx)))
    }
    pub(crate) fn distribute_button(
        &self,
        label: &str,
        dir: Distribute,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(format!("distribute-{label}"))
            .px_2()
            .h(px(24.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .bg(rgb(0x3f3f46))
            .text_color(rgb(TEXT))
            .text_xs()
            .child(label.to_string())
            .hover(|this| this.bg(rgb(0x52525b)))
            .on_click(cx.listener(move |this, _, _, cx| this.distribute_selection(dir, cx)))
    }
    pub(crate) fn render_properties(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut panel = div()
            .id("properties-panel")
            .overflow_y_scroll()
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

        let selection_len = if self.in_master() {
            self.master_selection.len()
        } else {
            self.selection.len()
        };
        if selection_len > 0 {
            panel = panel
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(TEXT_MUTED))
                        .child("Align (Alt+A/D/W/S/H/V)".to_string()),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_1()
                        .child(self.align_button("Left", Align::Left, cx))
                        .child(self.align_button("Center", Align::CenterX, cx))
                        .child(self.align_button("Right", Align::Right, cx)),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_1()
                        .child(self.align_button("Top", Align::Top, cx))
                        .child(self.align_button("Middle", Align::CenterY, cx))
                        .child(self.align_button("Bottom", Align::Bottom, cx)),
                );
            if selection_len >= 3 {
                panel = panel.child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_1()
                        .child(self.distribute_button("Dist H", Distribute::Horizontal, cx))
                        .child(self.distribute_button("Dist V", Distribute::Vertical, cx)),
                );
            }
            panel = panel.child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(format!(
                "Snapping {} (Alt+G toggle, Alt-drag bypass)",
                if self.snap_enabled { "on" } else { "off" }
            )));
        }

        if self.in_master() {
            return self.render_properties_master(panel, cx);
        }
        match self.single_selection() {
            Some(sel) => {
                let Some(node) = self.doc.find(sel).cloned() else {
                    return panel;
                };
                panel = panel
                    .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(format!(
                        "{} · id {}",
                        node.kind.label(),
                        node.id
                    )))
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
                if self.doc.is_managed(sel) {
                    panel =
                        panel.child(self.section_label("Position managed by parent auto-layout"));
                }
                panel = panel
                    .child(self.section_label("Sizing"))
                    .child(self.sizing_row(&node, true, cx))
                    .child(self.sizing_row(&node, false, cx));
                if node.kind == NodeKind::Frame {
                    panel = panel.child(self.layout_section(&node, cx));
                }
                // Components (PR30 basic): instance identity, or
                // create-from-frame for a plain frame.
                if node.instance.is_some()
                    || (node.kind == NodeKind::Frame && !self.doc.is_cache_descendant(sel))
                    || !self.doc.components.is_empty()
                {
                    panel = panel.child(self.section_label("Component"));
                }
                if let Some(inst) = &node.instance {
                    let comp_name = self
                        .doc
                        .components
                        .iter()
                        .find(|c| c.id == inst.component)
                        .map(|c| c.name.clone())
                        .unwrap_or_else(|| "?".to_string());
                    let (inst_component, inst_variant) = (inst.component, inst.variant);
                    panel = panel
                        .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(format!(
                            "◈ Instance of {comp_name} · {} override(s)",
                            inst.overrides.len()
                        )))
                        .child(
                            self.segmented("edit-master".to_string(), "Edit master", false, true)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.enter_master(inst_component, inst_variant, cx);
                                })),
                        );
                } else if node.kind == NodeKind::Frame && !self.doc.is_cache_descendant(sel) {
                    panel = panel.child(self.action_button(
                        "Create component",
                        ActionKind::CreateComponent,
                        cx,
                    ));
                }
                if !self.doc.components.is_empty() {
                    panel = panel
                        .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(format!(
                            "{} component(s) in document",
                            self.doc.components.len()
                        )))
                        .child(
                            self.segmented(
                                "open-picker".to_string(),
                                "Insert instance…",
                                false,
                                true,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.picker_open = true;
                                this.status =
                                    "Choose a component in the picker (below Layers)".to_string();
                                cx.notify();
                            })),
                        );
                }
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
                            .border_color(if current { rgb(0xffffff) } else { rgb(BORDER) })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.flush_active_field();
                                if let Some(sel) = this.single_selection() {
                                    if this.doc.is_instance(sel)
                                        || this.doc.is_cache_descendant(sel)
                                    {
                                        this.status =
                                            "Fill inside a component is master intent".to_string();
                                    } else {
                                        this.history.commit(&this.doc);
                                        this.doc.set_fill(sel, color);
                                        this.status = format!("Fill {}", color.to_hex());
                                    }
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
                                     Ctrl+wheel to zoom. Ctrl+S saves, Ctrl+E exports SVG, Ctrl+Shift+E exports PNG. Properties fields: click to edit, Enter commit, Esc cancel, Tab next."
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

    /// Properties inside master-edit: authored intent fields for the
    /// selected master node, nested-instance Edit master entry, and
    /// the same sizing/layout/fill controls routed to master ops.
    pub(crate) fn render_properties_master(
        &self,
        mut panel: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let Some((component, variant)) = self.master_target() else {
            return panel;
        };
        panel = panel.child(div().text_xs().text_color(rgb(0xc084fc)).child(format!(
            "◈ Master: {} / {}",
            self.component_name(component),
            self.variant_label(component, variant)
        )));
        match self.master_single_selection() {
            Some(sel) => {
                let Some(node) = self.doc.master_node(component, variant, sel) else {
                    return panel;
                };
                panel = panel
                    .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(format!(
                        "{} · id {} · key {}",
                        node.kind.label(),
                        node.id,
                        node.key
                    )))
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
                if Some(sel) == self.master_root_id() {
                    panel = panel.child(
                        self.section_label("Master root: origin fixed, size is master intent"),
                    );
                }
                panel = panel
                    .child(self.section_label("Sizing"))
                    .child(self.sizing_row(&node, true, cx))
                    .child(self.sizing_row(&node, false, cx));
                if node.kind == NodeKind::Frame && node.instance.is_none() {
                    panel = panel.child(self.layout_section(&node, cx));
                }
                if let Some(inst) = &node.instance {
                    let (nested_component, nested_variant) = (inst.component, inst.variant);
                    panel = panel
                        .child(self.section_label("Component"))
                        .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(format!(
                            "◈ Instance of {} · {} override(s)",
                            self.component_name(nested_component),
                            inst.overrides.len()
                        )))
                        .child(
                            self.segmented(
                                "edit-nested-master".to_string(),
                                "Edit nested master",
                                false,
                                true,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.enter_master(nested_component, nested_variant, cx);
                                },
                            )),
                        );
                }
                if node.kind == NodeKind::Text {
                    panel = panel.child(self.labeled_field("Text", FieldId::Text, cx));
                }
                // Fill is master intent of the nested component;
                // master_set_fill refuses instances, so do not offer
                // swatches/hex for them.
                if node.instance.is_none() {
                    let mut swatches = div().flex().flex_row().gap_2();
                    for color in SWATCHES {
                        let current = node.fill == color;
                        swatches = swatches.child(
                            div()
                                .id(format!("master-swatch-{}", color.to_hex()))
                                .w(px(24.0))
                                .h(px(24.0))
                                .rounded_md()
                                .bg(to_gpui(color))
                                .border_1()
                                .border_color(if current { rgb(0xffffff) } else { rgb(BORDER) })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.flush_active_field();
                                    if let Some((component, variant)) = this.master_target() {
                                        if let Some(sel) = this.master_single_selection() {
                                            let snapshot = this.doc.clone();
                                            let outcome = this
                                                .doc
                                                .master_set_fill(component, variant, sel, color);
                                            this.commit_master_outcome(
                                                snapshot,
                                                outcome,
                                                &format!("Master fill {}", color.to_hex()),
                                                cx,
                                            );
                                        }
                                    }
                                    cx.notify();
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
                        .child(self.labeled_field("#", FieldId::Hex, cx));
                }
                panel = panel.child(self.action_button("Delete", ActionKind::Delete, cx));
            }
            None => {
                if self.master_selection.len() > 1 {
                    panel = panel
                        .child(div().text_sm().text_color(rgb(TEXT)).child(format!(
                            "{} master nodes selected",
                            self.master_selection.len()
                        )))
                        .child(self.action_button("Delete", ActionKind::Delete, cx));
                } else {
                    panel = panel.child(
                        div().text_sm().text_color(rgb(TEXT_MUTED)).child(
                            "Select a master node. Drag to move, handles to resize, \
                                 shape tools add children inside the root. Double-click \
                                 text to edit it here; Esc exits master edit."
                                .to_string(),
                        ),
                    );
                }
            }
        }
        panel
    }
}
