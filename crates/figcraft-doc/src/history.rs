use crate::Document;

/// Snapshot-based undo/redo over whole documents.
/// The app calls `commit` with the document *before* a mutation;
/// `undo`/`redo` swap the live document with the stored snapshots.
#[derive(Debug, Default)]
pub struct History {
    undo_stack: Vec<Document>,
    redo_stack: Vec<Document>,
}

const MAX_ENTRIES: usize = 100;

impl History {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record the pre-mutation state. Any redo history is discarded.
    pub fn commit(&mut self, doc: &Document) {
        self.push_snapshot(doc.clone());
    }

    /// Push an already-cloned pre-mutation snapshot (e.g. taken at drag
    /// start and only recorded if the drag actually changed anything).
    pub fn push_snapshot(&mut self, snapshot: Document) {
        self.undo_stack.push(snapshot);
        if self.undo_stack.len() > MAX_ENTRIES {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn undo(&mut self, doc: &mut Document) -> bool {
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack.push(std::mem::replace(doc, prev));
        true
    }

    pub fn redo(&mut self, doc: &mut Document) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack.push(std::mem::replace(doc, next));
        true
    }

    pub fn undo_depth(&self) -> usize {
        self.undo_stack.len()
    }

    pub fn redo_depth(&self) -> usize {
        self.redo_stack.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NodeKind;

    #[test]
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
}
