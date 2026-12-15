//! Structural edit operations: deep-clone, duplicate, copy/paste,
//! sibling z-order, and reparenting.
//!
//! Coordinates in this model are world-absolute (frame children store
//! world x/y and move with their frame), so reparenting preserves a
//! node's world position by leaving its coordinates untouched and
//! changing only where it sits in the tree.
//!
//! These operations mutate the document only; undo/redo is the
//! caller's job (snapshot via `History` before calling, one entry
//! per operation — see the app's state handlers).

use serde::{Deserialize, Serialize};

use crate::{Document, Node, NodeKind};

/// Offset applied to duplicated / pasted nodes, in world points.
pub const DUPLICATE_OFFSET: f32 = 16.0;

/// Internal clipboard payload: detached cloned subtrees (original ids
/// retained in the payload; fresh ids are allocated on every paste).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Clipboard {
    pub nodes: Vec<Node>,
}

impl Clipboard {
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

/// Sibling z-order operation. Later siblings render on top, so
/// "forward" moves a node later in its parent's child list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ZOrder {
    BringForward,
    SendBackward,
    BringToFront,
    SendToBack,
}

impl Document {
    /// Selected ids that exist, de-duplicated, with no selected
    /// ancestor (so a frame + its child clone/move only once).
    /// Input order is preserved.
    pub fn top_level_ids(&self, ids: &[u64]) -> Vec<u64> {
        // One indexed pass (id -> parent) instead of a tree walk per
        // id: align of 1000 frames was O(frames x nodes), 58ms (PR15).
        let mut parent: std::collections::HashMap<u64, Option<u64>> = Default::default();
        fn index(
            nodes: &[crate::Node],
            p: Option<u64>,
            m: &mut std::collections::HashMap<u64, Option<u64>>,
        ) {
            for n in nodes {
                m.insert(n.id, p);
                index(&n.children, Some(n.id), m);
            }
        }
        index(&self.nodes, None, &mut parent);
        let id_set: std::collections::HashSet<u64> = ids.iter().copied().collect();
        let mut seen: std::collections::HashSet<u64> = Default::default();
        let mut out: Vec<u64> = Vec::new();
        for &id in ids {
            if !seen.insert(id) || !parent.contains_key(&id) {
                continue;
            }
            let mut cur = id;
            let mut has_selected_ancestor = false;
            while let Some(Some(parent_id)) = parent.get(&cur) {
                let parent = *parent_id;
                if id_set.contains(&parent) {
                    has_selected_ancestor = true;
                    break;
                }
                cur = parent;
            }
            if !has_selected_ancestor {
                out.push(id);
            }
        }
        out
    }

    /// True if `id` is inside the subtree rooted at `ancestor`
    /// (strictly below it).
    pub fn is_descendant(&self, ancestor: u64, id: u64) -> bool {
        fn walk(node: &Node, id: u64) -> bool {
            node.children.iter().any(|c| c.id == id || walk(c, id))
        }
        match self.find(ancestor) {
            Some(node) => walk(node, id),
            None => false,
        }
    }

    fn siblings_mut(&mut self, parent: Option<u64>) -> Option<&mut Vec<Node>> {
        match parent {
            None => Some(&mut self.nodes),
            Some(parent_id) => {
                let parent = self.find_mut(parent_id)?;
                if parent.kind != NodeKind::Frame {
                    return None;
                }
                Some(&mut parent.children)
            }
        }
    }

    fn fresh_ids(&mut self, node: &mut Node) {
        node.id = self.alloc_id();
        for child in &mut node.children {
            self.fresh_ids(child);
        }
    }

    fn offset_subtree(node: &mut Node, dx: f32, dy: f32) {
        node.x += dx;
        node.y += dy;
        for child in &mut node.children {
            Self::offset_subtree(child, dx, dy);
        }
    }

    /// Deep-clone the top-level selected subtrees (detached, original
    /// ids kept). This is the copy payload; see `paste`.
    pub fn copy(&self, ids: &[u64]) -> Clipboard {
        let nodes = self
            .top_level_ids(ids)
            .iter()
            .filter_map(|&id| self.find(id).cloned())
            .collect();
        Clipboard { nodes }
    }

    /// Duplicate the top-level selected nodes into their respective
    /// parents (or root), offset by (+16, +16) world points, appended
    /// on top of their siblings. Returns the new top-level clone ids
    /// in selection order; empty when nothing valid is selected.
    pub fn duplicate(&mut self, ids: &[u64]) -> Vec<u64> {
        let roots = self.top_level_ids(ids);
        let mut clones: Vec<(Option<u64>, Node)> = Vec::new();
        for id in roots {
            let parent = self.parent_id(id);
            if let Some(mut clone) = self.find(id).cloned() {
                self.fresh_ids(&mut clone);
                Self::offset_subtree(&mut clone, DUPLICATE_OFFSET, DUPLICATE_OFFSET);
                clones.push((parent, clone));
            }
        }
        let mut new_ids = Vec::new();
        for (parent, clone) in clones {
            new_ids.push(clone.id);
            if let Some(siblings) = self.siblings_mut(parent) {
                siblings.push(clone);
            }
        }
        new_ids
    }

    /// Paste a clipboard payload with fresh ids on every paste.
    ///
    /// - `target` is a single Frame: clones become its children,
    ///   translated as a group so the payload bounding box sits at
    ///   frame origin + (16, 16), i.e. cleanly inside the frame.
    /// - `target` is a non-frame node: clones become its siblings
    ///   (same parent, or root), offset (+16, +16) from the copied
    ///   positions.
    /// - `target` is `None` / unknown: clones land at root, offset
    ///   (+16, +16).
    ///
    /// Returns the new top-level ids; empty for an empty payload.
    pub fn paste(&mut self, clipboard: &Clipboard, target: Option<u64>) -> Vec<u64> {
        if clipboard.is_empty() {
            return Vec::new();
        }
        let (parent, dx, dy) = match target.and_then(|id| self.find(id).map(|n| (id, n))) {
            Some((frame_id, frame)) if frame.kind == NodeKind::Frame => {
                let (min_x, min_y) = payload_min(&clipboard.nodes);
                (
                    Some(frame_id),
                    frame.x + DUPLICATE_OFFSET - min_x,
                    frame.y + DUPLICATE_OFFSET - min_y,
                )
            }
            Some((id, _)) => (self.parent_id(id), DUPLICATE_OFFSET, DUPLICATE_OFFSET),
            None => (None, DUPLICATE_OFFSET, DUPLICATE_OFFSET),
        };
        let mut clones = clipboard.nodes.clone();
        for clone in &mut clones {
            self.fresh_ids(clone);
            Self::offset_subtree(clone, dx, dy);
        }
        let new_ids: Vec<u64> = clones.iter().map(|n| n.id).collect();
        if let Some(siblings) = self.siblings_mut(parent) {
            siblings.extend(clones);
        }
        new_ids
    }

    /// Apply a sibling z-order operation to the top-level selected
    /// nodes, grouped by parent. Returns true if anything moved;
    /// boundary and empty selections are safe no-ops.
    pub fn z_order(&mut self, ids: &[u64], op: ZOrder) -> bool {
        let roots = self.top_level_ids(ids);
        if roots.is_empty() {
            return false;
        }
        // Group by parent, preserving first-seen parent order.
        let mut parents: Vec<Option<u64>> = Vec::new();
        for &id in &roots {
            let parent = self.parent_id(id);
            if !parents.contains(&parent) {
                parents.push(parent);
            }
        }
        let mut changed = false;
        for parent in parents {
            let selected: Vec<u64> = roots
                .iter()
                .copied()
                .filter(|&id| self.parent_id(id) == parent)
                .collect();
            if let Some(siblings) = self.siblings_mut(parent) {
                changed |= reorder_siblings(siblings, &selected, op);
            }
        }
        changed
    }

    pub fn bring_forward(&mut self, ids: &[u64]) -> bool {
        self.z_order(ids, ZOrder::BringForward)
    }

    pub fn send_backward(&mut self, ids: &[u64]) -> bool {
        self.z_order(ids, ZOrder::SendBackward)
    }

    pub fn bring_to_front(&mut self, ids: &[u64]) -> bool {
        self.z_order(ids, ZOrder::BringToFront)
    }

    pub fn send_to_back(&mut self, ids: &[u64]) -> bool {
        self.z_order(ids, ZOrder::SendToBack)
    }

    /// Move `id` under `new_parent` (`None` = root) at
    /// `insert_index` (clamped; `None` = append on top), preserving
    /// its world position exactly (coordinates are world-absolute).
    /// Rejected (returns false, document unchanged) when the node or
    /// parent does not exist, the parent is not a Frame, or the move
    /// would create a cycle (into itself or its own descendant).
    /// Also returns false when the node is already at that spot.
    pub fn reparent_node(
        &mut self,
        id: u64,
        new_parent: Option<u64>,
        insert_index: Option<usize>,
    ) -> bool {
        if self.find(id).is_none() {
            return false;
        }
        if let Some(parent_id) = new_parent {
            match self.find(parent_id) {
                Some(parent) if parent.kind == NodeKind::Frame => {}
                _ => return false,
            }
            if parent_id == id || self.is_descendant(id, parent_id) {
                return false;
            }
        }
        let old_parent = self.parent_id(id);
        // Current index, to detect a no-op move within the same list.
        let old_index = {
            let siblings = match old_parent {
                None => &self.nodes,
                Some(p) => self.find(p).map(|n| &n.children).unwrap_or(&EMPTY),
            };
            siblings.iter().position(|n| n.id == id)
        };
        let Some(old_index) = old_index else {
            return false;
        };
        if old_parent == new_parent {
            let len = match old_parent {
                None => self.nodes.len(),
                Some(p) => self.find(p).map(|n| n.children.len()).unwrap_or(0),
            };
            let target = insert_index.map(|i| i.min(len - 1)).unwrap_or(len - 1);
            if target == old_index {
                return false;
            }
        }
        let Some(node) = self.remove(id) else {
            return false;
        };
        // Removing from the same list shifts later indices down by one.
        let adjusted = match insert_index {
            Some(i) if old_parent == new_parent && i > old_index => Some(i - 1),
            other => other,
        };
        match self.siblings_mut(new_parent) {
            Some(siblings) => {
                let at = adjusted
                    .map(|i| i.min(siblings.len()))
                    .unwrap_or(siblings.len());
                siblings.insert(at, node);
                true
            }
            None => {
                // Parent vanished mid-move (cannot happen after the
                // checks above); restore at root rather than lose it.
                self.nodes.push(node);
                false
            }
        }
    }
}

static EMPTY: Vec<Node> = Vec::new();

fn payload_min(nodes: &[Node]) -> (f32, f32) {
    fn walk(node: &Node, min: &mut (f32, f32)) {
        min.0 = min.0.min(node.x);
        min.1 = min.1.min(node.y);
        for child in &node.children {
            walk(child, min);
        }
    }
    let mut min = (f32::MAX, f32::MAX);
    for node in nodes {
        walk(node, &mut min);
    }
    if min.0 == f32::MAX {
        (0.0, 0.0)
    } else {
        min
    }
}

fn reorder_siblings(siblings: &mut Vec<Node>, selected: &[u64], op: ZOrder) -> bool {
    let before: Vec<u64> = siblings.iter().map(|n| n.id).collect();
    match op {
        ZOrder::BringForward => {
            // Descending so a selected block moves as a unit.
            for i in (0..siblings.len().saturating_sub(1)).rev() {
                if selected.contains(&siblings[i].id) && !selected.contains(&siblings[i + 1].id) {
                    siblings.swap(i, i + 1);
                }
            }
        }
        ZOrder::SendBackward => {
            for i in 1..siblings.len() {
                if selected.contains(&siblings[i].id) && !selected.contains(&siblings[i - 1].id) {
                    siblings.swap(i, i - 1);
                }
            }
        }
        ZOrder::BringToFront => {
            let (mut rest, mut picked): (Vec<Node>, Vec<Node>) = (Vec::new(), Vec::new());
            for node in siblings.drain(..) {
                if selected.contains(&node.id) {
                    picked.push(node);
                } else {
                    rest.push(node);
                }
            }
            rest.extend(picked);
            *siblings = rest;
        }
        ZOrder::SendToBack => {
            let (mut rest, mut picked): (Vec<Node>, Vec<Node>) = (Vec::new(), Vec::new());
            for node in siblings.drain(..) {
                if selected.contains(&node.id) {
                    picked.push(node);
                } else {
                    rest.push(node);
                }
            }
            picked.extend(rest);
            *siblings = picked;
        }
    }
    siblings.iter().map(|n| n.id).collect::<Vec<_>>() != before
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::History;

    fn frame_with_child() -> (Document, u64, u64) {
        let mut doc = Document::new();
        let frame = doc.create(NodeKind::Frame, 100.0, 100.0, 400.0, 300.0);
        let child = doc
            .create_child(frame, NodeKind::Rectangle, 140.0, 140.0, 80.0, 60.0)
            .unwrap();
        (doc, frame, child)
    }

    fn child_ids(doc: &Document, parent: Option<u64>) -> Vec<u64> {
        match parent {
            None => doc.nodes.iter().map(|n| n.id).collect(),
            Some(p) => doc.find(p).unwrap().children.iter().map(|n| n.id).collect(),
        }
    }

    #[test]
    fn duplicate_deep_clone_fresh_ids_offset_and_undo() {
        let (mut doc, frame, child) = frame_with_child();
        let mut hist = History::new();
        hist.commit(&doc);
        // Parent + child both selected: clone the frame once only.
        let new = doc.duplicate(&[frame, child]);
        assert_eq!(new.len(), 1, "no double-clone of selected child");
        assert_eq!(doc.node_count(), 4);
        let clone = doc.find(new[0]).unwrap();
        assert_ne!(clone.id, frame);
        assert_eq!((clone.x, clone.y), (116.0, 116.0), "+16/+16 offset");
        assert_eq!(clone.children.len(), 1);
        let clone_child = &clone.children[0];
        assert_ne!(clone_child.id, child);
        assert_eq!((clone_child.x, clone_child.y), (156.0, 156.0));
        // All ids in the document are unique.
        let mut ids: Vec<u64> = doc.flatten().iter().map(|n| n.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 4);
        // Single-step undo/redo restores exact state.
        assert!(hist.undo(&mut doc));
        assert_eq!(doc.node_count(), 2);
        assert!(hist.redo(&mut doc));
        assert_eq!(doc.node_count(), 4);
        assert_eq!(doc.find(new[0]).unwrap().x, 116.0);
    }

    #[test]
    fn duplicate_child_stays_in_parent() {
        let (mut doc, frame, child) = frame_with_child();
        let new = doc.duplicate(&[child]);
        assert_eq!(new.len(), 1);
        assert_eq!(doc.parent_id(new[0]), Some(frame));
        assert_eq!(child_ids(&doc, Some(frame)), vec![child, new[0]]);
        assert!(doc.duplicate(&[]).is_empty());
        assert!(doc.duplicate(&[9999]).is_empty());
    }

    #[test]
    fn copy_paste_into_frame_and_sibling() {
        let (mut doc, frame, child) = frame_with_child();
        let other = doc.create(NodeKind::Frame, 600.0, 100.0, 300.0, 300.0);
        let clip = doc.copy(&[child]);
        assert_eq!(clip.nodes.len(), 1);
        // Paste into the other frame: bbox lands at frame + (16, 16).
        let pasted = doc.paste(&clip, Some(other));
        assert_eq!(pasted.len(), 1);
        assert_eq!(doc.parent_id(pasted[0]), Some(other));
        let node = doc.find(pasted[0]).unwrap();
        assert_eq!((node.x, node.y), (616.0, 116.0));
        assert_ne!(node.id, child);
        // Paste again: fresh ids every time.
        let pasted2 = doc.paste(&clip, Some(other));
        assert_ne!(pasted2[0], pasted[0]);
        // Paste with a non-frame target: sibling of the target, +16.
        let pasted3 = doc.paste(&clip, Some(child));
        assert_eq!(doc.parent_id(pasted3[0]), Some(frame));
        let node = doc.find(pasted3[0]).unwrap();
        assert_eq!((node.x, node.y), (156.0, 156.0));
        // Paste with no target: root, +16 from copied position.
        let pasted4 = doc.paste(&clip, None);
        assert_eq!(doc.parent_id(pasted4[0]), None);
        assert_eq!(doc.find(pasted4[0]).unwrap().x, 156.0);
        // Empty payload is a no-op.
        assert!(doc.paste(&Clipboard::default(), None).is_empty());
    }

    #[test]
    fn z_order_ops_boundaries_and_undo() {
        let mut doc = Document::new();
        let a = doc.create(NodeKind::Rectangle, 0.0, 0.0, 10.0, 10.0);
        let b = doc.create(NodeKind::Rectangle, 20.0, 0.0, 10.0, 10.0);
        let c = doc.create(NodeKind::Rectangle, 40.0, 0.0, 10.0, 10.0);
        assert_eq!(child_ids(&doc, None), vec![a, b, c]);
        // Boundary no-ops.
        assert!(!doc.bring_forward(&[c]));
        assert!(!doc.send_backward(&[a]));
        assert!(!doc.bring_to_front(&[c]));
        assert!(!doc.send_to_back(&[a]));
        assert!(!doc.bring_forward(&[]));
        assert_eq!(child_ids(&doc, None), vec![a, b, c]);
        // Forward / backward swap one step.
        assert!(doc.bring_forward(&[a]));
        assert_eq!(child_ids(&doc, None), vec![b, a, c]);
        assert!(doc.send_backward(&[a]));
        assert_eq!(child_ids(&doc, None), vec![a, b, c]);
        // Front / back with undo as a single step.
        let mut hist = History::new();
        hist.commit(&doc);
        assert!(doc.bring_to_front(&[a]));
        assert_eq!(child_ids(&doc, None), vec![b, c, a]);
        assert!(hist.undo(&mut doc));
        assert_eq!(child_ids(&doc, None), vec![a, b, c]);
        assert!(doc.send_to_back(&[c]));
        assert_eq!(child_ids(&doc, None), vec![c, a, b]);
        // Multi-select block moves as a unit, relative order kept.
        assert!(doc.bring_forward(&[c, a]));
        assert_eq!(child_ids(&doc, None), vec![b, c, a]);
    }

    #[test]
    fn z_order_inside_frame_only_touches_siblings() {
        let (mut doc, frame, child) = frame_with_child();
        let child2 = doc
            .create_child(frame, NodeKind::Ellipse, 240.0, 140.0, 60.0, 60.0)
            .unwrap();
        assert!(doc.bring_forward(&[child]));
        assert_eq!(child_ids(&doc, Some(frame)), vec![child2, child]);
        assert_eq!(child_ids(&doc, None), vec![frame]);
    }

    #[test]
    fn reparent_preserves_world_position_and_rejects_cycles() {
        let (mut doc, frame, child) = frame_with_child();
        let other = doc.create(NodeKind::Frame, 600.0, 100.0, 300.0, 300.0);
        // Between frames: world coords unchanged.
        assert!(doc.reparent_node(child, Some(other), None));
        assert_eq!(doc.parent_id(child), Some(other));
        let node = doc.find(child).unwrap();
        assert_eq!((node.x, node.y), (140.0, 140.0), "world position kept");
        // Out to root.
        assert!(doc.reparent_node(child, None, None));
        assert_eq!(doc.parent_id(child), None);
        assert_eq!(doc.find(child).unwrap().x, 140.0);
        // Into a frame at an explicit index.
        let sibling = doc
            .create_child(frame, NodeKind::Ellipse, 200.0, 140.0, 60.0, 60.0)
            .unwrap();
        assert!(doc.reparent_node(child, Some(frame), Some(0)));
        assert_eq!(child_ids(&doc, Some(frame)), vec![child, sibling]);
        // Cycles and invalid parents are rejected, doc unchanged.
        let before = doc.clone();
        assert!(!doc.reparent_node(frame, Some(frame), None));
        assert!(
            !doc.reparent_node(frame, Some(child), None),
            "child is not a frame"
        );
        let inner = doc
            .create_child(frame, NodeKind::Frame, 120.0, 220.0, 200.0, 150.0)
            .unwrap();
        assert!(
            !doc.reparent_node(frame, Some(inner), None),
            "into own descendant"
        );
        assert!(!doc.reparent_node(9999, None, None));
        assert!(!doc.reparent_node(child, Some(9999), None));
        // (inner was created after `before`, so compare node count only
        // for the rejected moves after its creation.)
        assert_eq!(doc.node_count(), before.node_count() + 1);
        // Same-spot move is a no-op.
        assert!(!doc.reparent_node(child, Some(frame), Some(0)));
    }

    #[test]
    fn clipped_hit_test_after_duplicate_and_reparent() {
        let mut doc = Document::new();
        let frame = doc.create(NodeKind::Frame, 0.0, 0.0, 200.0, 200.0);
        // Child spills outside the frame; clipped part must not hit.
        let child = doc
            .create_child(frame, NodeKind::Rectangle, 150.0, 50.0, 200.0, 100.0)
            .unwrap();
        let dup = doc.duplicate(&[child]);
        assert_eq!(doc.parent_id(dup[0]), Some(frame));
        // Inside frame over the duplicate (offset +16): hit duplicate.
        assert_eq!(doc.hit_test(190.0, 80.0), Some(dup[0]));
        // Outside frame over clipped spill: no hit.
        assert_eq!(doc.hit_test(300.0, 80.0), None);
        // Reparent the original out to root: now fully hittable.
        assert!(doc.reparent_node(child, None, None));
        assert_eq!(doc.hit_test(300.0, 80.0), Some(child));
    }
}
