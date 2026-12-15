//! PNG export for Figcraft-GPUI: document -> SVG (figcraft-doc) ->
//! resvg/usvg -> tiny-skia pixmap -> PNG bytes.
//!
//! This crate exists to isolate the resvg/tiny-skia dependency graph:
//! `figcraft-doc` stays pure and dependency-light, and the GPUI app
//! depends on this crate only for the export trigger.
//!
//! Text nodes are rendered with system fonts (usvg `FontdbResolver::
//! system`, resvg `text` + `system-fonts` features). The SVG carries
//! no `font-family`, so the platform default sans font is used; on a
//! machine with no fonts installed, text renders blank rather than
//! erroring. Frame clipping parity with canvas/SVG comes from the
//! `<clipPath>` elements `figcraft-doc` already emits.

use std::fmt;
use std::path::Path;

use figcraft_doc::{Color, Document};
use resvg::usvg;

/// Largest output dimension (per side) we will allocate.
pub const MAX_DIMENSION: u32 = 16_384;
/// Largest total pixel count we will allocate (64 megapixels).
pub const MAX_PIXELS: u64 = 64 * 1024 * 1024;
/// Largest accepted scale factor (1x/2x/3x are the intended uses).
pub const MAX_SCALE: f32 = 8.0;

/// PNG background: leave the pixmap transparent, or fill it first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Background {
    Transparent,
    Solid(Color),
}

/// Options for [`export_png`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PngOptions {
    /// Scale factor relative to SVG points (1.0, 2.0, 3.0, ...).
    pub scale: f32,
    pub background: Background,
}

impl Default for PngOptions {
    /// 2x, transparent — the app's Ctrl+Shift+E default.
    fn default() -> Self {
        Self {
            scale: 2.0,
            background: Background::Transparent,
        }
    }
}

impl PngOptions {
    pub fn new(scale: f32) -> Self {
        Self {
            scale,
            background: Background::Transparent,
        }
    }
    pub fn with_background(mut self, background: Background) -> Self {
        self.background = background;
        self
    }
}

/// Typed export failures; export never panics on bad input.
#[derive(Debug)]
pub enum ExportError {
    /// Document has no nodes, so there is nothing to render.
    EmptyDocument,
    /// Scale was non-finite, <= 0, or above [`MAX_SCALE`].
    InvalidScale(f32),
    /// Scaled dimensions are zero or above the allocation caps.
    InvalidDimensions { width: u32, height: u32 },
    /// usvg rejected the generated SVG (should not happen for
    /// figcraft-doc output; kept typed instead of unwrapping).
    SvgParse(String),
    /// tiny-skia failed to encode the pixmap as PNG.
    Encode(String),
    /// Writing the PNG file failed.
    Io(std::io::Error),
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExportError::EmptyDocument => write!(f, "document is empty, nothing to export"),
            ExportError::InvalidScale(s) => {
                write!(
                    f,
                    "invalid PNG scale {s} (must be finite, > 0, <= {MAX_SCALE})"
                )
            }
            ExportError::InvalidDimensions { width, height } => {
                write!(f, "invalid PNG dimensions {width}x{height}")
            }
            ExportError::SvgParse(e) => write!(f, "SVG parse failed: {e}"),
            ExportError::Encode(e) => write!(f, "PNG encode failed: {e}"),
            ExportError::Io(e) => write!(f, "PNG write failed: {e}"),
        }
    }
}

impl std::error::Error for ExportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ExportError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for ExportError {
    fn from(e: std::io::Error) -> Self {
        ExportError::Io(e)
    }
}

/// Render the whole document to PNG bytes.
///
/// Output size is the SVG size (content bounds + 40pt padding, as in
/// SVG export) multiplied by `options.scale`, rounded up.
pub fn export_png(doc: &Document, options: PngOptions) -> Result<Vec<u8>, ExportError> {
    if doc.content_bounds().is_none() {
        return Err(ExportError::EmptyDocument);
    }
    export_svg_to_png(&doc.to_svg(), options)
}

/// Render the whole document and write it to `path` as PNG.
pub fn write_png(doc: &Document, path: &Path, options: PngOptions) -> Result<(), ExportError> {
    let bytes = export_png(doc, options)?;
    std::fs::write(path, bytes)?;
    Ok(())
}

/// PNG of only the selected roots (frame/selection export, exact bbox).
pub fn export_png_selection(
    doc: &Document,
    ids: &[u64],
    options: PngOptions,
) -> Result<Vec<u8>, ExportError> {
    let svg = doc
        .to_svg_selection(ids)
        .ok_or(ExportError::EmptyDocument)?;
    export_svg_to_png(&svg, options)
}
pub fn write_png_selection(
    doc: &Document,
    ids: &[u64],
    path: &Path,
    options: PngOptions,
) -> Result<(), ExportError> {
    std::fs::write(path, export_png_selection(doc, ids, options)?)?;
    Ok(())
}

/// Render an SVG string to PNG bytes. Exposed for tests and for
/// callers that already have SVG; document export goes through
/// [`export_png`].
pub fn export_svg_to_png(svg: &str, options: PngOptions) -> Result<Vec<u8>, ExportError> {
    let scale = options.scale;
    if !scale.is_finite() || scale <= 0.0 || scale > MAX_SCALE {
        return Err(ExportError::InvalidScale(scale));
    }
    let opt = usvg::Options {
        font_family: "sans-serif".to_string(),
        ..Default::default()
    };
    // System fonts so <text> nodes render; no fonts => blank text,
    // not an error (documented in the crate docs above).
    // FontdbResolver::system() alone leaves generic families unset,
    // so "sans-serif" would not resolve; set them to the first
    // installed candidate (Noto/DejaVu/Liberation on Linux).
    // Font database scanned once per process (PR15: rescan per export
    // was a PNG hotspot); clones share face data.
    static FONTDB: std::sync::OnceLock<usvg::fontdb::Database> = std::sync::OnceLock::new();
    let font_resolver = usvg::FontdbResolver::new(|| {
        FONTDB
            .get_or_init(|| {
                let mut db = usvg::fontdb::Database::new();
                db.load_system_fonts();
                let installed: Vec<String> = db
                    .faces()
                    .flat_map(|face| face.families.iter().map(|(name, _)| name.clone()))
                    .collect();
                let pick = |candidates: &[&str]| {
                    candidates
                        .iter()
                        .find(|c| installed.iter().any(|name| name == *c))
                        .map(|c| c.to_string())
                        .or_else(|| installed.first().cloned())
                };
                if let Some(sans) = pick(&["Noto Sans", "DejaVu Sans", "Liberation Sans", "Arial"])
                {
                    db.set_sans_serif_family(sans);
                }
                if let Some(serif) = pick(&["Noto Serif", "DejaVu Serif", "Liberation Serif"]) {
                    db.set_serif_family(serif);
                }
                db
            })
            .clone()
    });
    let resolvers = usvg::Resolvers {
        font: &font_resolver,
        ..usvg::Resolvers::default()
    };
    let tree = usvg::Tree::from_data(svg.as_bytes(), &opt, &resolvers)
        .map_err(|e| ExportError::SvgParse(e.to_string()))?;

    let size = tree.size();
    let width = (size.width() * scale).ceil();
    let height = (size.height() * scale).ceil();
    if !(width >= 1.0 && height >= 1.0)
        || width > MAX_DIMENSION as f32
        || height > MAX_DIMENSION as f32
        || (width as u64) * (height as u64) > MAX_PIXELS
    {
        return Err(ExportError::InvalidDimensions {
            width: width.max(0.0) as u32,
            height: height.max(0.0) as u32,
        });
    }
    let (width, height) = (width as u32, height as u32);

    let mut pixmap = tiny_skia::Pixmap::new(width, height)
        .ok_or(ExportError::InvalidDimensions { width, height })?;
    if let Background::Solid(c) = options.background {
        pixmap.fill(tiny_skia::Color::from_rgba8(c.r, c.g, c.b, c.a));
    }
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    pixmap
        .encode_png()
        .map_err(|e| ExportError::Encode(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use figcraft_doc::NodeKind;

    fn decode(bytes: &[u8]) -> tiny_skia::Pixmap {
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "PNG magic bytes");
        tiny_skia::Pixmap::decode_png(bytes).expect("decode exported PNG")
    }

    fn pixel(pixmap: &tiny_skia::Pixmap, x: u32, y: u32) -> (u8, u8, u8, u8) {
        let p = pixmap.pixel(x, y).expect("pixel in bounds");
        // Premultiplied; our test colours are opaque or transparent,
        // so channels read back directly.
        (p.red(), p.green(), p.blue(), p.alpha())
    }

    /// Doc with one blue rect at (0,0) 100x50. SVG size is therefore
    /// 180x130 (content + 40pt padding each side); the rect occupies
    /// pixels (40..140, 40..90) at 1x.
    fn rect_doc() -> Document {
        let mut doc = Document::new();
        doc.create(NodeKind::Rectangle, 0.0, 0.0, 100.0, 50.0);
        doc
    }

    #[test]
    fn png_magic_and_dimensions_1x_2x_3x() {
        let doc = rect_doc();
        for (scale, w, h) in [(1.0, 180, 130), (2.0, 360, 260), (3.0, 540, 390)] {
            let bytes = export_png(&doc, PngOptions::new(scale)).unwrap();
            let pixmap = decode(&bytes);
            assert_eq!((pixmap.width(), pixmap.height()), (w, h), "scale {scale}");
        }
    }

    #[test]
    fn png_pixel_colours_inside_and_outside_shape() {
        let doc = rect_doc();
        let bytes = export_png(&doc, PngOptions::new(1.0)).unwrap();
        let pixmap = decode(&bytes);
        // Centre of the rect: default rectangle fill #3b82f6, opaque.
        assert_eq!(pixel(&pixmap, 90, 65), (0x3b, 0x82, 0xf6, 255));
        // Padding corner: transparent background by default.
        assert_eq!(pixel(&pixmap, 2, 2), (0, 0, 0, 0));
    }

    #[test]
    fn png_solid_background_fills_padding() {
        let doc = rect_doc();
        let options =
            PngOptions::new(1.0).with_background(Background::Solid(Color::rgb(255, 255, 255)));
        let pixmap = decode(&export_png(&doc, options).unwrap());
        assert_eq!(pixel(&pixmap, 2, 2), (255, 255, 255, 255));
        assert_eq!(pixel(&pixmap, 90, 65), (0x3b, 0x82, 0xf6, 255));
    }

    #[test]
    fn png_frame_clipping_parity() {
        // Frame 0,0 100x100 with a blue child spilling to 200,200.
        // Content bounds include the spill, so SVG is 280x280 with the
        // frame at pixels 40..140. Inside frame over child = blue;
        // spill area outside frame must NOT be blue (clipPath parity
        // with canvas/SVG).
        let mut doc = Document::new();
        let frame = doc.create(NodeKind::Frame, 0.0, 0.0, 100.0, 100.0);
        doc.create_child(frame, NodeKind::Rectangle, 50.0, 50.0, 150.0, 150.0)
            .unwrap();
        let pixmap = decode(&export_png(&doc, PngOptions::new(1.0)).unwrap());
        assert_eq!((pixmap.width(), pixmap.height()), (280, 280));
        assert_eq!(
            pixel(&pixmap, 120, 120),
            (0x3b, 0x82, 0xf6, 255),
            "inside frame"
        );
        assert_eq!(
            pixel(&pixmap, 200, 120),
            (0, 0, 0, 0),
            "clipped spill right"
        );
        assert_eq!(
            pixel(&pixmap, 120, 200),
            (0, 0, 0, 0),
            "clipped spill below"
        );
    }

    #[test]
    fn png_empty_document_and_invalid_scale_error() {
        let empty = Document::new();
        assert!(matches!(
            export_png(&empty, PngOptions::default()),
            Err(ExportError::EmptyDocument)
        ));
        let doc = rect_doc();
        for scale in [0.0, -1.0, f32::NAN, f32::INFINITY, MAX_SCALE + 1.0] {
            assert!(
                matches!(
                    export_png(&doc, PngOptions::new(scale)),
                    Err(ExportError::InvalidScale(_))
                ),
                "scale {scale}"
            );
        }
    }

    #[test]
    fn png_text_renders_non_blank_with_system_fonts() {
        // Large text so glyph pixels are unambiguous. Requires a
        // system font (present on this VM and GitHub ubuntu runners);
        // with no fonts usvg renders text blank, which is exactly
        // what this test guards against regressing silently.
        let mut doc = Document::new();
        let text = doc.create(NodeKind::Text, 0.0, 0.0, 400.0, 80.0);
        doc.set_text(text, "Hello PNG");
        if let Some(node) = doc.find_mut(text) {
            node.font_size = 64.0;
        }
        let pixmap = decode(&export_png(&doc, PngOptions::new(1.0)).unwrap());
        let painted = pixmap.pixels().iter().filter(|p| p.alpha() > 0).count();
        assert!(painted > 100, "expected glyph pixels, got {painted}");
    }
    #[test]
    fn png_selection_exact_bbox_and_scales() {
        let mut doc = Document::new();
        let frame = doc.create(NodeKind::Frame, 100.0, 80.0, 200.0, 120.0);
        doc.create_child(frame, NodeKind::Rectangle, 120.0, 100.0, 50.0, 40.0);
        doc.create(NodeKind::Rectangle, 900.0, 900.0, 50.0, 50.0);
        for (scale, w, h) in [(1.0, 200, 120), (2.0, 400, 240), (3.0, 600, 360)] {
            let p = decode(&export_png_selection(&doc, &[frame], PngOptions::new(scale)).unwrap());
            assert_eq!((p.width(), p.height()), (w, h), "scale {scale}");
        }
        let svg = doc.to_svg_selection(&[frame]).unwrap();
        assert!(svg.contains("viewBox=\"100.0 80.0 200.0 120.0\""), "{svg}");
        assert!(matches!(
            export_png_selection(&doc, &[9999], PngOptions::new(1.0)),
            Err(ExportError::EmptyDocument)
        ));
        // Solid bg fills corners; transparent does not.
        let solid = decode(
            &export_png_selection(
                &doc,
                &[frame],
                PngOptions::new(1.0).with_background(Background::Solid(Color::rgb(255, 255, 255))),
            )
            .unwrap(),
        );
        assert_eq!(pixel(&solid, 199, 119).3, 255);
    }
}
