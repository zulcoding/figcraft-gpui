#[allow(unused_imports)]
use crate::*;
use gpui::TestSupportExt;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActionKind {
    Save,
    Load,
    ExportSvg,
    ExportPng,
    CycleExportScale,
    ToggleExportBg,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    Delete,
    CreateComponent,
    ToggleComponents,
}

impl CraftApp {
    pub(crate) fn tool_button(&self, tool: Tool, cx: &mut Context<Self>) -> impl IntoElement {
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
            .test_support()
    }
    pub(crate) fn action_button(
        &self,
        label: &str,
        action: ActionKind,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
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
            .test_support()
    }
    pub(crate) fn do_action(&mut self, action: ActionKind, cx: &mut Context<Self>) {
        // Chrome actions mid-edit commit the session first, so e.g.
        // Delete/Save/Export act on committed text, never a stale doc.
        if self.text_edit.is_some()
            && !matches!(
                action,
                ActionKind::ZoomIn | ActionKind::ZoomOut | ActionKind::ZoomReset
            )
            && !self.commit_text_edit(cx)
        {
            // Refused commit (caps): the session stays open and
            // the action does not run over uncommitted text.
            cx.notify();
            return;
        }
        if !matches!(
            action,
            ActionKind::ZoomIn | ActionKind::ZoomOut | ActionKind::ZoomReset
        ) {
            self.flush_active_field();
        }
        match action {
            ActionKind::Save => self.save(cx),
            ActionKind::Load => self.load(cx),
            ActionKind::ExportSvg => self.export_svg(cx),
            ActionKind::ExportPng => self.export_png(cx),
            ActionKind::CycleExportScale => {
                self.export_scale = match self.export_scale {
                    1.0 => 2.0,
                    2.0 => 3.0,
                    _ => 1.0,
                };
                self.status = format!("PNG export scale {}x", self.export_scale);
                cx.notify();
            }
            ActionKind::ToggleExportBg => {
                self.export_solid_bg = !self.export_solid_bg;
                self.status = if self.export_solid_bg {
                    "PNG background: solid white".into()
                } else {
                    "PNG background: transparent".into()
                };
                cx.notify();
            }
            ActionKind::ZoomIn => self.zoom_centered(1.25, cx),
            ActionKind::ZoomOut => self.zoom_centered(0.8, cx),
            ActionKind::ZoomReset => {
                self.zoom = 1.0;
                self.pan = (40.0, 20.0);
                self.status = "Zoom 100%".to_string();
                cx.notify();
            }
            ActionKind::Delete => self.delete_selection(cx),
            ActionKind::CreateComponent => self.create_component_selection(cx),
            ActionKind::ToggleComponents => {
                self.picker_open = !self.picker_open;
                self.status = if self.picker_open {
                    "Component picker open (below Layers)".to_string()
                } else {
                    "Component picker closed".to_string()
                };
                cx.notify();
            }
        }
    }
    pub(crate) fn render_toolbar(&self, cx: &mut Context<Self>) -> Div {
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
            .child(div().w(px(8.0)))
            .child(self.action_button("Component", ActionKind::CreateComponent, cx))
            .child(self.action_button("Components", ActionKind::ToggleComponents, cx))
            .child(div().flex_1())
            .child(self.action_button("Save", ActionKind::Save, cx))
            .child(self.action_button("Load", ActionKind::Load, cx))
            .child(self.action_button("Export SVG", ActionKind::ExportSvg, cx))
            .child(self.action_button("Export PNG", ActionKind::ExportPng, cx))
            .child(self.action_button(
                &format!("{}x", self.export_scale),
                ActionKind::CycleExportScale,
                cx,
            ))
            .child(self.action_button(
                if self.export_solid_bg {
                    "BG Solid"
                } else {
                    "BG Alpha"
                },
                ActionKind::ToggleExportBg,
                cx,
            ))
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
}
