//! Pure-Rust document model for the Figcraft-GPUI MVP.
//!
//! Deliberately has no dependency on GPUI (or any UI crate) so the model,
//! hit-testing, undo/redo, serialization and SVG export can be tested
//! without a window.

mod align;
mod color;
mod document;
mod edit;
mod geom;
mod handles;
mod history;
mod node;
mod svg;

pub use align::{selection_bbox, snap_move, Align, Distribute, SnapGuide};
pub use color::Color;
pub use document::Document;
pub use edit::{Clipboard, ZOrder, DUPLICATE_OFFSET};
pub use geom::{
    clamp_point_to_rect, clipped_child_rect, combine_clip, intersect_rect, normalize_rect, Rect,
};
pub use handles::{handle_position, hit_handle, Handle};
pub use history::History;
pub use node::{Node, NodeKind};
