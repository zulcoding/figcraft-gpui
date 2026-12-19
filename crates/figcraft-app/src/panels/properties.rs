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
/// override sections render ONE page window of this size with
/// Prev/Next buttons instead of building a control per target
/// on every render — and instead of retaining every page a
/// Show-more button ever revealed.
pub(crate) const OVERRIDE_PAGE_SIZE: usize = 50;

/// Swap targets built per Properties render while the Swap
/// chooser is open (Sol PR32): a document with many tiny
/// component families must not clone every other family name
/// and build a button + listener per family on every render
/// of a selected instance. Closed, the chooser builds only
/// its toggle; open, one page window of this size plus a
/// Prev/Next pager.
pub(crate) const SWAP_PAGE_SIZE: usize = 20;

/// Direct variant-list rows built per Properties render
/// (PR33): a component may carry far more variants than the
/// panel can show, so the list renders ONE page window of
/// this size with a Prev/Next pager, like the Swap chooser.
/// The axis selectors above it are always rendered in full
/// (§13: one selector per axis); the paged direct list keeps
/// every existing variant reachable (§7.5) without building
/// a button + cloned label per variant on every render.
pub(crate) const VARIANT_PAGE_SIZE: usize = 20;

/// Axis selectors rendered per Properties render (PR33):
/// real components have a handful of axes, but the document
/// caps admit far more, and building a selector section per
/// axis on every render would hang the panel. Beyond this
/// many axes (or [`VARIANT_PAGE_SIZE`] values on one axis)
/// the section shows a note instead; every existing variant
/// remains reachable through the direct list below, which is
/// the §7.5 escape hatch for exactly this case.
pub(crate) const AXIS_SELECTOR_LIMIT: usize = 8;

/// One row of the direct variant list (PR33).
pub(crate) struct VariantRow {
    pub(crate) id: u64,
    /// Axis/value pairs, rendered one per line: joining with
    /// ", " made distinct sparse combos collide when a value
    /// itself contains the delimiter (Sol PR33 turn 2 P2).
    pub(crate) pairs: Vec<(String, String)>,
    pub(crate) is_current: bool,
    pub(crate) is_default: bool,
}

/// The paged direct variant-list window the panel renders
/// (PR33): total variant count, the page's rows, the
/// effective (clamped) page, and whether a later page exists.
pub(crate) struct VariantListWindow {
    pub(crate) total: usize,
    pub(crate) rows: Vec<VariantRow>,
    pub(crate) page: usize,
    pub(crate) has_more: bool,
}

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
    /// Full-label wrapped button (PR33): long axis values
    /// must stay distinguishable, so no truncation/fixed
    /// height like `segmented`.
    pub(crate) fn wrapped_button(&self, id: String, label: &str, active: bool) -> Stateful<Div> {
        div()
            .id(id)
            .px_1()
            .py_1()
            .rounded_md()
            .bg(if active { rgb(ACCENT) } else { rgb(0x3f3f46) })
            .text_color(rgb(0xffffff))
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
    /// owner + component + variant, so a swap under the same
    /// owner is a different page context than the old component.
    fn override_page_key(&self, owner: u64) -> Option<(u64, u64, u64)> {
        let inst = self.doc.find(owner)?.instance.as_ref()?;
        Some((owner, inst.component, inst.variant))
    }

    /// Sync override pagination to the current selection
    /// (Sol PR32): called on every Properties render, before
    /// the sections are built. If the selected instance owner
    /// (or its component/variant) differs from the stored page
    /// key — including no instance selected, or master-edit —
    /// both page indices reset to the first page and the new
    /// key is adopted. Observing B therefore invalidates A's
    /// page: A → B → A renders A from page one again, instead
    /// of resurrecting the page A was left on. Selecting a
    /// cache descendant keeps the same owner, so paging while
    /// editing inside an instance is preserved.
    pub(crate) fn sync_override_pagination(&mut self) {
        let key = if self.in_master() {
            None
        } else {
            self.selected_instance_owner()
                .and_then(|owner| self.override_page_key(owner))
        };
        if self.override_page_key != key {
            self.override_page_key = key;
            self.override_targets_page_idx = 0;
            self.override_list_page_idx = 0;
            // The retained family lookups belong to the same
            // page context (Sol PR32): leaving the instance
            // (or entering master-edit) frees them instead of
            // retaining a near-cap master index indefinitely;
            // renders within the context reuse them. The
            // registry position index is keyed by authored
            // revision, not owner, so it survives the switch
            // (one small entry per variant) and the next owner
            // does not rescan the registry per family.
            self.override_target_index.clear_families();
            // The Swap chooser belongs to the same page context
            // (Sol PR32): a selection/component change closes
            // it and resets its page, so it never resurrects
            // open for another instance.
            self.swap_picker_open = false;
            self.swap_page_idx = 0;
        }
        // Variant-list page (PR33): keyed by (owner, component)
        // without the variant, so switching variant under the
        // same owner keeps the page being browsed, while a
        // different instance/component (or master-edit) resets
        // it — a deep page never resurrects for another owner.
        let variant_key = if self.in_master() {
            None
        } else {
            self.selected_instance_owner().and_then(|owner| {
                self.doc
                    .find(owner)
                    .and_then(|n| n.instance.as_ref())
                    .map(|inst| (owner, inst.component))
            })
        };
        if self.variant_page_key != variant_key {
            self.variant_page_key = variant_key;
            self.variant_page_idx = 0;
            self.axis_page_idx = 0;
            self.axis_value_pages.clear();
        }
    }

    /// Stored page index for one section of `owner`: only
    /// applies while the page key still matches this
    /// owner/component/variant (render sync normally adopts
    /// the key first; this keeps direct callers honest too).
    fn override_page_idx(&self, owner: u64, targets: bool) -> usize {
        match self.override_page_key(owner) {
            Some(key) if self.override_page_key == Some(key) => {
                if targets {
                    self.override_targets_page_idx
                } else {
                    self.override_list_page_idx
                }
            }
            _ => 0,
        }
    }

    /// The override-target window the panel renders (Sol
    /// PR32): at most [`OVERRIDE_PAGE_SIZE`] targets from the
    /// current page — bounded independent of the document cap
    /// and of how far the user has paged — plus whether a
    /// next page exists (one extra target is probed, never
    /// rendered) and the EFFECTIVE page index. Targets before
    /// the window are counted past by the doc range
    /// enumeration, never cloned or retained.
    ///
    /// The effective page clamps to the last valid page when
    /// the target list shrank under a deep raw index — e.g.
    /// paging deep into an instance, then undoing the master
    /// edit that added its descendants while the same
    /// instance stays selected (owner/component/variant key
    /// unchanged, so pagination does not reset). Without the
    /// clamp the panel stranded on an empty page and each
    /// Prev click stepped back only one more empty page.
    /// Clamping costs no extra counting on a valid page: the
    /// doc enumeration reports the exact total only when the
    /// window came back short/empty (it already counted
    /// every target then), and only that stranded case
    /// refetches the last valid window. Prev/Next step from
    /// the effective page the pager was rendered with.
    ///
    /// Fetches go through the retained authored index (Sol
    /// PR32): repeated renders of the same page at the same
    /// authored revision are served from the retained window
    /// with zero cache visits, so even the last page of a
    /// near-cap instance neither re-traverses the master nor
    /// recounts past ~offset cache entries per render. The
    /// stranded fetch and its clamped refetch are both
    /// retained, so that pair is visit-free on repeats too.
    pub(crate) fn override_targets_page(
        &mut self,
        owner: u64,
    ) -> (Vec<OverrideTarget>, bool, usize) {
        let page = self.override_page_idx(owner, true);
        let offset = page.saturating_mul(OVERRIDE_PAGE_SIZE);
        let (mut fetched, total) = self.doc.override_targets_range_with_total_indexed(
            &mut self.override_target_index,
            owner,
            offset,
            OVERRIDE_PAGE_SIZE + 1,
        );
        if fetched.is_empty() && page > 0 {
            if let Some(total) = total {
                let effective = total.saturating_sub(1) / OVERRIDE_PAGE_SIZE;
                if effective < page {
                    let (mut clamped, _) = self.doc.override_targets_range_with_total_indexed(
                        &mut self.override_target_index,
                        owner,
                        effective * OVERRIDE_PAGE_SIZE,
                        OVERRIDE_PAGE_SIZE + 1,
                    );
                    let has_more = clamped.len() > OVERRIDE_PAGE_SIZE;
                    clamped.truncate(OVERRIDE_PAGE_SIZE);
                    return (clamped, has_more, effective);
                }
            }
        }
        let has_more = fetched.len() > OVERRIDE_PAGE_SIZE;
        fetched.truncate(OVERRIDE_PAGE_SIZE);
        (fetched, has_more, page)
    }

    /// The stored-override window the panel renders for
    /// `owner` out of `total` stored overrides: `(start, end,
    /// page)` with `end - start <= OVERRIDE_PAGE_SIZE`. The
    /// page is clamped to the last valid page, so resetting
    /// overrides while on a deep page cannot strand the panel
    /// on an empty window.
    pub(crate) fn override_list_window(&self, owner: u64, total: usize) -> (usize, usize, usize) {
        let last_page = total.saturating_sub(1) / OVERRIDE_PAGE_SIZE;
        let page = self.override_page_idx(owner, false).min(last_page);
        let start = page * OVERRIDE_PAGE_SIZE;
        let end = (start + OVERRIDE_PAGE_SIZE).min(total);
        (start, end, page)
    }

    /// Prev/Next: move one section's rendered window by one
    /// page for this owner, stepping from `effective_page` —
    /// the page actually displayed, which both windows clamp
    /// when their list shrank under a deep raw index (Sol
    /// PR32: decrementing the raw index made the first Prev
    /// after a shrink redisplay the same clamped page, or
    /// step through empty target pages). The window replaces
    /// the previous page; nothing accumulates. A stale page
    /// key (selection moved since
    /// the indices were stored, without a render sync in
    /// between) resets both sections first and steps from 0.
    pub(crate) fn step_override_page(
        &mut self,
        owner: u64,
        targets: bool,
        forward: bool,
        effective_page: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.override_page_key(owner) else {
            return;
        };
        let effective_page = if self.override_page_key != Some(key) {
            self.override_targets_page_idx = 0;
            self.override_list_page_idx = 0;
            self.override_page_key = Some(key);
            0
        } else {
            effective_page
        };
        let idx = if targets {
            &mut self.override_targets_page_idx
        } else {
            &mut self.override_list_page_idx
        };
        *idx = if forward {
            effective_page.saturating_add(1)
        } else {
            effective_page.saturating_sub(1)
        };
        cx.notify();
    }

    /// Prev/Next pager row for one override section: Prev is
    /// disabled on the first page, Next on the last; the
    /// label states the rendered window. Rendered whenever
    /// either direction can move from the effective
    /// (clamped) page it was built with.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn override_pager(
        &self,
        id_prefix: &str,
        owner: u64,
        targets: bool,
        page: usize,
        has_more: bool,
        label: String,
        cx: &mut Context<Self>,
    ) -> Div {
        let prev = self.segmented(format!("{id_prefix}-prev"), "← Prev", false, page > 0);
        let next = self.segmented(format!("{id_prefix}-next"), "Next →", false, has_more);
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .child(if page > 0 {
                prev.on_click(cx.listener(move |this, _, _, cx| {
                    this.step_override_page(owner, targets, false, page, cx);
                }))
            } else {
                prev
            })
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(rgb(TEXT_MUTED))
                    .child(label),
            )
            .child(if has_more {
                next.on_click(cx.listener(move |this, _, _, cx| {
                    this.step_override_page(owner, targets, true, page, cx);
                }))
            } else {
                next
            })
    }

    /// Override list + targets for one instance (Sol PR32):
    /// each section renders ONE bounded page window, so the
    /// controls built per render are bounded by the page size
    /// (plus a Prev/Next pager each) no matter how large the
    /// instance expands or how far the user has paged.
    /// Target enumeration is limited to the window, and the
    /// shown stored-override names are resolved in ONE batched
    /// doc lookup — never one authored-tree scan per row.
    pub(crate) fn append_override_sections(
        &mut self,
        panel: Stateful<Div>,
        owner: u64,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (targets, targets_has_more, targets_page) = self.override_targets_page(owner);
        let overrides: &[Override] = self
            .doc
            .find(owner)
            .and_then(|n| n.instance.as_ref())
            .map(|inst| inst.overrides.as_slice())
            .unwrap_or(&[]);
        let (list_start, list_end, list_page) = self.override_list_window(owner, overrides.len());
        let list_window = &overrides[list_start..list_end];
        let list_has_more = list_end < overrides.len();
        // Batched name resolution for the shown window only:
        // one shared authored traversal per family/depth for
        // the whole page, however the rows are distributed.
        let list_paths: Vec<&[OverrideSegment]> =
            list_window.iter().map(|ov| ov.path.as_slice()).collect();
        let list_names = self.doc.override_target_names(owner, &list_paths);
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
                list_window,
                &list_names,
                overrides.len(),
                list_start,
                list_page,
                list_has_more,
                cx,
            ))
            .child(self.render_override_targets(
                owner,
                &targets,
                targets_page,
                targets_has_more,
                &overridden_paths,
                cx,
            ))
    }

    /// One page window of stored overrides with per-override
    /// reset (§13), labelled by target name + value summary.
    /// The window slice, its batched names and totals are
    /// computed once by [`Self::append_override_sections`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_override_list(
        &self,
        owner: u64,
        overrides: &[Override],
        names: &[Option<&str>],
        total: usize,
        start: usize,
        page: usize,
        has_more: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut section = div().flex().flex_col().gap_1();
        if total == 0 {
            return section.child(
                div()
                    .text_xs()
                    .text_color(rgb(TEXT_MUTED))
                    .child("No overrides on this instance".to_string()),
            );
        }
        for (ov, name) in overrides.iter().zip(names.iter()) {
            let target_name = name.unwrap_or("?");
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
        if page > 0 || has_more {
            section = section.child(self.override_pager(
                "override-list",
                owner,
                false,
                page,
                has_more,
                format!(
                    "Overrides {}–{} of {total}",
                    start + 1,
                    start + overrides.len()
                ),
                cx,
            ));
        }
        section
    }

    /// One page window of overridable descendants of an
    /// instance (§7.1): clicking one selects its cache node
    /// (instance context) so the fields above edit overrides.
    /// Indented by boundary depth, dotted when already
    /// overridden. The window and the overridden-path set are
    /// built once by [`Self::append_override_sections`].
    pub(crate) fn render_override_targets(
        &self,
        owner: u64,
        targets: &[OverrideTarget],
        page: usize,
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
        if page > 0 || has_more {
            let start = page.saturating_mul(OVERRIDE_PAGE_SIZE);
            section = section.child(self.override_pager(
                "override-targets",
                owner,
                true,
                page,
                has_more,
                if targets.is_empty() {
                    "No targets on this page".to_string()
                } else {
                    format!("Targets {}–{}", start + 1, start + targets.len())
                },
                cx,
            ));
        }
        section
    }

    /// The Swap chooser window the panel renders (Sol PR32):
    /// `(total other families, page targets, effective page,
    /// has_more)`. Closed, targets are empty — rendering
    /// builds only the toggle control and clones no family
    /// name, however many families the document has. Open, at
    /// most [`SWAP_PAGE_SIZE`] names are cloned (the page
    /// window; earlier families are counted past by id, never
    /// cloned or retained), and the page clamps to the last
    /// valid window if families were deleted under a deep
    /// raw index. `render_instance_actions` builds exactly
    /// one toggle + these targets + a Prev/Next pager when
    /// `page > 0 || has_more`, so tests bound the controls
    /// built closed and open through this window.
    pub(crate) fn swap_chooser(&self, component: u64) -> (usize, Vec<(u64, String)>, usize, bool) {
        let total = self
            .doc
            .components
            .iter()
            .filter(|c| c.id != component)
            .count();
        if !self.swap_picker_open || total == 0 {
            return (total, Vec::new(), 0, false);
        }
        let last_page = (total - 1) / SWAP_PAGE_SIZE;
        let page = self.swap_page_idx.min(last_page);
        let start = page * SWAP_PAGE_SIZE;
        let targets: Vec<(u64, String)> = self
            .doc
            .components
            .iter()
            .filter(|c| c.id != component)
            .skip(start)
            .take(SWAP_PAGE_SIZE)
            .map(|c| (c.id, c.name.clone()))
            .collect();
        let has_more = start + targets.len() < total;
        (total, targets, page, has_more)
    }

    /// Open/close the Swap chooser: chrome navigation like
    /// the component picker, so it finishes any inline edit
    /// first and a refusal leaves the chooser as it was.
    /// Closing resets the page; reopening starts at page one.
    pub(crate) fn toggle_swap_picker(&mut self, cx: &mut Context<Self>) {
        if !self.finish_inline_edit(cx) {
            return;
        }
        self.flush_active_field();
        self.swap_picker_open = !self.swap_picker_open;
        if !self.swap_picker_open {
            self.swap_page_idx = 0;
        }
        cx.notify();
    }

    /// Prev/Next for the Swap chooser, stepping from the
    /// effective (clamped) page it was rendered with. Only
    /// moves the rendered window — no document or selection
    /// change — so, like the override pager, it needs no
    /// inline-edit gate.
    pub(crate) fn step_swap_page(
        &mut self,
        forward: bool,
        effective_page: usize,
        cx: &mut Context<Self>,
    ) {
        self.swap_page_idx = if forward {
            effective_page.saturating_add(1)
        } else {
            effective_page.saturating_sub(1)
        };
        cx.notify();
    }

    /// The direct variant-list window the panel renders
    /// (PR33). At most [`VARIANT_PAGE_SIZE`]
    /// labels are built (the page window; earlier variants are
    /// skipped by position, never cloned), and the page clamps
    /// to the last valid window if variants were removed under
    /// a deep raw index. The stored page applies only while it
    /// belongs to this `(owner, component)`; a stale key reads
    /// as page one (render sync normally adopts the key first).
    pub(crate) fn variant_list_window(
        &self,
        owner: u64,
        component: u64,
        current: u64,
    ) -> VariantListWindow {
        let empty = VariantListWindow {
            total: 0,
            rows: Vec::new(),
            page: 0,
            has_more: false,
        };
        let Some(def) = self.doc.components.iter().find(|c| c.id == component) else {
            return empty;
        };
        let total = def.variants.len();
        if total == 0 {
            return empty;
        }
        let raw_page = if self.variant_page_key == Some((owner, component)) {
            self.variant_page_idx
        } else {
            0
        };
        let page = raw_page.min((total - 1) / VARIANT_PAGE_SIZE);
        let start = page * VARIANT_PAGE_SIZE;
        let rows: Vec<VariantRow> = def
            .variants
            .iter()
            .skip(start)
            .take(VARIANT_PAGE_SIZE)
            .map(|v| VariantRow {
                id: v.id,
                // Axis declaration order, not stored prop order:
                // reversed storage rendered identical rows for
                // distinct combos (Sol PR33 turn 3 P2).
                pairs: {
                    // Indexed lookup: ordering is linear in
                    // axes+props per row, not quadratic.
                    let by_name: std::collections::HashMap<&str, &str> = v
                        .props
                        .iter()
                        .map(|(name, value)| (name.as_str(), value.as_str()))
                        .collect();
                    let declared: std::collections::HashSet<&str> =
                        def.axes.iter().map(|axis| axis.name.as_str()).collect();
                    def.axes
                        .iter()
                        .filter_map(|axis| {
                            by_name
                                .get(axis.name.as_str())
                                .map(|value| (axis.name.clone(), value.to_string()))
                        })
                        .chain(
                            v.props
                                .iter()
                                .filter(|(name, _)| !declared.contains(name.as_str()))
                                .cloned(),
                        )
                        .collect()
                },
                is_current: v.id == current,
                is_default: v.id == def.default_variant,
            })
            .collect();
        let has_more = start + rows.len() < total;
        VariantListWindow {
            total,
            rows,
            page,
            has_more,
        }
    }

    /// Effective axis-selector page window (PR33): clamps a
    /// deep raw index to the last valid page, so every axis
    /// (selector + Add value) stays reachable by paging.
    pub(crate) fn axis_page_window(&self, total_axes: usize) -> (usize, usize, usize, bool) {
        if total_axes == 0 {
            return (0, 0, 0, false);
        }
        let page = self
            .axis_page_idx
            .min((total_axes - 1) / AXIS_SELECTOR_LIMIT);
        let start = page * AXIS_SELECTOR_LIMIT;
        let end = (start + AXIS_SELECTOR_LIMIT).min(total_axes);
        (page, start, end, end < total_axes)
    }

    /// Prev/Next for the axis selectors, stepping from the
    /// effective (clamped) page it was rendered with.
    pub(crate) fn step_axis_page(
        &mut self,
        forward: bool,
        effective_page: usize,
        cx: &mut Context<Self>,
    ) {
        self.axis_page_idx = if forward {
            effective_page.saturating_add(1)
        } else {
            effective_page.saturating_sub(1)
        };
        cx.notify();
    }

    /// Effective value-selector page window for one axis.
    pub(crate) fn value_page_window(
        &self,
        axis: &str,
        total_values: usize,
    ) -> (usize, usize, usize, bool) {
        if total_values == 0 {
            return (0, 0, 0, false);
        }
        let raw = self
            .axis_value_pages
            .iter()
            .find(|(name, _)| name == axis)
            .map(|(_, page)| *page)
            .unwrap_or(0);
        let page = raw.min((total_values - 1) / VARIANT_PAGE_SIZE);
        let start = page * VARIANT_PAGE_SIZE;
        let end = (start + VARIANT_PAGE_SIZE).min(total_values);
        (page, start, end, end < total_values)
    }

    pub(crate) fn step_value_page(
        &mut self,
        axis: String,
        forward: bool,
        effective_page: usize,
        cx: &mut Context<Self>,
    ) {
        let page = if forward {
            effective_page.saturating_add(1)
        } else {
            effective_page.saturating_sub(1)
        };
        if let Some(entry) = self
            .axis_value_pages
            .iter_mut()
            .find(|(name, _)| name == &axis)
        {
            entry.1 = page;
        } else {
            self.axis_value_pages.push((axis, page));
        }
        cx.notify();
    }

    /// Prev/Next for the variant list, stepping from the
    /// effective (clamped) page it was rendered with. Only
    /// moves the rendered window — no document or selection
    /// change — so, like the Swap pager, it needs no
    /// inline-edit gate.
    pub(crate) fn step_variant_page(
        &mut self,
        owner: u64,
        component: u64,
        forward: bool,
        effective_page: usize,
        cx: &mut Context<Self>,
    ) {
        self.variant_page_key = Some((owner, component));
        self.variant_page_idx = if forward {
            effective_page.saturating_add(1)
        } else {
            effective_page.saturating_sub(1)
        };
        cx.notify();
    }

    /// Variant section of the instance actions (§7.5/§13,
    /// PR33): one selector per axis (every value a segmented
    /// button, current value active; a value whose exact
    /// combination does not exist is a status-only no-op when
    /// clicked), the direct list of existing variants (paged,
    /// current active, default marked — every variant stays
    /// reachable in one click from its page, so sparse
    /// combinations are never a trap), and the Add axis /
    /// Add value / Duplicate variant / Remove variant
    /// affordances. Labels are display-truncated; the full
    /// combination is in the status line after a switch.
    pub(crate) fn render_variant_section(
        &self,
        owner: u64,
        component: u64,
        variant: u64,
        cx: &mut Context<Self>,
    ) -> Div {
        fn short(label: &str) -> String {
            const MAX: usize = 48;
            if label.chars().count() <= MAX {
                label.to_string()
            } else {
                let mut out: String = label.chars().take(MAX - 1).collect();
                out.push('…');
                out
            }
        }
        let mut section = div().flex().flex_col().gap_1();
        let Some(def) = self.doc.components.iter().find(|c| c.id == component) else {
            return section;
        };
        let variant_count = def.variants.len();
        let has_axes = !def.axes.is_empty();
        section = section.child(self.section_label(&format!(
            "Variant: {}",
            short(&self.variant_label(component, variant))
        )));
        // One selector per axis, values stacked full-width so
        // long value names stay readable in the narrow panel.
        // Rendering is bounded (AXIS_SELECTOR_LIMIT axes per
        // page, VARIANT_PAGE_SIZE values per axis, current
        // value always shown): axes page with Prev/Next so
        // every axis keeps its selector + Add value control.
        if let Some(current) = def.variants.iter().find(|v| v.id == variant) {
            let (axis_page, axis_start, axis_end, axis_has_more) =
                self.axis_page_window(def.axes.len());
            for (axis_idx, axis) in def
                .axes
                .iter()
                .enumerate()
                .skip(axis_start)
                .take(axis_end - axis_start)
            {
                let current_value = current
                    .props
                    .iter()
                    .find(|(name, _)| name == &axis.name)
                    .map(|(_, value)| value.as_str());
                section = section.child(self.section_label(&match current_value {
                    Some(value) => format!("{} — current: {value}", axis.name),
                    None => axis.name.clone(),
                }));
                let (value_page, value_start, value_end, value_has_more) =
                    self.value_page_window(&axis.name, axis.values.len());
                for value_idx in value_start..value_end {
                    let value = &axis.values[value_idx];
                    let active = current_value == Some(value.as_str());
                    let btn = self.wrapped_button(
                        format!("variant-axis-{axis_idx}-{value_idx}"),
                        value,
                        active,
                    );
                    let axis_name = axis.name.clone();
                    let axis_value = value.clone();
                    section = section.child(btn.on_click(cx.listener(move |this, _, _, cx| {
                        this.switch_selection_axis(axis_name.clone(), axis_value.clone(), cx);
                    })));
                }
                let axis_name = axis.name.clone();
                section = section.child(
                    self.wrapped_button(
                        format!("variant-add-value-{axis_idx}"),
                        &format!("+ Add value to {}", axis.name),
                        false,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.add_axis_value_selection(axis_name.clone(), cx);
                    })),
                );
                if value_page > 0 || value_has_more {
                    let prev = self.segmented(
                        format!("axis-values-prev-{axis_idx}"),
                        "← Prev values",
                        false,
                        value_page > 0,
                    );
                    let next = self.segmented(
                        format!("axis-values-next-{axis_idx}"),
                        "Next values →",
                        false,
                        value_has_more,
                    );
                    let axis_name_prev = axis.name.clone();
                    let axis_name_next = axis.name.clone();
                    section = section.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .child(if value_page > 0 {
                                prev.on_click(cx.listener(move |this, _, _, cx| {
                                    this.step_value_page(
                                        axis_name_prev.clone(),
                                        false,
                                        value_page,
                                        cx,
                                    );
                                }))
                            } else {
                                prev
                            })
                            .child(div().flex_1().text_xs().text_color(rgb(TEXT_MUTED)).child(
                                format!(
                                    "Values {}–{} of {}",
                                    value_start + 1,
                                    value_end,
                                    axis.values.len()
                                ),
                            ))
                            .child(if value_has_more {
                                next.on_click(cx.listener(move |this, _, _, cx| {
                                    this.step_value_page(
                                        axis_name_next.clone(),
                                        true,
                                        value_page,
                                        cx,
                                    );
                                }))
                            } else {
                                next
                            }),
                    );
                }
            }
            if axis_page > 0 || axis_has_more {
                let prev =
                    self.segmented("axis-prev".to_string(), "← Prev axes", false, axis_page > 0);
                let next =
                    self.segmented("axis-next".to_string(), "Next axes →", false, axis_has_more);
                section =
                    section.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .child(if axis_page > 0 {
                                prev.on_click(cx.listener(move |this, _, _, cx| {
                                    this.step_axis_page(false, axis_page, cx);
                                }))
                            } else {
                                prev
                            })
                            .child(div().flex_1().text_xs().text_color(rgb(TEXT_MUTED)).child(
                                format!(
                                    "Axes {}–{} of {}",
                                    axis_start + 1,
                                    axis_end,
                                    def.axes.len()
                                ),
                            ))
                            .child(if axis_has_more {
                                next.on_click(cx.listener(move |this, _, _, cx| {
                                    this.step_axis_page(true, axis_page, cx);
                                }))
                            } else {
                                next
                            }),
                    );
            }
        }
        // Direct list of existing variants (paged window).
        let VariantListWindow {
            total,
            rows,
            page,
            has_more,
        } = self.variant_list_window(owner, component, variant);
        section = section.child(self.section_label(&format!("Variants ({total})")));
        for VariantRow {
            id: row_variant,
            pairs,
            is_current,
            is_default,
        } in rows
        {
            // Full combination, wrapped: truncating sparse
            // labels made distinct variants indistinguishable.
            // The default marker is its own line, never part
            // of the (possibly long) combination text.
            let mut row = div()
                .id(format!("variant-{row_variant}"))
                .flex()
                .flex_col()
                .px_1()
                .py_1()
                .rounded_md()
                .bg(if is_current {
                    rgb(ACCENT)
                } else {
                    rgb(0x3f3f46)
                })
                .text_color(rgb(0xffffff))
                .text_xs();
            if pairs.is_empty() {
                row = row.child("Default".to_string());
            }
            for (axis, value) in pairs {
                // Name and value as separate elements: a flat
                // "axis: value" string collides when names or
                // values contain the delimiter.
                row = row
                    .child(div().text_color(rgb(TEXT_MUTED)).child(axis))
                    .child(div().pl_2().child(value));
            }
            if is_default {
                row = row.child(
                    div()
                        .text_color(rgb(TEXT_MUTED))
                        .child("default".to_string()),
                );
            }
            section = section.child(row.on_click(cx.listener(move |this, _, _, cx| {
                this.switch_selection_variant(row_variant, cx);
            })));
        }
        if page > 0 || has_more {
            let start = page * VARIANT_PAGE_SIZE;
            let shown = total.min(start + VARIANT_PAGE_SIZE) - start;
            let prev = self.segmented("variant-prev".to_string(), "← Prev", false, page > 0);
            let next = self.segmented("variant-next".to_string(), "Next →", false, has_more);
            section = section.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .child(if page > 0 {
                        prev.on_click(cx.listener(move |this, _, _, cx| {
                            this.step_variant_page(owner, component, false, page, cx);
                        }))
                    } else {
                        prev
                    })
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child(format!(
                                "Variants {}–{} of {total}",
                                start + 1,
                                start + shown
                            )),
                    )
                    .child(if has_more {
                        next.on_click(cx.listener(move |this, _, _, cx| {
                            this.step_variant_page(owner, component, true, page, cx);
                        }))
                    } else {
                        next
                    }),
            );
        }
        // Authoring affordances: Add axis always; Duplicate
        // needs an axis to vary; Remove needs a remaining
        // variant to reassign to (§9.2 last-variant rejection
        // is also enforced in the doc op).
        let duplicate_btn = self.segmented(
            "duplicate-variant".to_string(),
            "Duplicate variant",
            false,
            has_axes,
        );
        section = section.child(
            div()
                .flex()
                .flex_row()
                .gap_1()
                .child(
                    self.segmented("add-axis".to_string(), "Add axis", false, true)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.add_axis_selection(cx);
                        })),
                )
                .child(if has_axes {
                    duplicate_btn.on_click(cx.listener(|this, _, _, cx| {
                        this.duplicate_selection_variant(cx);
                    }))
                } else {
                    duplicate_btn
                }),
        );
        let remove_btn = self.segmented(
            "remove-variant".to_string(),
            "Remove this variant",
            false,
            variant_count > 1,
        );
        section = section.child(if variant_count > 1 {
            remove_btn.on_click(cx.listener(|this, _, _, cx| {
                this.remove_selection_variant(cx);
            }))
        } else {
            remove_btn
        });
        section
    }

    /// Instance actions (§13): Edit master / Detach / Reset
    /// overrides / variant selectors + list (PR33) / Swap to
    /// another component.
    pub(crate) fn render_instance_actions(
        &self,
        owner: u64,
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
        // Variants (§7.5/§13, PR33): axis selectors + direct
        // variant list + authoring affordances.
        section = section.child(self.render_variant_section(owner, component, variant, cx));
        // Bounded Swap chooser (Sol PR32): closed, this is the
        // ONE toggle control and no family name is cloned;
        // open, one page window of targets plus a pager. The
        // unbounded per-family button list is gone.
        let (swap_total, swap_targets, swap_page, swap_has_more) = self.swap_chooser(component);
        if swap_total > 0 {
            let open = self.swap_picker_open;
            section = section.child(
                self.segmented(
                    "swap-picker-toggle".to_string(),
                    &if open {
                        "Swap component (drops overrides) ▾".to_string()
                    } else {
                        format!("Swap component… ({swap_total})")
                    },
                    open,
                    true,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toggle_swap_picker(cx);
                })),
            );
            if open {
                let start = swap_page * SWAP_PAGE_SIZE;
                let shown = swap_targets.len();
                for (other, name) in swap_targets {
                    section = section.child(
                        self.segmented(format!("swap-{other}"), &format!("⇄ {name}"), false, true)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.swap_selection_component(other, cx);
                            })),
                    );
                }
                if swap_page > 0 || swap_has_more {
                    let prev =
                        self.segmented("swap-prev".to_string(), "← Prev", false, swap_page > 0);
                    let next =
                        self.segmented("swap-next".to_string(), "Next →", false, swap_has_more);
                    section = section.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .child(if swap_page > 0 {
                                prev.on_click(cx.listener(move |this, _, _, cx| {
                                    this.step_swap_page(false, swap_page, cx);
                                }))
                            } else {
                                prev
                            })
                            .child(div().flex_1().text_xs().text_color(rgb(TEXT_MUTED)).child(
                                format!("Targets {}–{} of {swap_total}", start + 1, start + shown),
                            ))
                            .child(if swap_has_more {
                                next.on_click(cx.listener(move |this, _, _, cx| {
                                    this.step_swap_page(true, swap_page, cx);
                                }))
                            } else {
                                next
                            }),
                    );
                }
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
    // field activation via activate_field. The override and
    // Swap Prev/Next pagers only move the rendered page
    // window — no document or selection change — so they
    // need no gate; the Swap chooser toggle does gate
    // (toggle_swap_picker).
    // No handler mutates or navigates over a pending buffer.
    pub(crate) fn render_properties(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        // Observe the selection before building anything: a
        // changed instance owner invalidates the stored
        // override pages (A → B → A starts A at page one).
        self.sync_override_pagination();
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
                // Borrow the selected node (Sol PR32): the
                // panel reads only this node's own fields, so
                // cloning it would copy the entire expanded
                // subtree — every descendant node and string —
                // on every render of a large instance/cache
                // frame, before pagination even applies.
                let Some(node) = self.doc.find(sel) else {
                    return panel;
                };
                // Resolve the selected cache node ONCE per
                // render (Sol PR32): `(owner, path)` answers
                // is-cache, the owning instance, and every
                // per-field override marker below (Layout /
                // Text / FontSize / Fill) — each marker check
                // previously re-walked the document, past any
                // large earlier subtree, to re-derive the same
                // path. `None` is a plain node or an instance
                // root (its owner is itself).
                let selected_override = self.doc.cache_override_path(sel);
                let is_cache = selected_override.is_some();
                let owner = match &selected_override {
                    Some((owner, _)) => Some(*owner),
                    None if node.instance.is_some() => Some(sel),
                    None => None,
                };
                // Owned scalars for everything read after the
                // Component section (Sol PR32): appending the
                // override sections takes `&mut self` (the
                // retained target index), so the `node` borrow
                // must end before that call — kind/fill are
                // `Copy` and the instance identity is three
                // words, never a subtree clone. The sizing /
                // layout rows above the Component section are
                // the borrow's last uses.
                let node_kind = node.kind;
                let node_fill = node.fill;
                let node_instance = node
                    .instance
                    .as_ref()
                    .map(|inst| (inst.component, inst.variant, inst.overrides.len()));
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
                        .child(self.sizing_row(node, true, cx))
                        .child(self.sizing_row(node, false, cx));
                }
                // Layout: plain/instance-root layout is master or
                // node intent; a plain cache frame's layout fields
                // write a Layout override (§7.1). A nested instance
                // cache node is a boundary — no layout section.
                if node.kind == NodeKind::Frame && node.instance.is_none() {
                    panel = panel.child(self.layout_section(node, cx));
                    if is_cache
                        && self.cache_field_overridden_at(
                            selected_override.as_ref(),
                            OverrideKind::Layout,
                        )
                    {
                        panel = panel.child(self.override_reset_row(
                            OverrideKind::Layout,
                            "Layout",
                            cx,
                        ));
                    }
                }
                // Components: instance identity + actions, cache
                // override context, or create-from-frame.
                if node_instance.is_some()
                    || is_cache
                    || node_kind == NodeKind::Frame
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
                    if let Some((nested_component, _, _)) = node_instance {
                        // Nested instance (Sol PR32 P3): the canvas
                        // status advertises Edit master from
                        // Properties — render that action for the
                        // NESTED component/variant here, not only
                        // the outer instance's.
                        let nested_name = self.component_name(nested_component);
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
                } else if let Some((component, variant, override_count)) = node_instance {
                    let comp_name = self.component_name(component);
                    panel = panel
                        .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(format!(
                            "◈ Instance of {comp_name} · {override_count} override(s)"
                        )))
                        .child(self.render_instance_actions(
                            sel,
                            component,
                            variant,
                            override_count,
                            cx,
                        ));
                    panel = self.append_override_sections(panel, sel, cx);
                } else if node_kind == NodeKind::Frame {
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
                if node_kind == NodeKind::Text && node_instance.is_none() {
                    panel = panel.child(self.labeled_field("Text", FieldId::Text, cx));
                    if is_cache
                        && self.cache_field_overridden_at(
                            selected_override.as_ref(),
                            OverrideKind::Text,
                        )
                    {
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
                    if is_cache
                        && self.cache_field_overridden_at(
                            selected_override.as_ref(),
                            OverrideKind::FontSize,
                        )
                    {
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
                    let current = node_fill == color;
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
                if is_cache
                    && self
                        .cache_field_overridden_at(selected_override.as_ref(), OverrideKind::Fill)
                {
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
                let Some(node) = self.doc.master_node_ref(component, variant, sel) else {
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
                    .child(self.sizing_row(node, true, cx))
                    .child(self.sizing_row(node, false, cx));
                if node.kind == NodeKind::Frame && node.instance.is_none() {
                    panel = panel.child(self.layout_section(node, cx));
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
