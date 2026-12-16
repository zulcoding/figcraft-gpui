//! Pure-Rust document model for the Figcraft-GPUI MVP.
//!
//! Deliberately has no dependency on GPUI (or any UI crate) so the model,
//! hit-testing, undo/redo, serialization and SVG export can be tested
//! without a window.

mod align;
mod color;
mod component_ops;
mod components;
mod document;
mod edit;
mod geom;
mod handles;
mod history;
mod layout;
mod node;
mod solver;
mod svg;
mod validate;

pub use align::{selection_bbox, snap_move, Align, Distribute, SnapGuide};
pub use color::Color;
pub use component_ops::{
    AddAxisOutcome, AddAxisValueOutcome, DeleteComponentOutcome, DuplicateVariantOutcome,
    MasterEditOutcome, MasterPreview, OverrideTarget, OverrideTargetIndex, OverrideTargetMaster,
    RemoveVariantOutcome, RenameComponentOutcome, SetOverrideOutcome, SwapComponentOutcome,
    SwitchVariantOutcome,
};
pub use components::{
    ComponentDef, InstanceRef, Override, OverrideKind, OverrideSegment, OverrideValue, Variant,
    VariantAxis,
};
pub use document::{Document, RectAxis, RectEdit};
pub use edit::{Clipboard, DropDestination, ZOrder, DUPLICATE_OFFSET};
pub use geom::{
    clamp_point_to_rect, clipped_child_rect, combine_clip, intersect_rect, normalize_rect, Rect,
};
pub use handles::{handle_position, hit_handle, Handle};
pub use history::{estimated_bytes, History};
pub use layout::{
    AutoLayout, Axis, AxisSizing, CrossAlign, Insets, LayoutSizing, MainAlign, Point, SizeMode,
};
pub use node::{Node, NodeKind};
pub use solver::{ApproxTextMeasurer, FakeTextMeasurer, TextMeasurer};
