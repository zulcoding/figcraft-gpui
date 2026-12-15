//! Auto-layout intent types (RFC 0001 §5). Pure data; solver in `solver.rs`.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum Axis {
    #[default]
    Horizontal,
    Vertical,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum MainAlign {
    #[default]
    Start,
    Center,
    End,
    SpaceBetween,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum CrossAlign {
    #[default]
    Start,
    Center,
    End,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum SizeMode {
    #[default]
    Fixed,
    Hug,
    Fill,
}
#[derive(Clone, Copy, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct Insets {
    #[serde(default, skip_serializing_if = "is_zero")]
    pub left: f32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub right: f32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub top: f32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub bottom: f32,
}
pub(crate) fn is_zero(v: &f32) -> bool {
    *v == 0.0
}
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct AutoLayout {
    pub axis: Axis,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub gap: f32,
    #[serde(default, skip_serializing_if = "Insets::is_zero")]
    pub padding: Insets,
    #[serde(default, skip_serializing_if = "MainAlign::is_default")]
    pub main_align: MainAlign,
    #[serde(default, skip_serializing_if = "CrossAlign::is_default")]
    pub cross_align: CrossAlign,
}
impl Default for AutoLayout {
    fn default() -> Self {
        Self {
            axis: Axis::Horizontal,
            gap: 0.0,
            padding: Insets::default(),
            main_align: MainAlign::Start,
            cross_align: CrossAlign::Start,
        }
    }
}
impl Insets {
    pub fn is_zero(&self) -> bool {
        self.left == 0.0 && self.right == 0.0 && self.top == 0.0 && self.bottom == 0.0
    }
    pub fn uniform(v: f32) -> Self {
        Self {
            left: v,
            right: v,
            top: v,
            bottom: v,
        }
    }
}
impl MainAlign {
    fn is_default(&self) -> bool {
        *self == MainAlign::Start
    }
}
impl CrossAlign {
    fn is_default(&self) -> bool {
        *self == CrossAlign::Start
    }
}
#[derive(Clone, Copy, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct AxisSizing {
    #[serde(default, skip_serializing_if = "SizeMode::is_fixed")]
    pub mode: SizeMode,
    /// Intrinsic basis for Fill fallback (RFC §6.2); only for Fill.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub basis: f32,
}
impl SizeMode {
    fn is_fixed(&self) -> bool {
        *self == SizeMode::Fixed
    }
}
impl AxisSizing {
    pub fn fixed() -> Self {
        Self::default()
    }
    pub fn hug() -> Self {
        Self {
            mode: SizeMode::Hug,
            basis: 0.0,
        }
    }
    pub fn fill(basis: f32) -> Self {
        Self {
            mode: SizeMode::Fill,
            basis,
        }
    }
    pub fn is_default(&self) -> bool {
        self.mode == SizeMode::Fixed && self.basis == 0.0
    }
}
#[derive(Clone, Copy, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct LayoutSizing {
    #[serde(default, skip_serializing_if = "AxisSizing::is_default")]
    pub width: AxisSizing,
    #[serde(default, skip_serializing_if = "AxisSizing::is_default")]
    pub height: AxisSizing,
}
impl LayoutSizing {
    pub fn is_default(&self) -> bool {
        self.width.is_default() && self.height.is_default()
    }
}
#[derive(Clone, Copy, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}
