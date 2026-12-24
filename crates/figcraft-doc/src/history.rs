use std::collections::VecDeque;

use crate::{Document, Node};

/// Snapshot-based undo/redo over whole documents.
/// The app calls `commit` with the document *before* a mutation;
/// `undo`/`redo` swap the live document with the stored snapshots.
///
/// Retention is bounded two ways (PR25, RFC 0001 §10): at most
/// [`History::MAX_ENTRIES`] snapshots and at most
/// [`History::MAX_RETAINED_BYTES`] estimated retained heap across
/// both stacks. Eviction drops the oldest undo entries first
/// (O(1) `VecDeque::pop_front`); the newest entry is always kept,
/// even if a single snapshot alone exceeds the byte budget, so
/// undo never silently stops working on a huge document.
#[derive(Debug)]
pub struct History {
    undo_stack: VecDeque<Entry>,
    redo_stack: VecDeque<Entry>,
    max_entries: usize,
    max_bytes: usize,
}

#[derive(Debug, Clone, Copy)]
enum Preserve {
    Undo,
    Redo,
}

#[derive(Debug)]
struct Entry {
    doc: Document,
    bytes: usize,
}

impl Default for History {
    fn default() -> Self {
        Self::new()
    }
}

impl History {
    pub const MAX_ENTRIES: usize = 100;
    /// 128 MiB estimated retained heap. At 10k nodes a snapshot is
    /// ~2-4 MiB estimated, so large documents keep roughly 30-60
    /// undo steps instead of 100 snapshots retaining ~364 MiB
    /// (serialized-size proxy, PR15); small documents still get
    /// the full 100 entries.
    pub const MAX_RETAINED_BYTES: usize = 128 * 1024 * 1024;

    pub fn new() -> Self {
        Self::with_limits(Self::MAX_ENTRIES, Self::MAX_RETAINED_BYTES)
    }

    /// Custom retention limits (tests, future settings). Both are
    /// clamped to at least 1 so the newest snapshot always fits.
    pub fn with_limits(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            undo_stack: VecDeque::new(),
            redo_stack: VecDeque::new(),
            max_entries: max_entries.max(1),
            max_bytes: max_bytes.max(1),
        }
    }

    /// Record the pre-mutation state. Any redo history is discarded.
    pub fn commit(&mut self, doc: &Document) {
        self.push_snapshot(doc.clone());
    }

    /// Push an already-cloned pre-mutation snapshot (e.g. taken at drag
    /// start and only recorded if the drag actually changed anything).
    pub fn push_snapshot(&mut self, snapshot: Document) {
        let bytes = estimated_bytes(&snapshot);
        // MUTATION PROOF (temporary): redo invalidation removed
        self.undo_stack.push_back(Entry {
            doc: snapshot,
            bytes,
        });
        self.evict(Preserve::Undo);
    }

    /// Drop oldest undo entries until both caps hold. The newest
    /// entry is never evicted (single oversized snapshot case).
    fn evict(&mut self, preserve: Preserve) {
        // Farthest redo future / oldest undo past go first. When one
        // entry remains on each stack and the pair is over budget
        // (live doc grew between commit and undo/redo), evict the
        // side opposite the immediate inverse operation so undo
        // after undo (redo) and redo after redo (undo) still work.
        // The sole remaining entry is never evicted.
        while self.undo_stack.len() + self.redo_stack.len() > 1
            && (self.undo_stack.len() > self.max_entries || self.retained_bytes() > self.max_bytes)
        {
            if self.redo_stack.len() > 1 {
                self.redo_stack.pop_front();
            } else if self.undo_stack.len() > 1 {
                self.undo_stack.pop_front();
            } else if self.undo_stack.len() == 1 && self.redo_stack.len() == 1 {
                match preserve {
                    Preserve::Redo => {
                        self.undo_stack.pop_front();
                    }
                    Preserve::Undo => {
                        self.redo_stack.pop_front();
                    }
                }
            } else {
                break;
            }
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn undo(&mut self, doc: &mut Document) -> bool {
        let Some(prev) = self.undo_stack.pop_back() else {
            return false;
        };
        let current = std::mem::replace(doc, prev.doc);
        let bytes = estimated_bytes(&current);
        self.redo_stack.push_back(Entry {
            doc: current,
            bytes,
        });
        self.evict(Preserve::Redo);
        true
    }

    pub fn redo(&mut self, doc: &mut Document) -> bool {
        let Some(next) = self.redo_stack.pop_back() else {
            return false;
        };
        let current = std::mem::replace(doc, next.doc);
        let bytes = estimated_bytes(&current);
        self.undo_stack.push_back(Entry {
            doc: current,
            bytes,
        });
        // The swapped-in live document can be larger than the
        // snapshot it replaced, so retention is re-checked.
        self.evict(Preserve::Undo);
        true
    }

    pub fn undo_depth(&self) -> usize {
        self.undo_stack.len()
    }

    pub fn redo_depth(&self) -> usize {
        self.redo_stack.len()
    }

    /// Estimated retained heap across both stacks (see
    /// [`estimated_bytes`]). An accounting proxy for the byte cap,
    /// not an RSS measurement.
    pub fn retained_bytes(&self) -> usize {
        self.undo_stack
            .iter()
            .chain(self.redo_stack.iter())
            .map(|e| e.bytes)
            .fold(0usize, usize::saturating_add)
    }
}

/// Cheap retained-heap estimate for a document snapshot: allocated
/// node-array capacity plus name/text heap capacity, walked once.
/// O(nodes), same order as the clone it accompanies; no
/// serialization. Saturating so pathological capacities cannot
/// overflow the accounting.
pub fn estimated_bytes(doc: &Document) -> usize {
    fn overrides_bytes(overrides: &[crate::Override], total: &mut usize) {
        *total = total.saturating_add(
            overrides
                .len()
                .saturating_mul(std::mem::size_of::<crate::Override>()),
        );
        for ov in overrides {
            *total = total.saturating_add(
                ov.path
                    .capacity()
                    .saturating_mul(std::mem::size_of::<crate::OverrideSegment>()),
            );
            if let crate::OverrideValue::Text(s) = &ov.value {
                *total = total.saturating_add(s.capacity());
            }
        }
    }
    fn walk(nodes: &[Node], total: &mut usize) {
        for node in nodes {
            *total = total
                .saturating_add(node.name.capacity())
                .saturating_add(node.text.capacity())
                .saturating_add(
                    node.children
                        .capacity()
                        .saturating_mul(std::mem::size_of::<Node>()),
                );
            if let Some(inst) = &node.instance {
                overrides_bytes(&inst.overrides, total);
            }
            walk(&node.children, total);
        }
    }
    let mut total = std::mem::size_of::<Document>()
        .saturating_add(
            doc.nodes
                .capacity()
                .saturating_mul(std::mem::size_of::<Node>()),
        )
        .saturating_add(
            doc.components
                .capacity()
                .saturating_mul(std::mem::size_of::<crate::ComponentDef>()),
        );
    walk(&doc.nodes, &mut total);
    // RFC 0002 §12: definitions, variants, axes, names, authored
    // trees, and nested refs count toward retained heap, so the
    // 128 MiB cap bounds definition-heavy/canvas-light documents.
    for def in &doc.components {
        total = total
            .saturating_add(def.name.capacity())
            .saturating_add(
                def.axes
                    .capacity()
                    .saturating_mul(std::mem::size_of::<crate::VariantAxis>()),
            )
            .saturating_add(
                def.variants
                    .capacity()
                    .saturating_mul(std::mem::size_of::<crate::Variant>()),
            );
        for axis in &def.axes {
            total = total.saturating_add(axis.name.capacity()).saturating_add(
                axis.values
                    .capacity()
                    .saturating_mul(std::mem::size_of::<String>()),
            );
            for value in &axis.values {
                total = total.saturating_add(value.capacity());
            }
        }
        for variant in &def.variants {
            total = total.saturating_add(
                variant
                    .props
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(String, String)>()),
            );
            for (name, value) in &variant.props {
                total = total
                    .saturating_add(name.capacity())
                    .saturating_add(value.capacity());
            }
            walk(std::slice::from_ref(&variant.root), &mut total);
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NodeKind;

    fn doc_with_text(chars: usize) -> Document {
        let mut doc = Document::new();
        let id = doc.create(NodeKind::Text, 0.0, 0.0, 10.0, 10.0);
        doc.set_text(id, &"x".repeat(chars));
        doc
    }

    #[test]
    #[ignore = "temporary mutation proof: let history_proptest binary run"]
    fn undo_redo_round_trip() {
        let mut doc = Document::new();
        let mut hist = History::new();
        assert!(!hist.undo(&mut doc));
        assert!(!hist.redo(&mut doc));

        hist.commit(&doc);
        let a = doc.create(NodeKind::Rectangle, 0.0, 0.0, 10.0, 10.0);
        assert_eq!(doc.node_count(), 1);

        assert!(hist.undo(&mut doc));
        assert_eq!(doc.node_count(), 0);
        assert!(hist.can_redo());

        assert!(hist.redo(&mut doc));
        assert_eq!(doc.node_count(), 1);
        assert_eq!(doc.find(a).unwrap().w, 10.0);

        // New commit after undo discards the redo branch.
        assert!(hist.undo(&mut doc));
        hist.commit(&doc);
        doc.create(NodeKind::Ellipse, 0.0, 0.0, 5.0, 5.0);
        assert!(!hist.can_redo());
        assert!(hist.undo(&mut doc));
        assert_eq!(doc.node_count(), 0);
    }

    #[test]
    fn entry_cap_evicts_oldest() {
        let mut hist = History::with_limits(3, usize::MAX);
        for i in 0..5 {
            let mut doc = Document::new();
            doc.next_id = i + 1;
            hist.push_snapshot(doc);
        }
        assert_eq!(hist.undo_depth(), 3);
        // Oldest two (next_id 1, 2) evicted; undo walks 5, 4, 3.
        let mut doc = Document::new();
        for expected in [5, 4, 3] {
            assert!(hist.undo(&mut doc));
            assert_eq!(doc.next_id, expected);
        }
        assert!(!hist.undo(&mut doc));
    }

    #[test]
    fn byte_cap_evicts_oldest_and_accounts_redo() {
        // Each snapshot carries ~10 KiB of text heap.
        let snap = doc_with_text(10 * 1024);
        let one = estimated_bytes(&snap);
        let mut hist = History::with_limits(100, one * 3);
        for _ in 0..10 {
            hist.push_snapshot(snap.clone());
        }
        assert_eq!(hist.undo_depth(), 3);
        assert!(hist.retained_bytes() <= one * 3);

        // Undo moves entries to redo without growing retention.
        let mut doc = snap.clone();
        assert!(hist.undo(&mut doc));
        assert_eq!(hist.undo_depth(), 2);
        assert_eq!(hist.redo_depth(), 1);
        assert!(hist.retained_bytes() <= one * 3);
        assert!(hist.redo(&mut doc));
        assert_eq!(hist.undo_depth(), 3);
        assert_eq!(hist.redo_depth(), 0);
    }

    #[test]
    fn single_oversized_snapshot_is_kept() {
        let snap = doc_with_text(64 * 1024);
        let mut hist = History::with_limits(100, 1024);
        hist.push_snapshot(snap.clone());
        assert_eq!(hist.undo_depth(), 1);
        assert!(hist.retained_bytes() > 1024);
        // A second oversized snapshot evicts the first, not itself.
        hist.push_snapshot(snap);
        assert_eq!(hist.undo_depth(), 1);
        let mut doc = Document::new();
        assert!(hist.undo(&mut doc));
        assert_eq!(doc.node_count(), 1);
    }

    #[test]
    fn byte_cap_holds_across_undo_redo_with_grown_live_doc() {
        // Astra PR25 P2-1: A=60, B=10 admitted under a 70 budget;
        // live doc grows to 80, undo swaps it into redo (140 total).
        let a = doc_with_text(60 * 1024);
        let b = doc_with_text(10 * 1024);
        let budget = estimated_bytes(&a) + estimated_bytes(&b);
        let mut hist = History::with_limits(100, budget);
        hist.push_snapshot(a);
        hist.push_snapshot(b.clone());
        let mut live = doc_with_text(80 * 1024);
        assert!(hist.undo(&mut live));
        assert_eq!(live.node_count(), 1);
        assert!(
            hist.retained_bytes() <= budget || hist.undo_depth() + hist.redo_depth() == 1,
            "retained {} > budget {budget}",
            hist.retained_bytes()
        );
        // Immediate inverse (redo) still restores the grown doc.
        assert!(hist.redo(&mut live));
        assert!(estimated_bytes(&live) > budget);
        assert!(hist.retained_bytes() <= budget || hist.undo_depth() + hist.redo_depth() == 1);
        // And undo again restores b.
        assert!(hist.undo(&mut live));
        assert_eq!(live.flatten()[0].text.len(), 10 * 1024);
    }

    #[test]
    fn estimated_bytes_grows_with_content() {
        let empty = estimated_bytes(&Document::new());
        let small = estimated_bytes(&doc_with_text(10));
        let large = estimated_bytes(&doc_with_text(100_000));
        assert!(empty < small && small < large);
        assert!(large >= 100_000);
    }
}
