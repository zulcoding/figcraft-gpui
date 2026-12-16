use serde::{Deserialize, Serialize};

use crate::{AutoLayout, Color, InstanceRef, LayoutSizing, Point};

/// What kind of node this is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub enum NodeKind {
    Frame,
    Rectangle,
    Ellipse,
    Text,
}

impl NodeKind {
    /// Short label used in the Layers panel.
    pub fn label(&self) -> &'static str {
        match self {
            NodeKind::Frame => "Frame",
            NodeKind::Rectangle => "Rectangle",
            NodeKind::Ellipse => "Ellipse",
            NodeKind::Text => "Text",
        }
    }

    /// One-letter icon used in the Layers panel.
    pub fn icon(&self) -> &'static str {
        match self {
            NodeKind::Frame => "F",
            NodeKind::Rectangle => "R",
            NodeKind::Ellipse => "O",
            NodeKind::Text => "T",
        }
    }

    /// Default fill for a freshly created node of this kind.
    pub fn default_fill(&self) -> Color {
        match self {
            NodeKind::Frame => Color::rgb(0x2a, 0x2a, 0x2e),
            NodeKind::Rectangle => Color::rgb(0x3b, 0x82, 0xf6),
            NodeKind::Ellipse => Color::rgb(0xf5, 0x9e, 0x0b),
            NodeKind::Text => Color::rgb(0xe4, 0xe4, 0xe7),
        }
    }
}

/// A single node in the document tree. Coordinates are in document
/// (world) space, in points. `children` is only meaningful for frames.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub id: u64,
    pub kind: NodeKind,
    pub name: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub fill: Color,
    /// Text content; only meaningful for `NodeKind::Text`.
    pub text: String,
    /// Font size in points; only meaningful for `NodeKind::Text`.
    pub font_size: f32,
    pub children: Vec<Node>,
    /// Auto-layout intent; `Some` only on frames (RFC 0001 §5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<AutoLayout>,
    #[serde(default, skip_serializing_if = "LayoutSizing::is_default")]
    pub sizing: LayoutSizing,
    /// Position intent iff child of a freeform frame (RFC §5.4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<Point>,
    /// Component instance ref (RFC 0002 §5); `Some` only on Frame.
    /// Its `children` are the expanded cache and its `fill`/`layout`
    /// are root-projection cache (§8.4), never intent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<InstanceRef>,
    /// Template key inside a variant tree (RFC 0002 §6.1); 0 = not
    /// in a master. Cache nodes carry it as a read-only annotation.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub key: u64,
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

impl Node {
    pub fn new(id: u64, kind: NodeKind, name: String, x: f32, y: f32, w: f32, h: f32) -> Self {
        let text = if kind == NodeKind::Text {
            "Text".to_string()
        } else {
            String::new()
        };
        Self {
            id,
            kind,
            name,
            x,
            y,
            w: w.max(1.0),
            h: h.max(1.0),
            fill: kind.default_fill(),
            text,
            font_size: 16.0,
            children: Vec::new(),
            layout: None,
            sizing: LayoutSizing::default(),
            offset: None,
            instance: None,
            key: 0,
        }
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn center_x(&self) -> f32 {
        self.x + self.w / 2.0
    }

    pub fn center_y(&self) -> f32 {
        self.y + self.h / 2.0
    }

    /// Point-in-shape test in document space. Ellipses use the ellipse
    /// equation; everything else is a bounding-box test.
    pub fn contains(&self, px: f32, py: f32) -> bool {
        match self.kind {
            NodeKind::Ellipse => {
                let rx = self.w / 2.0;
                let ry = self.h / 2.0;
                if rx <= 0.0 || ry <= 0.0 {
                    return false;
                }
                let dx = (px - self.center_x()) / rx;
                let dy = (py - self.center_y()) / ry;
                dx * dx + dy * dy <= 1.0
            }
            _ => px >= self.x && px <= self.right() && py >= self.y && py <= self.bottom(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ellipse_contains_uses_ellipse_equation() {
        let n = Node::new(1, NodeKind::Ellipse, "E".into(), 0.0, 0.0, 100.0, 100.0);
        assert!(n.contains(50.0, 50.0));
        assert!(n.contains(95.0, 50.0));
        // Corner of the bounding box is outside the ellipse.
        assert!(!n.contains(5.0, 5.0));
        assert!(!n.contains(95.0, 95.0));
    }

    #[test]
    fn rect_contains_is_bounding_box() {
        let n = Node::new(1, NodeKind::Rectangle, "R".into(), 10.0, 20.0, 100.0, 50.0);
        assert!(n.contains(10.0, 20.0));
        assert!(n.contains(110.0, 70.0));
        assert!(!n.contains(9.9, 20.0));
        assert!(!n.contains(10.0, 70.1));
    }
}
