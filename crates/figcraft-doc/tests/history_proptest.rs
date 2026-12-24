//! Check commit-before-edit history against an independent model over 500 seeded sequences.
//! The oracle uses a flat map, a stacking-order list, integer geometry, and its own
//! stacks, without reading from the document or using production mutation code.
//! Each step checks state, stack depths, and unaffected node identity; the epilogue
//! checks round trips and divergent edits.
//! The standalone trace guards redo invalidation even without generated coverage.
//! At most 48 generated ops (plus one divergent edit) stay below the 100-entry cap
//! and far below the byte cap. Eviction has its own unit tests in `history.rs`.

use std::collections::{BTreeMap, BTreeSet};

use figcraft_doc::{Document, History, NodeKind};
use proptest::prelude::*;
use proptest::test_runner::{RngAlgorithm, RngSeed, TestCaseError, TestCaseResult, TestRunner};

const SEED: u64 = 0xF16C_AAF7;
const MAX_OPS: usize = 48;
const KINDS: [NodeKind; 4] = [
    NodeKind::Frame,
    NodeKind::Rectangle,
    NodeKind::Ellipse,
    NodeKind::Text,
];

#[derive(Debug, Clone)]
enum Op {
    Create {
        kind: u8,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    },
    Move {
        slot: usize,
        dx: i32,
        dy: i32,
    },
    Delete {
        slot: usize,
    },
    Undo,
    Redo,
}

fn op_strategy() -> impl Strategy<Value = Op> {
    // Favor low slots so edits often find a live node, but still exercise invalid slots.
    let slot = || prop_oneof![3 => 0usize..4, 1 => 0usize..MAX_OPS];
    prop_oneof![
        5 => (0u8..4, -50..=50, -50..=50, 1..=40, 1..=40)
            .prop_map(|(kind, x, y, w, h)| Op::Create { kind, x, y, w, h }),
        4 => (slot(), -20..=20, -20..=20).prop_map(|(slot, dx, dy)| Op::Move { slot, dx, dy }),
        3 => slot().prop_map(|slot| Op::Delete { slot }),
        2 => Just(Op::Undo),
        2 => Just(Op::Redo),
    ]
}

// Store x, y, w, h as f32 bits to compare exactly, including the sign of zero.
// Even 48 maximal moves fit comfortably in the range of exact f32 integers.
type NodeTuple = (u64, NodeKind, u32, u32, u32, u32);
type Snapshot = (u64, Vec<NodeTuple>);

fn node_tuple(id: u64, kind: NodeKind, x: f32, y: f32, w: f32, h: f32) -> NodeTuple {
    (id, kind, x.to_bits(), y.to_bits(), w.to_bits(), h.to_bits())
}

fn snapshot(doc: &Document) -> Snapshot {
    let nodes = doc
        .flatten()
        .into_iter()
        .map(|n| node_tuple(n.id, n.kind, n.x, n.y, n.w, n.h))
        .collect();
    (doc.next_id, nodes)
}

#[derive(Clone)]
struct ModelNode {
    kind: NodeKind,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

#[derive(Clone)]
struct ModelState {
    nodes: BTreeMap<u64, ModelNode>,
    order: Vec<u64>,
    next_id: u64,
}

impl ModelState {
    fn snapshot(&self) -> Snapshot {
        let nodes = self
            .order
            .iter()
            .map(|&id| {
                let n = &self.nodes[&id];
                node_tuple(id, n.kind, n.x as f32, n.y as f32, n.w as f32, n.h as f32)
            })
            .collect();
        (self.next_id, nodes)
    }
}

struct Model {
    state: ModelState,
    undo: Vec<ModelState>,
    redo: Vec<ModelState>,
}

impl Model {
    fn new() -> Self {
        Self {
            state: ModelState {
                nodes: BTreeMap::new(),
                order: Vec::new(),
                next_id: 1,
            },
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    fn commit(&mut self) {
        self.undo.push(self.state.clone());
        self.redo.clear();
    }

    fn undo(&mut self) -> bool {
        let Some(before) = self.undo.pop() else {
            return false;
        };
        self.redo.push(std::mem::replace(&mut self.state, before));
        true
    }

    fn redo(&mut self) -> bool {
        let Some(after) = self.redo.pop() else {
            return false;
        };
        self.undo.push(std::mem::replace(&mut self.state, after));
        true
    }
}

struct Harness {
    doc: Document,
    hist: History,
    model: Model,
}

impl Harness {
    fn new() -> Self {
        Self {
            doc: Document::new(),
            hist: History::new(),
            model: Model::new(),
        }
    }

    fn commit(&mut self) {
        self.hist.commit(&self.doc);
        self.model.commit();
    }

    fn depths(&self) -> (usize, usize) {
        (self.hist.undo_depth(), self.hist.redo_depth())
    }

    // Returns whether the edit committed or the history operation succeeded.
    fn step(&mut self, op: Op) -> Result<bool, TestCaseError> {
        let before = snapshot(&self.doc);
        let doc_before = self.doc.clone();
        let depths_before = self.depths();
        let target = match op {
            Op::Move { slot, .. } | Op::Delete { slot } => {
                self.model.state.nodes.keys().nth(slot).copied()
            }
            _ => None,
        };
        let applied = match op {
            Op::Create { kind, x, y, w, h } => {
                self.commit();
                let id = self.model.state.next_id;
                let kind = KINDS[usize::from(kind)];
                prop_assert_eq!(
                    self.doc
                        .create(kind, x as f32, y as f32, w as f32, h as f32),
                    id
                );
                self.model
                    .state
                    .nodes
                    .insert(id, ModelNode { kind, x, y, w, h });
                self.model.state.order.push(id);
                self.model.state.next_id += 1;
                true
            }
            Op::Move { dx, dy, .. } => {
                if let Some(id) = target {
                    self.commit();
                    prop_assert!(self.doc.move_node(id, dx as f32, dy as f32));
                    let node = self
                        .model
                        .state
                        .nodes
                        .get_mut(&id)
                        .expect("model selected a live id");
                    node.x += dx;
                    node.y += dy;
                }
                target.is_some()
            }
            Op::Delete { .. } => {
                if let Some(id) = target {
                    self.commit();
                    prop_assert_eq!(self.doc.remove(id).map(|node| node.id), Some(id));
                    self.model.state.nodes.remove(&id);
                    self.model.state.order.retain(|&node_id| node_id != id);
                }
                target.is_some()
            }
            Op::Undo => {
                let expected = self.model.undo();
                prop_assert_eq!(self.hist.undo(&mut self.doc), expected);
                expected
            }
            Op::Redo => {
                let expected = self.model.redo();
                prop_assert_eq!(self.hist.redo(&mut self.doc), expected);
                expected
            }
        };

        let after = snapshot(&self.doc);
        if !applied {
            prop_assert_eq!(&self.doc, &doc_before);
            prop_assert_eq!(self.doc.authored_revision(), doc_before.authored_revision());
            prop_assert_eq!(&after, &before);
            prop_assert_eq!(self.depths(), depths_before);
        }
        if let Some(id) = target {
            let unaffected_before = before.1.iter().filter(|n| n.0 != id);
            let unaffected_after = after.1.iter().filter(|n| n.0 != id);
            prop_assert!(
                unaffected_before.eq(unaffected_after),
                "unaffected node tuples or their order changed while editing id {}",
                id
            );
        }
        let ids: BTreeSet<_> = after.1.iter().map(|n| n.0).collect();
        prop_assert_eq!(ids.len(), after.1.len(), "duplicate node ids");
        prop_assert_eq!(after, self.model.state.snapshot());
        prop_assert_eq!(
            self.depths(),
            (self.model.undo.len(), self.model.redo.len())
        );
        prop_assert_eq!(self.hist.can_undo(), !self.model.undo.is_empty());
        prop_assert_eq!(self.hist.can_redo(), !self.model.redo.is_empty());
        Ok(applied)
    }

    fn check_round_trip_and_diverge(&mut self, initial: &Document) -> TestCaseResult {
        let final_doc = self.doc.clone();
        let final_snapshot = snapshot(&self.doc);
        let final_undo_depth = self.model.undo.len();
        let final_redo_depth = self.model.redo.len();

        while self.step(Op::Undo)? {}
        prop_assert!(self.model.state.nodes.is_empty());
        prop_assert_eq!(self.model.state.next_id, 1);
        prop_assert_eq!(&self.doc, initial);
        prop_assert_eq!(snapshot(&self.doc), snapshot(initial));

        // A sequence can end partway through history: only the entries just
        // undone lead back to the recorded final state.
        for _ in 0..final_undo_depth {
            prop_assert!(self.step(Op::Redo)?);
        }
        prop_assert_eq!(&self.doc, &final_doc);
        prop_assert_eq!(
            &snapshot(&self.doc),
            &final_snapshot,
            "redo to the recorded checkpoint"
        );

        // Check redo exhaustion too, then rewind any pre-existing redo tail
        // so the divergent edit starts from the sequence's original history.
        while self.step(Op::Redo)? {}
        for _ in 0..final_redo_depth {
            prop_assert!(self.step(Op::Undo)?);
        }
        prop_assert_eq!(&self.doc, &final_doc);
        prop_assert_eq!(snapshot(&self.doc), final_snapshot);

        if self.hist.can_undo() {
            prop_assert!(self.step(Op::Undo)?);
            // x=100 cannot be a generated create. The create check in step()
            // uses the restored next_id, including reuse after undoing a create.
            let divergent = Op::Create {
                kind: 1,
                x: 100,
                y: 0,
                w: 1,
                h: 1,
            };
            prop_assert!(self.step(divergent)?);
            prop_assert!(!self.hist.can_redo());
            prop_assert!(!self.step(Op::Redo)?); // Also checks no mutation on failure.
        }
        Ok(())
    }
}

#[test]
fn history_matches_model() {
    // Pin cases, seed, fork, timeout, and RNG algorithm against environment overrides.
    let mut runner = TestRunner::new(ProptestConfig {
        cases: 500,
        rng_seed: RngSeed::Fixed(SEED),
        fork: false,
        timeout: 0,
        rng_algorithm: RngAlgorithm::ChaCha,
        // The fixed seed reproduces failures; CI need not write regression files.
        failure_persistence: None,
        ..ProptestConfig::default()
    });
    runner
        .run(
            &prop::collection::vec(op_strategy(), 0..=MAX_OPS),
            |ops| -> TestCaseResult {
                let mut harness = Harness::new();
                let initial = harness.doc.clone();
                for op in ops {
                    harness.step(op)?;
                }
                harness.check_round_trip_and_diverge(&initial)
            },
        )
        .expect("history should match the model");
}

#[test]
fn divergent_create_discards_redo() {
    // Minimized A/B/undo/C trace: must fail if push_snapshot loses redo_stack.clear().
    let mut doc = Document::new();
    let mut hist = History::new();
    hist.commit(&doc);
    let a = doc.create(NodeKind::Rectangle, 0.0, 0.0, 10.0, 10.0);
    hist.commit(&doc);
    let b = doc.create(NodeKind::Ellipse, 1.0, 0.0, 10.0, 10.0);
    assert_ne!(a, b);
    assert!(hist.undo(&mut doc));
    assert!(hist.can_redo());
    assert!(doc.find(b).is_none());

    hist.commit(&doc);
    let c = doc.create(NodeKind::Text, 2.0, 0.0, 10.0, 10.0);
    assert_eq!(c, b);
    assert!(!hist.can_redo());
    assert!(!hist.redo(&mut doc));
    // B's id is live again, but only as C; B's content must not return.
    assert_eq!(doc.find(c).map(|node| node.kind), Some(NodeKind::Text));
    assert!(doc
        .flatten()
        .iter()
        .all(|node| node.kind != NodeKind::Ellipse));
}
