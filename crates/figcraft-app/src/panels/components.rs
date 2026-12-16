//! Component picker (left panel section) and master-edit banner
//! (RFC 0002 §13, PR31): list definitions with instance counts,
//! insert instance, edit master, rename, delete with the
//! detach-all-or-cancel choice (D5).

#[allow(unused_imports)]
use crate::*;
use gpui::TestSupportExt;

impl CraftApp {
    fn picker_button(
        &self,
        id: String,
        label: &str,
        cx: &mut Context<Self>,
        action: impl Fn(&mut CraftApp, &mut Window, &mut Context<CraftApp>) + 'static,
    ) -> impl IntoElement {
        div()
            .id(id)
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
            .on_click(cx.listener(move |this, _ev: &ClickEvent, window, cx| {
                action(this, window, cx);
            }))
            .test_support()
    }

    /// Components section under Layers. Always rendered when the
    /// picker is open; management actions are disabled inside
    /// master-edit (delete/rename/insert happen from the canvas,
    /// §9.1), Edit master still pushes a nested level.
    pub(crate) fn render_components_picker(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.picker_open {
            return None;
        }
        let mut section = div()
            .flex()
            .flex_col()
            .gap_1()
            .px_2()
            .py_2()
            .border_t_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .text_sm()
                    .text_color(rgb(TEXT))
                    .child("Components".to_string())
                    .child(format!("{}", self.doc.components.len())),
            );
        if self.doc.components.is_empty() {
            section = section.child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(
                "No components yet — select a frame, then Component in the toolbar.".to_string(),
            ));
            return Some(section);
        }
        if self.in_master() {
            section = section.child(
                div()
                    .text_xs()
                    .text_color(rgb(TEXT_MUTED))
                    .child("Exit master edit to insert, rename, or delete.".to_string()),
            );
        }
        // In master mode the banner owns the rename field for the
        // current component; rendering it here too would duplicate
        // the element id and focus handle in one frame.
        let renaming = if !self.in_master() && self.active_field == Some(FieldId::ComponentName) {
            self.fields[FieldId::ComponentName.idx()].target
        } else {
            None
        };
        let mut list = div()
            .id("components-list")
            .flex()
            .flex_col()
            .gap_1()
            .max_h(px(260.0))
            .overflow_y_scroll();
        for def in self.doc.components.clone() {
            let component = def.id;
            let variant = def.default_variant;
            let count = self.doc.component_instance_count(component);
            let mut row = div()
                .flex()
                .flex_col()
                .gap_1()
                .p_1()
                .rounded_md()
                .bg(rgb(BG_FIELD))
                .border_1()
                .border_color(rgb(BORDER));
            if renaming == Some(component) {
                row = row.child(self.field(FieldId::ComponentName, def.name.clone(), cx));
            } else {
                row = row.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(0xa855f7))
                                .child("◈".to_string()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_sm()
                                .text_color(rgb(TEXT))
                                .truncate()
                                .child(def.name.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(TEXT_MUTED))
                                .child(format!("{count} inst")),
                        ),
                );
            }
            row = row.child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap_1()
                    .child(self.picker_button(
                        format!("comp-insert-{component}"),
                        "Insert",
                        cx,
                        move |app, _window, cx| {
                            app.flush_active_field();
                            app.insert_instance_of(component, cx);
                        },
                    ))
                    .child(self.picker_button(
                        format!("comp-edit-{component}"),
                        "Edit master",
                        cx,
                        move |app, _window, cx| {
                            app.enter_master(component, variant, cx);
                        },
                    ))
                    .child(self.picker_button(
                        format!("comp-rename-{component}"),
                        "Rename",
                        cx,
                        move |app, window, cx| {
                            if app.in_master() {
                                app.status = "Exit master edit to rename components".to_string();
                                cx.notify();
                            } else {
                                app.activate_component_rename(component, window, cx);
                            }
                        },
                    ))
                    .child(self.picker_button(
                        format!("comp-delete-{component}"),
                        "Delete",
                        cx,
                        move |app, _window, cx| {
                            app.flush_active_field();
                            app.request_delete_component(component, cx);
                        },
                    )),
            );
            if self.pending_delete_component == Some(component) {
                row = row
                    .child(div().text_xs().text_color(rgb(0xf59e0b)).child(format!(
                        "Delete '{}'? {count} instance(s) will be detached into plain frames.",
                        def.name
                    )))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_1()
                            .child(self.picker_button(
                                format!("comp-delete-confirm-{component}"),
                                "Detach all & delete",
                                cx,
                                move |app, _window, cx| {
                                    if app.in_master() {
                                        app.status =
                                            "Exit master edit to delete components".to_string();
                                        cx.notify();
                                    } else {
                                        app.delete_component_action(component, true, cx);
                                    }
                                },
                            ))
                            .child(self.picker_button(
                                format!("comp-delete-cancel-{component}"),
                                "Cancel",
                                cx,
                                move |app, _window, cx| {
                                    app.cancel_delete_component(cx);
                                },
                            )),
                    );
            }
            list = list.child(row);
        }
        section = section.child(list);
        Some(section)
    }

    /// Master-edit banner (§9.1): breadcrumb of the edit stack,
    /// rename-current affordance, and the exit button.
    pub(crate) fn render_master_banner(&self, cx: &mut Context<Self>) -> Option<Div> {
        let (component, variant) = self.master_target()?;
        let breadcrumb = self
            .master_stack
            .iter()
            .map(|frame| {
                format!(
                    "{} / {}",
                    self.component_name(frame.component),
                    self.variant_label(frame.component, frame.variant)
                )
            })
            .collect::<Vec<_>>()
            .join("  ›  ");
        let renaming_current = self.active_field == Some(FieldId::ComponentName)
            && self.fields[FieldId::ComponentName.idx()].target == Some(component);
        let mut banner = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_3()
            .h(px(40.0))
            .flex_shrink_0()
            .bg(rgb(0x3b2d54))
            .border_b_1()
            .border_color(rgb(0xa855f7))
            .text_sm()
            .text_color(rgb(TEXT))
            .child(
                div()
                    .text_color(rgb(0xc084fc))
                    .child("◈ Master edit".to_string()),
            )
            .child(div().flex_1().truncate().child(breadcrumb));
        if renaming_current {
            banner = banner.child(div().w(px(220.0)).child(self.field(
                FieldId::ComponentName,
                self.component_name(component),
                cx,
            )));
        } else {
            banner = banner.child(self.picker_button(
                "master-rename".to_string(),
                "Rename component",
                cx,
                move |app, window, cx| {
                    app.activate_component_rename(component, window, cx);
                },
            ));
        }
        banner = banner
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(TEXT_MUTED))
                    .child("Instances update on each edit".to_string()),
            )
            .child(self.picker_button(
                "master-exit".to_string(),
                if self.master_stack.len() > 1 {
                    "Exit to parent master"
                } else {
                    "Exit master (Esc)"
                },
                cx,
                move |app, _window, cx| {
                    app.exit_master(cx);
                },
            ));
        let _ = variant;
        Some(banner)
    }
}
