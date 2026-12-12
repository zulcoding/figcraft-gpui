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
        let path = Self::doc_path();
        match self.doc.save(&path) {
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
                self.selection.clear();
                self.history = History::new();
                self.status = format!("Loaded {}", path.display());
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
        let path = Self::svg_path();
        match std::fs::write(&path, self.doc.to_svg()) {
            Ok(()) => self.status = format!("Exported SVG to {}", path.display()),
            Err(e) => self.status = format!("SVG export failed: {e}"),
        }
        cx.notify();
    }
    /// PNG export at the default 2x scale, transparent background
    /// (figcraft-export::PngOptions::default), to document.png.
    pub(crate) fn export_png(&mut self, cx: &mut Context<Self>) {
        let path = Self::png_path();
        match figcraft_export::write_png(&self.doc, &path, figcraft_export::PngOptions::default()) {
            Ok(()) => self.status = format!("Exported PNG (2x) to {}", path.display()),
            Err(e) => self.status = format!("PNG export failed: {e}"),
        }
        cx.notify();
    }
}
