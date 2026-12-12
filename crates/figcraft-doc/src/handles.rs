use crate::Node;

/// The 8 resize handles around a selected node.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Handle {
    NorthWest,
    North,
    NorthEast,
    East,
    SouthEast,
    South,
    SouthWest,
    West,
}

impl Handle {
    /// Cursor-agnostic: which edges this handle moves.
    /// Returns (move_left, move_top, move_right, move_bottom).
    pub fn edges(&self) -> (bool, bool, bool, bool) {
        match self {
            Handle::NorthWest => (true, true, false, false),
            Handle::North => (false, true, false, false),
            Handle::NorthEast => (false, true, true, false),
            Handle::East => (false, false, true, false),
            Handle::SouthEast => (false, false, true, true),
            Handle::South => (false, false, false, true),
            Handle::SouthWest => (true, false, false, true),
            Handle::West => (true, false, false, false),
        }
    }

    pub const ALL: [Handle; 8] = [
        Handle::NorthWest,
        Handle::North,
        Handle::NorthEast,
        Handle::East,
        Handle::SouthEast,
        Handle::South,
        Handle::SouthWest,
        Handle::West,
    ];
}

/// Centre of a handle in document space.
pub fn handle_position(node: &Node, handle: Handle) -> (f32, f32) {
    let (x, y) = match handle {
        Handle::NorthWest => (node.x, node.y),
        Handle::North => (node.center_x(), node.y),
        Handle::NorthEast => (node.right(), node.y),
        Handle::East => (node.right(), node.center_y()),
        Handle::SouthEast => (node.right(), node.bottom()),
        Handle::South => (node.center_x(), node.bottom()),
        Handle::SouthWest => (node.x, node.bottom()),
        Handle::West => (node.x, node.center_y()),
    };
    (x, y)
}

/// Which handle (if any) is under a document-space point.
/// `tolerance` is in document units; callers pass the screen handle
/// size converted to world units (e.g. `6.0 / zoom`).
pub fn hit_handle(node: &Node, px: f32, py: f32, tolerance: f32) -> Option<Handle> {
    for h in Handle::ALL {
        let (hx, hy) = handle_position(node, h);
        if (px - hx).abs() <= tolerance && (py - hy).abs() <= tolerance {
            return Some(h);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NodeKind;

    fn node() -> Node {
        Node::new(
            1,
            NodeKind::Rectangle,
            "R".into(),
            100.0,
            100.0,
            200.0,
            100.0,
        )
    }

    #[test]
    fn handles_at_corners_and_edges() {
        let n = node();
        assert_eq!(handle_position(&n, Handle::NorthWest), (100.0, 100.0));
        assert_eq!(handle_position(&n, Handle::SouthEast), (300.0, 200.0));
        assert_eq!(handle_position(&n, Handle::North), (200.0, 100.0));
        assert_eq!(handle_position(&n, Handle::West), (100.0, 150.0));
    }

    #[test]
    fn hit_handle_respects_tolerance() {
        let n = node();
        assert_eq!(hit_handle(&n, 102.0, 98.0, 6.0), Some(Handle::NorthWest));
        assert_eq!(hit_handle(&n, 120.0, 100.0, 6.0), None);
        assert_eq!(hit_handle(&n, 200.0, 100.0, 6.0), Some(Handle::North));
        // Inside the node but not on a handle.
        assert_eq!(hit_handle(&n, 200.0, 150.0, 6.0), None);
    }
}
