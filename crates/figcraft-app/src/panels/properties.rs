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

/// Override rows built per Properties render (Sol PR32): a
/// near-cap instance has tens of thousands of targets, so both
/// override sections page at this size with a Show more button
/// instead of building a control per target on every render.
pub(crate) const OVERRIDE_PAGE_SIZE: usize = 50;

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
            "Font" => 32.0,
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
    /// Per-field reset affordance for an overridden cache field
    /// (§13): shown only while that `(path, kind)` override exists.
    pub(crate) fn override_reset_row(
        &self,
        kind: OverrideKind,
        label: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(rgb(0xc084fc))
                    .child(format!("● {label} overridden")),
            )
            .child(
                self.segmented(format!("reset-override-{kind:?}"), "Reset", false, true)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.reset_cache_override(kind, cx);
                    })),
            )
    }

    /// Pagination key for one instance's override sections:
    /// owner + component + variant, so a selection change to
    /// another instance (or a swap under the same owner) resets
    /// both sections to the first page at render time.
    fn override_page_key(&self, owner: u64) -> Option<(u64, u64, u64)> {
        let inst = self.doc.find(owner)?.instance.as_ref()?;
        Some((owner, inst.component, inst.variant))
    }

    /// Rows to show for `owner` given its stored count: the
    /// stored count only applies while the page key still
    /// matches this owner/component/variant.
    fn override_shown(&self, owner: u64, stored: usize) -> usize {
        match self.override_page_key(owner) {
            Some(key) if self.override_page_key == Some(key) => stored.max(OVERRIDE_PAGE_SIZE),
            _ => OVERRIDE_PAGE_SIZE,
        }
    }

    /// The override-target page the panel renders (Sol PR32):
    /// at most the shown count of targets — bounded by
    /// [`OVERRIDE_PAGE_SIZE`] until the user clicks Show more,
    /// independent of the document cap — plus whether another
    /// page exists (one extra target is probed, never rendered).
    pub(crate) fn override_targets_page(&self, owner: u64) -> (Vec<OverrideTarget>, bool) {
        let shown = self.override_shown(owner, self.override_targets_shown);
        let mut fetched = self.doc.override_targets_limited(owner, shown + 1);
        let has_more = fetched.len() > shown;
        fetched.truncate(shown);
        (fetched, has_more)
    }

    /// Stored-override rows the panel renders for `owner`,
    /// bounded the same way as the target page.
    pub(crate) fn override_list_limit(&self, owner: u64) -> usize {
        self.override_shown(owner, self.override_list_shown)
    }

    /// Show more: grow one section by a page for this owner.
    /// A stale page key (selection moved since the counts were
    /// stored) resets the other section to its first page.
    pub(crate) fn show_more_overrides(
        &mut self,
        owner: u64,
        targets: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.override_page_key(owner) else {
            return;
        };
        if self.override_page_key != Some(key) {
            self.override_targets_shown = OVERRIDE_PAGE_SIZE;
            self.override_list_shown = OVERRIDE_PAGE_SIZE;
            self.override_page_key = Some(key);
        }
        if targets {
            self.override_targets_shown =
                self.override_targets_shown.max(OVERRIDE_PAGE_SIZE) + OVERRIDE_PAGE_SIZE;
        } else {
            self.override_list_shown =
                self.override_list_shown.max(OVERRIDE_PAGE_SIZE) + OVERRIDE_PAGE_SIZE;
        }
        cx.notify();
    }

    /// Override list + targets for one instance (Sol PR32):
    /// both sections are paginated, so the controls built per
    /// render are bounded by the page size (plus one Show more
    /// button each) no matter how large the instance expands.
    /// Target enumeration is likewise limited to the page, and
    /// override names are resolved per shown row — no
    /// whole-instance indexes are built while editing a field.
    pub(crate) fn append_override_sections(
        &self,
        panel: Div,
        owner: u64,
        cx: &mut Context<Self>,
    ) -> Div {
        let (targets, targets_has_more) = self.override_targets_page(owner);
        let overrides: &[Override] = self
            .doc
            .find(owner)
            .and_then(|n| n.instance.as_ref())
            .map(|inst| inst.overrides.as_slice())
            .unwrap_or(&[]);
        let list_shown = self.override_list_limit(owner).min(overrides.len());
        let list_has_more = overrides.len() > list_shown;
        // Dotted-marker membership for the shown targets only:
        // scan stored overrides against the bounded page paths
        // instead of indexing every override path.
        let shown_paths: HashSet<&[OverrideSegment]> =
            targets.iter().map(|t| t.path.as_slice()).collect();
        let overridden_paths: HashSet<&[OverrideSegment]> = overrides
            .iter()
            .map(|ov| ov.path.as_slice())
            .filter(|path| shown_paths.contains(path))
            .collect();
        panel
            .child(self.render_override_list(
                owner,
                &overrides[..list_shown],
                overrides.len(),
                list_has_more,
                cx,
            ))
            .child(self.render_override_targets(
                owner,
                &targets,
                targets_has_more,
                &overridden_paths,
                cx,
            ))
    }

    /// One page of stored overrides with per-override reset
    /// (§13), labelled by target name + value summary. The
    /// page slice and totals are computed once by
    /// [`Self::append_override_sections`].
    pub(crate) fn render_override_list(
        &self,
        owner: u64,
        overrides: &[Override],
        total: usize,
        has_more: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut section = div().flex().flex_col().gap_1();
        if overrides.is_empty() {
            return section.child(
                div()
                    .text_xs()
                    .text_color(rgb(TEXT_MUTED))
                    .child("No overrides — instance follows master".to_string()),
            );
        }
        for ov in overrides {
            let target_name = self
                .doc
                .override_target_name(owner, &ov.path)
                .unwrap_or("?");
            let (kind, summary) = match &ov.value {
                OverrideValue::Text(s) => {
                    let shown: String = s.chars().take(24).collect();
                    (OverrideKind::Text, format!("\"{shown}\""))
                }
                OverrideValue::Fill(c) => (OverrideKind::Fill, c.to_hex()),
                OverrideValue::FontSize(v) => {
                    (OverrideKind::FontSize, format!("{}px", fmt_num(*v)))
                }
                OverrideValue::Layout(l) => {
                    (OverrideKind::Layout, format!("gap {}", fmt_num(l.gap)))
                }
            };
            let path = ov.path.clone();
            let path_id = path
                .iter()
                .map(|s| format!("{}:{}", s.component, s.key))
                .collect::<Vec<_>>()
                .join("-");
            section = section.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(rgb(TEXT))
                            .truncate()
                            .child(format!("● {target_name} · {kind:?} {summary}")),
                    )
                    .child(
                        self.segmented(
                            format!("override-reset-{path_id}-{kind:?}"),
                            "Reset",
                            false,
                            true,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.reset_override_at(owner, path.clone(), kind, cx);
                        })),
                    ),
            );
        }
        if has_more {
            section = section.child(
                self.segmented(
                    "override-list-show-more".to_string(),
                    &format!("Show more overrides ({} of {total})", overrides.len()),
                    false,
                    true,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.show_more_overrides(owner, false, cx);
                })),
            );
        }
        section
    }

    /// One page of overridable descendants of an instance
    /// (§7.1): clicking one selects its cache node (instance
    /// context) so the fields above edit overrides. Indented
    /// by boundary depth, dotted when already overridden. The
    /// page and the overridden-path set are built once by
    /// [`Self::append_override_sections`].
    pub(crate) fn render_override_targets(
        &self,
        owner: u64,
        targets: &[OverrideTarget],
        has_more: bool,
        overridden_paths: &HashSet<&[OverrideSegment]>,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut section = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(self.section_label("Override targets (click to edit inside)"));
        for target in targets {
            let cache_id = target.cache_id;
            let overridden = overridden_paths.contains(target.path.as_slice());
            let selected = self.selection == vec![cache_id];
            section = section.child(
                div()
                    .id(format!("override-target-{cache_id}"))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .pl(px(4.0 + (target.depth.saturating_sub(1)) as f32 * 14.0))
                    .py_1()
                    .rounded_md()
                    .bg(if selected { rgb(ACCENT) } else { rgb(BG_FIELD) })
                    .border_1()
                    .border_color(rgb(BORDER))
                    .text_xs()
                    .text_color(rgb(TEXT))
                    .child(format!(
                        "{} {} · {}",
                        if overridden { "●" } else { "○" },
                        target.name,
                        target.kind.label()
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_cache_node(cache_id, cx);
                    })),
            );
        }
        if has_more {
            section = section.child(
                self.segmented(
                    "override-targets-show-more".to_string(),
                    &format!("Show more targets (showing {})", targets.len()),
                    false,
                    true,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.show_more_overrides(owner, true, cx);
                })),
            );
        }
        section
    }

    /// Instance actions (§13): Edit master / Detach / Reset
    /// overrides / Swap to another component.
    pub(crate) fn render_instance_actions(
        &self,
        component: u64,
        variant: u64,
        override_count: usize,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut section = div().flex().flex_col().gap_1();
        section = section.child(
            div()
                .flex()
                .flex_row()
                .gap_1()
                .child(
                    self.segmented("edit-master".to_string(), "Edit master", false, true)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.enter_master(component, variant, cx);
                        })),
                )
                .child(
                    self.segmented("detach-instance".to_string(), "Detach", false, true)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.detach_selection(cx);
                        })),
                ),
        );
        let reset_btn = self.segmented(
            "reset-all-overrides".to_string(),
            "Reset overrides",
            false,
            override_count > 0,
        );
        section = section.child(if override_count > 0 {
            reset_btn.on_click(cx.listener(|this, _, _, cx| {
                this.reset_all_overrides_selection(cx);
            }))
        } else {
            reset_btn
        });
        let others: Vec<(u64, String)> = self
            .doc
            .components
            .iter()
            .filter(|c| c.id != component)
            .map(|c| (c.id, c.name.clone()))
            .collect();
        if !others.is_empty() {
            section = section.child(self.section_label("Swap component (drops overrides)"));
            for (other, name) in others {
                section = section.child(
                    self.segmented(format!("swap-{other}"), &format!("⇄ {name}"), false, true)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.swap_selection_component(other, cx);
                        })),
                );
            }
        }
        section
    }

    /// Fill swatch click (canvas + master Properties, Sol PR32):
    /// finish any inline edit FIRST — a refused commit aborts
    /// the swatch, so Fill never commits over a pending text
    /// buffer and the refusal gate target navigation/reset use
    /// is not bypassed. Then flush the Properties field and
    /// route by context: cache descendant -> Fill override,
    /// instance root -> status only, plain node -> set_fill,
    /// master node -> master_set_fill.
    pub(crate) fn fill_swatch_click(&mut self, color: Color, cx: &mut Context<Self>) {
        if !self.finish_inline_edit(cx) {
            return;
        }
        self.flush_active_field();
        if self.in_master() {
            if let Some((component, variant)) = self.master_target() {
                if let Some(sel) = self.master_single_selection() {
                    let snapshot = self.doc.clone();
                    let outcome = self.doc.master_set_fill(component, variant, sel, color);
                    self.commit_master_outcome(
                        snapshot,
                        outcome,
                        &format!("Master fill {}", color.to_hex()),
                        cx,
                    );
                }
            }
            cx.notify();
            return;
        }
        if let Some(sel) = self.single_selection() {
            if self.doc.find(sel).map(|n| n.fill) == Some(color) && !self.doc.is_instance(sel) {
                // Already-effective colour (Sol PR32): no undo
                // entry, and on a cache node no pinned Fill
                // override — it keeps tracking the master.
                self.status = "Unchanged".to_string();
            } else if self.doc.is_cache_descendant(sel) {
                // Fill override (§7.1); a nested-instance
                // boundary refuses in the doc API.
                self.apply_cache_override(
                    OverrideValue::Fill(color),
                    &format!("Fill {}", color.to_hex()),
                );
            } else if self.doc.is_instance(sel) {
                self.status =
                    "Instance root fill is master intent (override a descendant)".to_string();
            } else {
                self.history.commit(&self.doc);
                self.doc.set_fill(sel, color);
                self.status = format!("Fill {}", color.to_hex());
            }
            cx.notify();
        }
    }

    // Inline-edit gate audit (Sol PR32): every Properties click
    // handler finishes any inline session first and aborts on
    // refusal — swatches (fill_swatch_click), picker open, and
    // back-to-instance here; sizing/layout/align/distribute in
    // state.rs; target select, resets, pin, detach, swap, and
    // Edit master in master.rs; Delete/Create via do_action;
    // field activation via activate_field. No handler mutates
    // or navigates over a pending text buffer.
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
                let is_cache = self.doc.is_cache_descendant(sel);
                let owner = self.selected_instance_owner();
                panel = panel
                    .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(format!(
                        "{} · id {}{}",
                        node.kind.label(),
                        node.id,
                        if is_cache { " · inside instance" } else { "" }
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
                if is_cache {
                    panel = panel.child(self.section_label(
                        "Geometry/name/sizing are master intent; fields below write overrides",
                    ));
                } else if self.doc.is_managed(sel) {
                    panel =
                        panel.child(self.section_label("Position managed by parent auto-layout"));
                }
                if !is_cache {
                    panel = panel
                        .child(self.section_label("Sizing"))
                        .child(self.sizing_row(&node, true, cx))
                        .child(self.sizing_row(&node, false, cx));
                }
                // Layout: plain/instance-root layout is master or
                // node intent; a plain cache frame's layout fields
                // write a Layout override (§7.1). A nested instance
                // cache node is a boundary — no layout section.
                if node.kind == NodeKind::Frame && node.instance.is_none() {
                    panel = panel.child(self.layout_section(&node, cx));
                    if is_cache && self.cache_field_overridden(OverrideKind::Layout) {
                        panel = panel.child(self.override_reset_row(
                            OverrideKind::Layout,
                            "Layout",
                            cx,
                        ));
                    }
                }
                // Components: instance identity + actions, cache
                // override context, or create-from-frame.
                if node.instance.is_some()
                    || is_cache
                    || node.kind == NodeKind::Frame
                    || !self.doc.components.is_empty()
                {
                    panel = panel.child(self.section_label("Component"));
                }
                if is_cache {
                    if let Some(owner) = owner {
                        let comp_name = self
                            .doc
                            .find(owner)
                            .and_then(|n| n.instance.as_ref())
                            .map(|inst| self.component_name(inst.component))
                            .unwrap_or_else(|| "?".to_string());
                        panel = panel
                            .child(div().text_xs().text_color(rgb(0xc084fc)).child(format!(
                                "◈ Inside {comp_name} instance — edits are overrides"
                            )))
                            .child(
                                self.segmented(
                                    "back-to-instance".to_string(),
                                    "← Back to instance",
                                    false,
                                    true,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        // Navigation finishes any
                                        // inline edit first (Sol
                                        // PR32 P2).
                                        if !this.finish_inline_edit(cx) {
                                            return;
                                        }
                                        this.flush_active_field();
                                        this.selection = vec![owner];
                                        cx.notify();
                                    },
                                )),
                            );
                        panel = self.append_override_sections(panel, owner, cx);
                    }
                    if let Some(inst) = &node.instance {
                        // Nested instance (Sol PR32 P3): the canvas
                        // status advertises Edit master from
                        // Properties — render that action for the
                        // NESTED component/variant here, not only
                        // the outer instance's.
                        let nested_name = self.component_name(inst.component);
                        panel = panel
                            .child(self.section_label(
                                "Nested instance: override its children, not the instance itself",
                            ))
                            .child(
                                self.segmented(
                                    "edit-nested-master".to_string(),
                                    &format!("Edit master ({nested_name})"),
                                    false,
                                    true,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.edit_nested_instance_master(cx);
                                    },
                                )),
                            );
                    }
                } else if let Some(inst) = &node.instance {
                    let comp_name = self.component_name(inst.component);
                    panel = panel
                        .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(format!(
                            "◈ Instance of {comp_name} · {} override(s)",
                            inst.overrides.len()
                        )))
                        .child(self.render_instance_actions(
                            inst.component,
                            inst.variant,
                            inst.overrides.len(),
                            cx,
                        ));
                    panel = self.append_override_sections(panel, sel, cx);
                } else if node.kind == NodeKind::Frame {
                    panel = panel.child(self.action_button(
                        "Create component",
                        ActionKind::CreateComponent,
                        cx,
                    ));
                }
                if !is_cache && !self.doc.components.is_empty() {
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
                                // Opening the picker is chrome
                                // navigation: finish inline first,
                                // refusal keeps the session (audit
                                // of Properties handlers, Sol PR32).
                                if !this.finish_inline_edit(cx) {
                                    return;
                                }
                                this.flush_active_field();
                                this.picker_open = true;
                                this.status =
                                    "Choose a component in the picker (below Layers)".to_string();
                                cx.notify();
                            })),
                        );
                }
                if node.kind == NodeKind::Text && node.instance.is_none() {
                    panel = panel.child(self.labeled_field("Text", FieldId::Text, cx));
                    if is_cache && self.cache_field_overridden(OverrideKind::Text) {
                        panel =
                            panel.child(self.override_reset_row(OverrideKind::Text, "Text", cx));
                    } else if is_cache {
                        // Explicit pin (Sol PR32 P3): store the
                        // displayed text as an override even when
                        // it equals the master's — untouched
                        // focus/blur stays a no-op, this button is
                        // the only equal-to-master pin.
                        panel = panel.child(
                            self.segmented(
                                "pin-text-override".to_string(),
                                "📌 Pin current text",
                                false,
                                true,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pin_cache_text_override(cx);
                            })),
                        );
                    }
                    panel = panel.child(self.labeled_field("Font", FieldId::FontSize, cx));
                    if is_cache && self.cache_field_overridden(OverrideKind::FontSize) {
                        panel = panel.child(self.override_reset_row(
                            OverrideKind::FontSize,
                            "Font size",
                            cx,
                        ));
                    }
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
                                this.fill_swatch_click(color, cx);
                            })),
                    );
                }
                panel = panel
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child(if is_cache {
                                "Fill (override)".to_string()
                            } else {
                                "Fill".to_string()
                            }),
                    )
                    .child(swatches)
                    .child(self.labeled_field("#", FieldId::Hex, cx));
                if is_cache && self.cache_field_overridden(OverrideKind::Fill) {
                    panel = panel.child(self.override_reset_row(OverrideKind::Fill, "Fill", cx));
                }
                if !is_cache {
                    panel = panel.child(self.action_button("Delete", ActionKind::Delete, cx));
                }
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
                                    this.fill_swatch_click(color, cx);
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
