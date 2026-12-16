#[allow(unused_imports)]
use crate::*;

pub(crate) const DOC_FILE: &str = "document.craft.json";
pub(crate) const SVG_FILE: &str = "document.svg";
pub(crate) const PNG_FILE: &str = "document.png";

impl CraftApp {
    pub(crate) fn doc_path() -> PathBuf {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(DOC_FILE)
    }
    pub(crate) fn svg_path() -> PathBuf {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(SVG_FILE)
    }
    pub(crate) fn save(&mut self, cx: &mut Context<Self>) {
        if !self.relayout(cx) {
            // Status already explains the refusal; do not touch
            // the file or claim a save over stale cache.
            cx.notify();
            return;
        }
        let path = Self::doc_path();
        let measurer = self.measurer(cx);
        match self.doc.save_with(&path, &measurer) {
            Ok(()) => self.status = format!("Saved to {}", path.display()),
            Err(e) => self.status = format!("Save failed: {e}"),
        }
        cx.notify();
    }
    pub(crate) fn load(&mut self, cx: &mut Context<Self>) {
        let path = Self::doc_path();
        match Document::load(&path) {
            Ok(doc) => {
                self.doc = doc;
                // Editor state belongs to the old document.
                self.master_stack.clear();
                self.master_selection.clear();
                self.pending_delete_component = None;
                if let Some(id) = self.active_field.take() {
                    self.fields[id.idx()].active = false;
                    self.fields[id.idx()].target = None;
                }
                self.text_edit = None;
                self.drag = Drag::None;
                // First paint must show resolved geometry (RFC §8.4).
                let resolved = self.relayout(cx);
                self.selection.clear();
                self.history = History::new();
                if resolved {
                    self.status = format!("Loaded {}", path.display());
                }
            }
            Err(e) => self.status = format!("Load failed ({}): {e}", path.display()),
        }
        cx.notify();
    }
    pub(crate) fn png_path() -> PathBuf {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(PNG_FILE)
    }
    pub(crate) fn export_svg(&mut self, cx: &mut Context<Self>) {
        // Export reads materialized resolved rects, never re-layouts
        // with a different measurer (RFC §7).
        if !self.relayout(cx) {
            cx.notify();
            return;
        }
        let path = Self::svg_path();
        let (svg, scope) = if self.selection.is_empty() || self.in_master() {
            (self.doc.to_svg(), "document")
        } else {
            match self.doc.to_svg_selection(&self.selection) {
                Some(s) => (s, "selection"),
                None => (self.doc.to_svg(), "document"),
            }
        };
        match std::fs::write(&path, svg) {
            Ok(()) => self.status = format!("Exported SVG ({scope}) to {}", path.display()),
            Err(e) => self.status = format!("SVG export failed: {e}"),
        }
        cx.notify();
    }
    /// PNG export at the toolbar scale (1x/2x/3x) and background
    /// (transparent/solid white); selection/frame if selected.
    pub(crate) fn export_png(&mut self, cx: &mut Context<Self>) {
        if !self.relayout(cx) {
            cx.notify();
            return;
        }
        let path = Self::png_path();
        let options = figcraft_export::PngOptions::new(self.export_scale).with_background(
            if self.export_solid_bg {
                figcraft_export::Background::Solid(Color::rgb(255, 255, 255))
            } else {
                figcraft_export::Background::Transparent
            },
        );
        let (result, scope) = if self.selection.is_empty() || self.in_master() {
            (
                figcraft_export::write_png(&self.doc, &path, options),
                "document",
            )
        } else {
            (
                figcraft_export::write_png_selection(&self.doc, &self.selection, &path, options),
                "selection",
            )
        };
        match result {
            Ok(()) => {
                self.status = format!(
                    "Exported PNG ({scope}, {}x) to {}",
                    self.export_scale,
                    path.display()
                )
            }
            Err(e) => self.status = format!("PNG export failed: {e}"),
        }
        cx.notify();
    }
}
