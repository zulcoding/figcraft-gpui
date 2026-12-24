//! Master-edit mode + component picker actions (RFC 0002 §9/§13,
//! PR31). Editor state only: the document always holds the full
//! canvas + registry, every committed master edit mutates the
//! definition through figcraft-doc's transactional ops and records
//! exactly one undo step, and instances re-expand via resolve.

#[allow(unused_imports)]
use crate::*;

/// One level of the master-edit stack, with the view state to
/// restore on exit (canvas selection/pan/zoom, or the parent
/// master's selection when nested).
pub(crate) struct MasterFrame {
    pub(crate) component: u64,
    pub(crate) variant: u64,
    pub(crate) return_pan: (f32, f32),
    pub(crate) return_zoom: f32,
    pub(crate) return_canvas_selection: Vec<u64>,
    pub(crate) return_master_selection: Vec<u64>,
}

impl CraftApp {
    pub(crate) fn in_master(&self) -> bool {
        !self.master_stack.is_empty()
    }

    /// Current master target `(component, variant)`, if editing.
    pub(crate) fn master_target(&self) -> Option<(u64, u64)> {
        self.master_stack.last().map(|f| (f.component, f.variant))
    }

    pub(crate) fn component_name(&self, component: u64) -> String {
        self.doc
            .components
            .iter()
            .find(|c| c.id == component)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "?".to_string())
    }

    /// Variant label for the banner: prop combination, or "Default"
    /// for the single-variant/no-axes case.
    pub(crate) fn variant_label(&self, component: u64, variant: u64) -> String {
        let Some(def) = self.doc.components.iter().find(|c| c.id == component) else {
            return "?".to_string();
        };
        let Some(v) = def.variants.iter().find(|v| v.id == variant) else {
            return "?".to_string();
        };
        if v.props.is_empty() {
            "Default".to_string()
        } else {
            v.props
                .iter()
                .map(|(axis, value)| format!("{axis}: {value}"))
                .collect::<Vec<_>>()
                .join(", ")
        }
    }

    /// Authored nodes of the edited variant, preorder (instance
    /// boundaries are leaves).
    pub(crate) fn master_authored_nodes(&self) -> Vec<Node> {
        let Some((component, variant)) = self.master_target() else {
            return Vec::new();
        };
        let Some(root) = self
            .doc
            .components
            .iter()
            .find(|c| c.id == component)
            .and_then(|d| d.variants.iter().find(|v| v.id == variant))
            .map(|v| v.root.clone())
        else {
            return Vec::new();
        };
        let mut out = Vec::new();
        fn walk(node: &Node, out: &mut Vec<Node>) {
            out.push(node.clone());
            if node.instance.is_none() {
                for child in &node.children {
                    walk(child, out);
                }
            }
        }
        walk(&root, &mut out);
        out
    }

    pub(crate) fn master_root_id(&self) -> Option<u64> {
        let (component, variant) = self.master_target()?;
        self.doc
            .components
            .iter()
            .find(|c| c.id == component)
            .and_then(|d| d.variants.iter().find(|v| v.id == variant))
            .map(|v| v.root.id)
    }

    pub(crate) fn master_single_selection(&self) -> Option<u64> {
        if self.master_selection.len() == 1 {
            let id = self.master_selection[0];
            let (component, variant) = self.master_target()?;
            if self.doc.master_node(component, variant, id).is_some() {
                return Some(id);
            }
        }
        None
    }

    /// Master selection with no selected ancestor (move/duplicate/
    /// nudge/reparent act once per subtree).
    pub(crate) fn master_top_level_selection(&self) -> Vec<u64> {
        self.master_selection
            .iter()
            .copied()
            .filter(|&id| {
                let mut cur = id;
                while let Some(parent) = self.master_parent_id(cur) {
                    if self.master_selection.contains(&parent) {
                        return false;
                    }
                    cur = parent;
                }
                true
            })
            .collect()
    }

    /// True when `id` sits inside the authored subtree of `ancestor`
    /// in the current master (cache children do not count).
    pub(crate) fn master_is_descendant(&self, ancestor: u64, id: u64) -> bool {
        let mut cur = id;
        while let Some(parent) = self.master_parent_id(cur) {
            if parent == ancestor {
                return true;
            }
            cur = parent;
        }
        false
    }

    pub(crate) fn master_parent_id(&self, id: u64) -> Option<u64> {
        let (component, variant) = self.master_target()?;
        let root = self
            .doc
            .components
            .iter()
            .find(|c| c.id == component)
            .and_then(|d| d.variants.iter().find(|v| v.id == variant))
            .map(|v| &v.root)?;
        fn walk(node: &Node, id: u64) -> Option<u64> {
            if node.instance.is_some() {
                return None;
            }
            for child in &node.children {
                if child.id == id {
                    return Some(node.id);
                }
                if let Some(found) = walk(child, id) {
                    return Some(found);
                }
            }
            None
        }
        walk(root, id)
    }

    /// Solved preview of the edited master for paint/hit-testing.
    pub(crate) fn master_preview(&self, cx: &App) -> Option<figcraft_doc::MasterPreview> {
        let (component, variant) = self.master_target()?;
        let measurer = self.measurer(cx);
        self.doc.master_preview_with(component, variant, &measurer)
    }

    /// Enter master-edit for a component/variant (picker Edit,
    /// Properties Edit master, double-click instance, nested
    /// instance inside a master). Pushes onto the stack so Exit
    /// returns to the previous master or the canvas.
    pub(crate) fn enter_master(&mut self, component: u64, variant: u64, cx: &mut Context<Self>) {
        if self.text_edit.is_some() && !self.commit_text_edit(cx) {
            cx.notify();
            return;
        }
        self.flush_active_field();
        let Some(root_id) = self
            .doc
            .components
            .iter()
            .find(|c| c.id == component)
            .and_then(|d| d.variants.iter().find(|v| v.id == variant))
            .map(|v| v.root.id)
        else {
            self.status = "Component no longer exists".to_string();
            cx.notify();
            return;
        };
        if self
            .master_stack
            .iter()
            .any(|f| f.component == component && f.variant == variant)
        {
            self.status = "Already editing this master".to_string();
            cx.notify();
            return;
        }
        self.master_stack.push(MasterFrame {
            component,
            variant,
            return_pan: self.pan,
            return_zoom: self.zoom,
            return_canvas_selection: self.selection.clone(),
            return_master_selection: self.master_selection.clone(),
        });
        self.master_selection = vec![root_id];
        self.tool = Tool::Select;
        self.drag = Drag::None;
        self.guides.clear();
        self.pan = (80.0, 80.0);
        self.zoom = 1.0;
        self.status = format!(
            "Editing master {} / {} — instances update on each edit, Esc exits",
            self.component_name(component),
            self.variant_label(component, variant)
        );
        cx.notify();
    }

    /// Properties "Edit master" for a nested instance selected
    /// inside another instance's cache (Sol PR32 P3): enters the
    /// NESTED component/variant's master, not the outer owner's.
    /// Guarded to a single cache-descendant instance selection;
    /// anything else is a status-only no-op.
    pub(crate) fn edit_nested_instance_master(&mut self, cx: &mut Context<Self>) {
        let target = self.single_selection().and_then(|sel| {
            if self.doc.is_cache_descendant(sel) {
                self.doc
                    .find(sel)
                    .and_then(|n| n.instance.as_ref())
                    .map(|inst| (inst.component, inst.variant))
            } else {
                None
            }
        });
        match target {
            Some((component, variant)) => self.enter_master(component, variant, cx),
            None => {
                self.status = "Select a nested instance to edit its master".to_string();
                cx.notify();
            }
        }
    }

    /// Exit one master level, restoring the previous view.
    pub(crate) fn exit_master(&mut self, cx: &mut Context<Self>) {
        if self.text_edit.is_some() && !self.commit_text_edit(cx) {
            cx.notify();
            return;
        }
        self.flush_active_field();
        let Some(frame) = self.master_stack.pop() else {
            return;
        };
        self.drag = Drag::None;
        self.guides.clear();
        self.pan = frame.return_pan;
        self.zoom = frame.return_zoom;
        if self.master_stack.is_empty() {
            self.selection = frame.return_canvas_selection;
            self.prune_selection();
            self.master_selection.clear();
            self.status = "Back to canvas — instances updated from master".to_string();
        } else {
            self.master_selection = frame.return_master_selection;
            self.prune_master_selection();
            let (component, variant) = self.master_target().unwrap();
            self.status = format!(
                "Back to master {} / {}",
                self.component_name(component),
                self.variant_label(component, variant)
            );
        }
        // Instances already re-expanded on every committed edit;
        // resolve once more so the canvas paint is current.
        self.relayout(cx);
        cx.notify();
    }

    pub(crate) fn prune_master_selection(&mut self) {
        let Some((component, variant)) = self.master_target() else {
            self.master_selection.clear();
            return;
        };
        self.master_selection
            .retain(|id| self.doc.master_node(component, variant, *id).is_some());
    }

    /// Editor reconciliation (§9.1): after undo/redo/load/delete, a
    /// master target that no longer exists exits master mode with a
    /// status message instead of holding a stale target; pending
    /// picker choices for vanished components are dropped.
    pub(crate) fn reconcile_editor_state(&mut self) {
        if let Some(component) = self.pending_delete_component {
            if !self.doc.components.iter().any(|c| c.id == component) {
                self.pending_delete_component = None;
            }
        }
        if self.active_field == Some(FieldId::ComponentName) {
            let target = self.fields[FieldId::ComponentName.idx()].target;
            if target
                .map(|id| !self.doc.components.iter().any(|c| c.id == id))
                .unwrap_or(true)
            {
                let field = &mut self.fields[FieldId::ComponentName.idx()];
                field.active = false;
                field.target = None;
                self.active_field = None;
            }
        }
        // Drop stack levels whose definition/variant vanished; if
        // any level is gone the whole stack is stale (a nested
        // return path no longer exists), so exit to the canvas.
        let stale = self.master_stack.iter().any(|frame| {
            !self.doc.components.iter().any(|c| {
                c.id == frame.component && c.variants.iter().any(|v| v.id == frame.variant)
            })
        });
        if stale {
            if let Some(first) = self.master_stack.first() {
                self.pan = first.return_pan;
                self.zoom = first.return_zoom;
                self.selection = first.return_canvas_selection.clone();
            }
            self.master_stack.clear();
            self.master_selection.clear();
            self.drag = Drag::None;
            self.prune_selection();
            self.status =
                "Master edit exited: component was removed (undo/redo/delete)".to_string();
        } else {
            self.prune_master_selection();
        }
    }

    /// Record a committed master/picker operation: one history
    /// entry from the pre-op snapshot, prune note in the status.
    pub(crate) fn commit_master_outcome(
        &mut self,
        snapshot: Document,
        outcome: MasterEditOutcome,
        label: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        match outcome {
            MasterEditOutcome::Changed { pruned } => {
                self.history.push_snapshot(snapshot);
                self.relayout(cx);
                self.prune_master_selection();
                self.status = if pruned > 0 {
                    format!("{label} — {pruned} override(s) pruned")
                } else {
                    label.to_string()
                };
                true
            }
            MasterEditOutcome::Unchanged => {
                self.status = "Unchanged".to_string();
                false
            }
            MasterEditOutcome::Refused | MasterEditOutcome::Cycle => {
                self.status = format!("{label} refused: component caps or invalid target");
                false
            }
        }
    }

    /// Picker Insert: instance of the chosen component at the
    /// viewport center, one undo step.
    pub(crate) fn insert_instance_of(&mut self, component: u64, cx: &mut Context<Self>) {
        if self.in_master() {
            self.status = "Exit master edit to insert instances on the canvas".to_string();
            cx.notify();
            return;
        }
        let (_, _, cw, ch) = self.canvas_rect.get();
        let x = (cw / 2.0 - self.pan.0) / self.zoom;
        let y = (ch / 2.0 - self.pan.1) / self.zoom;
        let snapshot = self.doc.clone();
        match self.doc.insert_instance(component, x, y) {
            Some(id) if self.relayout(cx) => {
                self.history.push_snapshot(snapshot);
                self.selection = vec![id];
                self.status = format!("Instance of {} inserted", self.component_name(component));
            }
            Some(_) => {
                self.doc = snapshot;
                self.status = "Insert instance refused: resolve failed".to_string();
            }
            None => {
                self.status = "Insert instance refused: component caps or allocator".to_string();
            }
        }
        cx.notify();
    }

    /// Picker Delete: with instances, arm the detach-all-or-cancel
    /// choice (D5); without, delete immediately. One undo step.
    pub(crate) fn request_delete_component(&mut self, component: u64, cx: &mut Context<Self>) {
        if self.in_master() {
            self.status = "Exit master edit to delete components".to_string();
            cx.notify();
            return;
        }
        let instances = self.doc.component_instance_count(component);
        if instances > 0 {
            self.pending_delete_component = Some(component);
            self.status = format!(
                "{} has {instances} instance(s): detach all or cancel",
                self.component_name(component)
            );
            cx.notify();
            return;
        }
        self.delete_component_action(component, false, cx);
    }

    pub(crate) fn delete_component_action(
        &mut self,
        component: u64,
        detach_all: bool,
        cx: &mut Context<Self>,
    ) {
        let name = self.component_name(component);
        let snapshot = self.doc.clone();
        // Measured detach-all bake (Dot PR32): instances baked
        // into plain frames freeze the painted bounds, not the
        // approximate measurer's.
        let measurer = self.paint_measurer();
        match self
            .doc
            .delete_component_with(component, detach_all, &measurer)
        {
            DeleteComponentOutcome::Deleted { detached, pruned } => {
                self.history.push_snapshot(snapshot);
                self.pending_delete_component = None;
                self.prune_selection();
                self.relayout(cx);
                self.reconcile_editor_state();
                self.status = format!(
                    "Component '{name}' deleted ({detached} instance(s) detached{})",
                    if pruned > 0 {
                        format!(", {pruned} override(s) pruned")
                    } else {
                        String::new()
                    }
                );
            }
            DeleteComponentOutcome::NeedsChoice { instances } => {
                self.pending_delete_component = Some(component);
                self.status = format!("'{name}' has {instances} instance(s): detach all or cancel");
            }
            DeleteComponentOutcome::NotFound => {
                self.pending_delete_component = None;
                self.status = "Component no longer exists".to_string();
            }
            DeleteComponentOutcome::Refused => {
                self.status =
                    "Delete refused: component caps or id allocator exhausted".to_string();
            }
        }
        cx.notify();
    }

    pub(crate) fn cancel_delete_component(&mut self, cx: &mut Context<Self>) {
        self.pending_delete_component = None;
        self.status = "Delete cancelled".to_string();
        cx.notify();
    }

    /// Activate the component-rename field (picker row or banner).
    pub(crate) fn activate_component_rename(
        &mut self,
        component: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.text_edit.is_some() && !self.commit_text_edit(cx) {
            cx.notify();
            return;
        }
        self.flush_active_field();
        let Some(def) = self.doc.components.iter().find(|c| c.id == component) else {
            self.status = "Component no longer exists".to_string();
            cx.notify();
            return;
        };
        let value = def.name.clone();
        let focus = self.fields[FieldId::ComponentName.idx()].focus.clone();
        let field = &mut self.fields[FieldId::ComponentName.idx()];
        field.input.reset(value.clone(), true);
        field.original = value;
        field.target = Some(component);
        field.active = true;
        field.error = false;
        self.active_field = Some(FieldId::ComponentName);
        self.status = "Rename component — Enter commit, Esc cancel".to_string();
        window.focus(&focus, cx);
        cx.notify();
    }
    // -- Overrides / detach / swap (RFC 0002 §7/§9, PR32) -----------
    // Every action: snapshot first, one history entry on commit,
    // none on unchanged/refused; selection is reconciled to nodes
    // that still exist after re-expansion (cache ids survive by
    // semantic identity, §6.3, except across swap/detach where the
    // instance node itself is the stable selection).

    /// Whether the single canvas selection is a cache node whose
    /// `(path, kind)` currently carries an override (Properties
    /// "overridden" affordance + per-field reset).
    pub(crate) fn cache_field_overridden(&self, kind: OverrideKind) -> bool {
        let Some(sel) = self.single_selection() else {
            return false;
        };
        let resolved = self.doc.cache_override_path(sel);
        self.cache_field_overridden_at(resolved.as_ref(), kind)
    }

    /// Marker check against an ALREADY resolved `(owner, path)`
    /// (Sol PR32): Properties resolves the selected cache node
    /// once per render and asks this for every field kind
    /// (Layout/Text/FontSize/Fill), instead of re-walking the
    /// document — past any large earlier subtree — per marker.
    pub(crate) fn cache_field_overridden_at(
        &self,
        resolved: Option<&(u64, Vec<OverrideSegment>)>,
        kind: OverrideKind,
    ) -> bool {
        let Some((owner, path)) = resolved else {
            return false;
        };
        // Borrowed predicate (Sol PR32): never clone the
        // stored payload (up to 1 MiB of Text) for a marker.
        self.doc.has_override(*owner, path, kind)
    }

    /// Apply one override value to the selected cache node through
    /// the doc API. Returns true when committed or unchanged (the
    /// field may deactivate), false when refused (field keeps its
    /// buffer, like other invalid commits).
    pub(crate) fn apply_cache_override(&mut self, value: OverrideValue, label: &str) -> bool {
        let Some(sel) = self.single_selection() else {
            return false;
        };
        let Some((owner, path)) = self.doc.cache_override_path(sel) else {
            self.status = "Select a node inside an instance to override it".to_string();
            return false;
        };
        self.apply_cache_override_at(owner, &path, value, label)
    }

    /// Apply one override to an explicitly captured `(owner, path)`
    /// (Sol PR32 P2): the inline text session commits through here
    /// with the identity captured when it opened, never through
    /// whatever the selection happens to be at commit time.
    ///
    /// One measured transaction (Sol PR32): the doc op resolves
    /// with the app's paint measurer before this records history,
    /// so committed Hug/auto-layout bounds are the rendered
    /// bounds; on refusal the document is exactly as before and
    /// no history is recorded, so callers keep their editor/field
    /// buffer open.
    pub(crate) fn apply_cache_override_at(
        &mut self,
        owner: u64,
        path: &[OverrideSegment],
        value: OverrideValue,
        label: &str,
    ) -> bool {
        // One transaction snapshot (Sol PR32): the doc op's
        // rollback clone becomes the history entry on commit,
        // so a cap-refused edit never pays for two full copies
        // of the expanded document.
        let measurer = self.paint_measurer();
        match self
            .doc
            .set_override_with_snapshot(owner, path, value, &measurer)
        {
            (SetOverrideOutcome::Set, Some(snapshot)) => {
                self.history.push_snapshot(snapshot);
                self.prune_selection();
                self.status = format!("Override set: {label}");
                true
            }
            (SetOverrideOutcome::Unchanged, _) => {
                self.status = "Unchanged".to_string();
                true
            }
            // `Set` without its snapshot cannot happen (the doc
            // transaction always returns it); treat it as a
            // refusal rather than record no history for a
            // committed edit.
            (SetOverrideOutcome::Set, None) | (SetOverrideOutcome::Refused, _) => {
                self.status = "Override refused: not overridable here, or component caps exceeded"
                    .to_string();
                false
            }
        }
    }

    /// Explicitly pin the displayed cache text as an override
    /// (Sol PR32 P3): equal-to-master text is a real override the
    /// editors cannot express, because an untouched commit is a
    /// no-op. This action — and only this action — stores the
    /// current value even when it equals the master's, so later
    /// master edits no longer change this instance's label.
    pub(crate) fn pin_cache_text_override(&mut self, cx: &mut Context<Self>) {
        if !self.finish_inline_edit(cx) {
            return;
        }
        self.flush_active_field();
        let Some(sel) = self.single_selection() else {
            cx.notify();
            return;
        };
        let Some(node) = self.doc.find(sel) else {
            cx.notify();
            return;
        };
        if node.kind != NodeKind::Text || node.instance.is_some() {
            self.status = "Select a text node inside an instance to pin its text".to_string();
            cx.notify();
            return;
        }
        if self.cache_field_overridden(OverrideKind::Text) {
            self.status = "Text already pinned by an override".to_string();
            cx.notify();
            return;
        }
        let text = node.text.clone();
        if self.apply_cache_override(OverrideValue::Text(text), "Text (pinned)") {
            self.status = "Text pinned — master edits will not change this instance".to_string();
        }
        cx.notify();
    }

    /// Per-field reset for the selected cache node (§7.4).
    /// Measured transaction like `apply_cache_override_at`: the
    /// reset resolves with the paint measurer before history is
    /// recorded; refusal mutates nothing and records nothing.
    pub(crate) fn reset_cache_override(&mut self, kind: OverrideKind, cx: &mut Context<Self>) {
        if !self.finish_inline_edit(cx) {
            return;
        }
        self.flush_active_field();
        let Some(sel) = self.single_selection() else {
            return;
        };
        let Some((owner, path)) = self.doc.cache_override_path(sel) else {
            return;
        };
        self.reset_override_measured(owner, &path, kind);
        cx.notify();
    }

    /// Shared measured reset for the per-field and by-path
    /// actions: history only after the measured resolve inside
    /// the doc transaction succeeds; a present-but-refused reset
    /// is reported as refused, not as a missing override.
    fn reset_override_measured(
        &mut self,
        owner: u64,
        path: &[OverrideSegment],
        kind: OverrideKind,
    ) {
        if !self.doc.has_override(owner, path, kind) {
            self.status = "No such override to reset".to_string();
            return;
        }
        let measurer = self.paint_measurer();
        let (reset, snapshot) = self
            .doc
            .reset_override_with_snapshot(owner, path, kind, &measurer);
        if let (true, Some(snapshot)) = (reset, snapshot) {
            self.history.push_snapshot(snapshot);
            self.prune_selection();
            // Neutral wording (Sol PR32): removing the owner's
            // override may reveal an authored nested instance's
            // own override, so do not promise master tracking.
            self.status = format!("Override reset: {kind:?} override removed from this instance");
        } else {
            self.status = "Override reset refused: resolve failed (component caps or id allocator)"
                .to_string();
        }
    }

    /// Reset one stored override addressed by path (Properties
    /// override list on the instance / cache selection).
    pub(crate) fn reset_override_at(
        &mut self,
        owner: u64,
        path: Vec<OverrideSegment>,
        kind: OverrideKind,
        cx: &mut Context<Self>,
    ) {
        if !self.finish_inline_edit(cx) {
            return;
        }
        self.flush_active_field();
        self.reset_override_measured(owner, &path, kind);
        cx.notify();
    }

    /// Reset every override on the selected instance (or on the
    /// owner of the selected cache node), §13. Measured
    /// transaction: history only after the measured resolve
    /// inside the doc op succeeds.
    pub(crate) fn reset_all_overrides_selection(&mut self, cx: &mut Context<Self>) {
        if !self.finish_inline_edit(cx) {
            return;
        }
        self.flush_active_field();
        let Some(owner) = self.selected_instance_owner() else {
            self.status = "Select an instance to reset its overrides".to_string();
            cx.notify();
            return;
        };
        let present = self
            .doc
            .find(owner)
            .and_then(|n| n.instance.as_ref())
            .map(|inst| inst.overrides.len())
            .unwrap_or(0);
        let measurer = self.paint_measurer();
        let (dropped, snapshot) = self.doc.reset_all_overrides_with_snapshot(owner, &measurer);
        if dropped > 0 {
            if let Some(snapshot) = snapshot {
                self.history.push_snapshot(snapshot);
            }
            self.prune_selection();
            // As above: nested authored overrides may remain.
            self.status = format!("Reset {dropped} override(s) from this instance");
        } else if present > 0 {
            self.status =
                "Reset overrides refused: resolve failed (component caps or id allocator)"
                    .to_string();
        } else {
            self.status = "No overrides to reset".to_string();
        }
        cx.notify();
    }

    /// Detach the selected instance into a plain frame (§9.3),
    /// baking overrides into authored children. Measured
    /// transaction (Dot PR32): the doc op resolves with the
    /// app's paint measurer before the bake and again before
    /// this records history, so a non-auto Hug instance's
    /// painted extent — not the approximate measurer's — is
    /// what freezes into the detached frame. One transaction
    /// snapshot becomes the history entry, like swap/overrides.
    pub(crate) fn detach_selection(&mut self, cx: &mut Context<Self>) {
        if !self.finish_inline_edit(cx) {
            return;
        }
        self.flush_active_field();
        let Some(owner) = self.selected_instance_owner() else {
            self.status = "Select an instance to detach".to_string();
            cx.notify();
            return;
        };
        let measurer = self.paint_measurer();
        match self.doc.detach_instance_with_snapshot(owner, &measurer) {
            (true, Some(snapshot)) => {
                if self.relayout(cx) {
                    self.history.push_snapshot(snapshot);
                    self.selection = vec![owner];
                    self.status =
                        "Instance detached — plain frame, appearance preserved".to_string();
                } else {
                    self.doc = snapshot;
                    self.status = "Detach refused: component caps or id allocator".to_string();
                }
            }
            // `true` without its snapshot cannot happen (the
            // doc transaction always returns it); a refusal has
            // already restored the exact prior document, so
            // record no history either way.
            (true, None) | (false, _) => {
                self.status = "Detach refused: component caps or id allocator".to_string();
            }
        }
        cx.notify();
    }

    /// Swap the selected instance to another component (§7.5):
    /// overrides drop, count surfaced in the status line.
    pub(crate) fn swap_selection_component(&mut self, component: u64, cx: &mut Context<Self>) {
        if !self.finish_inline_edit(cx) {
            return;
        }
        self.flush_active_field();
        let Some(owner) = self.selected_instance_owner() else {
            self.status = "Select an instance to swap".to_string();
            cx.notify();
            return;
        };
        // One transaction snapshot (Sol PR32): the doc op's
        // rollback clone becomes the history entry on commit
        // (and the restore point if the measured relayout
        // refuses), so a cap-refused swap never holds two
        // full copies of the expanded document at once.
        match self.doc.swap_component_with_snapshot(owner, component) {
            (SwapComponentOutcome::Swapped { dropped }, Some(snapshot)) => {
                if self.relayout(cx) {
                    self.history.push_snapshot(snapshot);
                    self.selection = vec![owner];
                    // Chooser served its purpose (Sol PR32): the
                    // component changed, so it closes and its
                    // page resets rather than listing targets
                    // for the new component unasked.
                    self.swap_picker_open = false;
                    self.swap_page_idx = 0;
                    self.status = format!(
                        "Swapped to {}{}",
                        self.component_name(component),
                        if dropped > 0 {
                            format!(" — {dropped} override(s) dropped")
                        } else {
                            String::new()
                        }
                    );
                } else {
                    self.doc = snapshot;
                    self.status = "Swap refused: resolve failed".to_string();
                }
            }
            (SwapComponentOutcome::Unchanged, _) => {
                self.status = "Already an instance of that component".to_string();
            }
            // `Swapped` without its snapshot cannot happen (the
            // doc transaction always returns it); treat it as a
            // refusal rather than record no history for a
            // committed swap.
            (SwapComponentOutcome::Swapped { .. }, None) | (SwapComponentOutcome::Refused, _) => {
                self.status = "Swap refused: component caps or unknown component".to_string();
            }
        }
        cx.notify();
    }

    // -- Variants (RFC 0002 §7.5/§9.2, PR33) --------------------------
    // Properties instance actions: one selector per axis, the
    // direct list of existing variants, Add axis / Add value /
    // Duplicate variant / Remove variant. Every action finishes
    // any inline edit first, flushes the active field, commits
    // through the doc transaction (its ONE snapshot becomes the
    // history entry after the measured relayout, swap pattern),
    // and records no history for a no-op/refusal — a missing
    // axis combination is a status-only no-op (§7.5).

    /// Shared gate for variant actions: the selected canvas
    /// instance owner plus its `(component, variant)`, or a
    /// status-only refusal. Definition edits from Properties
    /// happen on the canvas; inside master-edit the variant
    /// being edited is the target, not the canvas selection.
    fn variant_action_target(&mut self, cx: &mut Context<Self>) -> Option<(u64, u64, u64)> {
        if !self.finish_inline_edit(cx) {
            return None;
        }
        self.flush_active_field();
        if self.in_master() {
            self.status = "Exit master edit to change variants".to_string();
            cx.notify();
            return None;
        }
        let Some(owner) = self.selected_instance_owner() else {
            self.status = "Select an instance to change its variant".to_string();
            cx.notify();
            return None;
        };
        let Some((component, variant)) = self
            .doc
            .find(owner)
            .and_then(|n| n.instance.as_ref())
            .map(|inst| (inst.component, inst.variant))
        else {
            self.status = "Select an instance to change its variant".to_string();
            cx.notify();
            return None;
        };
        Some((owner, component, variant))
    }

    /// Commit a variant edit whose doc transaction already
    /// succeeded: measured relayout first, then the ONE
    /// transaction snapshot becomes the single history entry;
    /// a refused relayout restores the snapshot exactly and
    /// records nothing (swap pattern).
    fn commit_variant_edit(
        &mut self,
        owner: u64,
        snapshot: Document,
        status: String,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.relayout(cx) {
            self.history.push_snapshot(snapshot);
            self.selection = vec![owner];
            self.status = status;
            true
        } else {
            self.doc = snapshot;
            self.status = "Variant edit refused: resolve failed".to_string();
            false
        }
    }

    /// Direct variant-list switch (§7.5): overrides that still
    /// resolve in the target variant are kept, the dropped
    /// count is surfaced.
    pub(crate) fn switch_selection_variant(&mut self, variant: u64, cx: &mut Context<Self>) {
        let Some((owner, component, _)) = self.variant_action_target(cx) else {
            return;
        };
        let result = self.doc.switch_variant_with_snapshot(owner, variant);
        self.apply_variant_switch(owner, component, result, cx);
        cx.notify();
    }

    /// Axis-selector switch (§7.5): an exact combination that
    /// does not exist is a status-only no-op; the direct
    /// variant list below the selectors always reaches every
    /// existing variant, so sparse combinations are no trap.
    pub(crate) fn switch_selection_axis(
        &mut self,
        axis: String,
        value: String,
        cx: &mut Context<Self>,
    ) {
        let Some((owner, component, _)) = self.variant_action_target(cx) else {
            return;
        };
        let result = self
            .doc
            .switch_variant_axis_with_snapshot(owner, &axis, &value);
        if result.0 == SwitchVariantOutcome::MissingCombo {
            self.status = format!(
                "No variant with {axis}: {value} in this combination — \
                 choose an existing variant below"
            );
            cx.notify();
            return;
        }
        self.apply_variant_switch(owner, component, result, cx);
        cx.notify();
    }

    fn apply_variant_switch(
        &mut self,
        owner: u64,
        component: u64,
        result: (SwitchVariantOutcome, Option<Document>),
        cx: &mut Context<Self>,
    ) {
        match result {
            (SwitchVariantOutcome::Switched { dropped }, Some(snapshot)) => {
                let variant = self
                    .doc
                    .find(owner)
                    .and_then(|n| n.instance.as_ref())
                    .map(|inst| inst.variant)
                    .unwrap_or(0);
                let status = format!(
                    "Variant: {}{}",
                    self.variant_label(component, variant),
                    if dropped > 0 {
                        format!(" — {dropped} override(s) dropped")
                    } else {
                        String::new()
                    }
                );
                self.commit_variant_edit(owner, snapshot, status, cx);
            }
            (SwitchVariantOutcome::Unchanged, _) => {
                self.status = "Already on that variant".to_string();
            }
            (SwitchVariantOutcome::MissingCombo, _) => {
                self.status =
                    "That variant combination does not exist — choose an existing variant below"
                        .to_string();
            }
            // `Switched` without its snapshot cannot happen
            // (the doc transaction always returns it); treat it
            // as a refusal rather than record no history for a
            // committed switch.
            (SwitchVariantOutcome::Switched { .. }, None) | (SwitchVariantOutcome::Refused, _) => {
                self.status =
                    "Variant switch refused: component caps or unknown variant".to_string();
            }
        }
    }

    /// Add axis (Properties affordance): the axis is named
    /// `Axis N` (first unused N) with values `Value 1` /
    /// `Value 2`, so the flow is immediately usable — existing
    /// variants read `Value 1`, Duplicate variant creates the
    /// first unused neighboring combination and selects it,
    /// Edit master
    /// restyles it. Renaming axes/values is not in v1 scope.
    pub(crate) fn add_axis_selection(&mut self, cx: &mut Context<Self>) {
        let Some((owner, component, _)) = self.variant_action_target(cx) else {
            return;
        };
        let Some(name) = self
            .doc
            .components
            .iter()
            .find(|c| c.id == component)
            .map(|def| {
                let mut n = def.axes.len() + 1;
                loop {
                    let candidate = format!("Axis {n}");
                    if def.axes.iter().all(|axis| axis.name != candidate) {
                        break candidate;
                    }
                    n += 1;
                }
            })
        else {
            self.status = "Component no longer exists".to_string();
            cx.notify();
            return;
        };
        let values = vec!["Value 1".to_string(), "Value 2".to_string()];
        match self.doc.add_axis_with_snapshot(component, &name, &values) {
            (AddAxisOutcome::Added, Some(snapshot)) => {
                let status = format!(
                    "Axis '{name}' added — existing variants are 'Value 1'; \
                     Duplicate variant creates the first unused neighboring combination"
                );
                self.commit_variant_edit(owner, snapshot, status, cx);
            }
            (AddAxisOutcome::Collision, _) => {
                self.status = format!("Axis '{name}' already exists");
            }
            (AddAxisOutcome::Added, None)
            | (AddAxisOutcome::Invalid, _)
            | (AddAxisOutcome::NotFound, _)
            | (AddAxisOutcome::Refused, _) => {
                self.status = "Add axis refused: component caps or unknown component".to_string();
            }
        }
        cx.notify();
    }

    /// Add value to one axis (Properties affordance): appends
    /// `Value N` (first unused N on that axis). Creates no
    /// variant by itself (§9.2); Duplicate variant then
    /// materializes a combination using it.
    pub(crate) fn add_axis_value_selection(&mut self, axis: String, cx: &mut Context<Self>) {
        let Some((owner, component, _)) = self.variant_action_target(cx) else {
            return;
        };
        let Some(value) = self
            .doc
            .components
            .iter()
            .find(|c| c.id == component)
            .and_then(|def| def.axes.iter().find(|a| a.name == axis))
            .map(|axis_def| {
                let mut n = axis_def.values.len() + 1;
                loop {
                    let candidate = format!("Value {n}");
                    if axis_def.values.iter().all(|v| v != &candidate) {
                        break candidate;
                    }
                    n += 1;
                }
            })
        else {
            self.status = "Axis no longer exists".to_string();
            cx.notify();
            return;
        };
        match self
            .doc
            .add_axis_value_with_snapshot(component, &axis, &value)
        {
            (AddAxisValueOutcome::Added, Some(snapshot)) => {
                let status = format!(
                    "Value '{value}' added to {axis} — no variant created yet; \
                     Duplicate variant creates the first unused neighboring combination"
                );
                self.commit_variant_edit(owner, snapshot, status, cx);
            }
            (AddAxisValueOutcome::Duplicate, _) => {
                self.status = format!("{axis} already has value '{value}'");
            }
            (AddAxisValueOutcome::Added, None)
            | (AddAxisValueOutcome::Invalid, _)
            | (AddAxisValueOutcome::NotFound, _)
            | (AddAxisValueOutcome::Refused, _) => {
                self.status = "Add value refused: component caps or unknown axis".to_string();
            }
        }
        cx.notify();
    }

    /// Duplicate the selected instance's variant under the next
    /// unused combination reachable by changing one axis value,
    /// and switch the instance to the copy — one undo step for
    /// both halves (the duplicate's snapshot is the history
    /// entry; the intermediate switch snapshot is dropped, and
    /// any failure restores the pre-duplicate document). Keys
    /// are preserved, so the switch drops no overrides; Edit
    /// master then restyles the new variant. With no axes, or
    /// every one-axis combination taken, this is a status-only
    /// no-op pointing at Add axis / Add value.
    pub(crate) fn duplicate_selection_variant(&mut self, cx: &mut Context<Self>) {
        let Some((owner, component, variant)) = self.variant_action_target(cx) else {
            return;
        };
        let Some(candidate) = self.next_unused_variant_combo(component, variant) else {
            self.status = if self
                .doc
                .components
                .iter()
                .find(|c| c.id == component)
                .map(|def| def.axes.is_empty())
                .unwrap_or(true)
            {
                "Add an axis first — a variant needs a new combination to duplicate into"
                    .to_string()
            } else {
                "Every one-axis combination already exists — add a value or an axis first"
                    .to_string()
            };
            cx.notify();
            return;
        };
        let (outcome, snapshot) = self
            .doc
            .duplicate_variant_with_snapshot(component, variant, &candidate);
        let (
            DuplicateVariantOutcome::Duplicated {
                variant: new_variant,
            },
            Some(snapshot),
        ) = (outcome, snapshot)
        else {
            self.status = match outcome {
                DuplicateVariantOutcome::DuplicateCombo => {
                    "That variant combination already exists".to_string()
                }
                _ => "Duplicate variant refused: component caps or allocator".to_string(),
            };
            cx.notify();
            return;
        };
        // Switch onto the copy inside the same undo step. The
        // copy shares the source tree's keys, so this drops no
        // overrides; if it somehow refuses, the whole action
        // rolls back to the pre-duplicate snapshot.
        match self.doc.switch_variant_with_snapshot(owner, new_variant) {
            (SwitchVariantOutcome::Switched { dropped }, Some(_intermediate)) => {
                let total = self
                    .doc
                    .components
                    .iter()
                    .find(|c| c.id == component)
                    .map(|def| def.variants.len())
                    .unwrap_or(1);
                let status = format!(
                    "Variant duplicated and selected: {}{} — Edit master to restyle it",
                    self.variant_label(component, new_variant),
                    if dropped > 0 {
                        format!(" — {dropped} override(s) dropped")
                    } else {
                        String::new()
                    }
                );
                if self.commit_variant_edit(owner, snapshot, status, cx) {
                    // Show the new variant: it was appended, so
                    // page the direct list to its window.
                    self.variant_page_key = Some((owner, component));
                    self.variant_page_idx =
                        (total - 1) / crate::panels::properties::VARIANT_PAGE_SIZE;
                }
            }
            _ => {
                self.doc = snapshot;
                self.status = "Duplicate variant refused: switch to the copy failed".to_string();
            }
        }
        cx.notify();
    }

    /// Next unused prop combination reachable from `variant` by
    /// changing exactly one axis value, in axis-declaration /
    /// value order. Bounded by axes × values candidate checks
    /// against one hash set of existing canonical combinations;
    /// computed on click only, never per render. `None` when
    /// there are no axes or every one-axis neighbour exists
    /// (multi-axis combinations remain reachable by duplicating
    /// from a nearer variant, or after Add value / Add axis).
    fn next_unused_variant_combo(
        &self,
        component: u64,
        variant: u64,
    ) -> Option<Vec<(String, String)>> {
        let def = self.doc.components.iter().find(|c| c.id == component)?;
        if def.axes.is_empty() {
            return None;
        }
        let current = def.variants.iter().find(|v| v.id == variant)?;
        let canonical = |props: &[(String, String)]| -> Option<Vec<(String, String)>> {
            let mut out = Vec::with_capacity(def.axes.len());
            for axis in &def.axes {
                let value = props
                    .iter()
                    .find(|(name, _)| name == &axis.name)
                    .map(|(_, value)| value.clone())?;
                out.push((axis.name.clone(), value));
            }
            Some(out)
        };
        let current = canonical(&current.props)?;
        let existing: HashSet<Vec<(String, String)>> = def
            .variants
            .iter()
            .filter_map(|v| canonical(&v.props))
            .collect();
        for (axis_idx, axis) in def.axes.iter().enumerate() {
            for value in &axis.values {
                if *value == current[axis_idx].1 {
                    continue;
                }
                let mut candidate = current.clone();
                candidate[axis_idx].1 = value.clone();
                if !existing.contains(&candidate) {
                    return Some(candidate);
                }
            }
        }
        None
    }

    /// Remove the selected instance's variant (§9.2): instances
    /// referencing it (this one included) reassign to the
    /// earliest remaining variant in the same undo step,
    /// dropped overrides surfaced. The last variant cannot be
    /// removed.
    pub(crate) fn remove_selection_variant(&mut self, cx: &mut Context<Self>) {
        let Some((owner, component, variant)) = self.variant_action_target(cx) else {
            return;
        };
        let removed_label = self.variant_label(component, variant);
        match self.doc.remove_variant_with_snapshot(component, variant) {
            (
                RemoveVariantOutcome::Removed {
                    reassigned,
                    dropped,
                    ..
                },
                Some(snapshot),
            ) => {
                let target = self
                    .doc
                    .find(owner)
                    .and_then(|n| n.instance.as_ref())
                    .map(|inst| inst.variant)
                    .unwrap_or(0);
                let status = format!(
                    "Variant {removed_label} removed — {reassigned} instance(s) \
                     reassigned to {}{}",
                    self.variant_label(component, target),
                    if dropped > 0 {
                        format!(", {dropped} override(s) dropped")
                    } else {
                        String::new()
                    }
                );
                if self.commit_variant_edit(owner, snapshot, status, cx) {
                    // A master-edit stack level may have targeted
                    // the removed variant (§9.1 reconciliation).
                    self.reconcile_editor_state();
                }
            }
            (RemoveVariantOutcome::LastVariant, _) => {
                self.status =
                    "Cannot remove the only variant — delete the component instead".to_string();
            }
            (RemoveVariantOutcome::Removed { .. }, None)
            | (RemoveVariantOutcome::NotFound, _)
            | (RemoveVariantOutcome::Refused, _) => {
                self.status =
                    "Remove variant refused: component caps or unknown variant".to_string();
            }
        }
        cx.notify();
    }

    /// The authored canvas instance the current single selection
    /// belongs to: itself when an instance is selected, its
    /// outermost owner when a cache node is selected.
    pub(crate) fn selected_instance_owner(&self) -> Option<u64> {
        let sel = self.single_selection()?;
        if self.doc.is_instance(sel) && !self.doc.is_cache_descendant(sel) {
            return Some(sel);
        }
        self.doc.outermost_instance_ancestor(sel)
    }

    /// Select a cache node of an instance (Properties target list):
    /// enters instance context without touching the document.
    pub(crate) fn select_cache_node(&mut self, cache_id: u64, cx: &mut Context<Self>) {
        // Target navigation (Sol PR32 P2): finish any inline edit
        // against its captured node BEFORE selection moves; a
        // refused commit keeps the session and the selection.
        if !self.finish_inline_edit(cx) {
            return;
        }
        self.flush_active_field();
        if self.doc.is_cache_descendant(cache_id) {
            self.selection = vec![cache_id];
            self.status =
                "Inside instance — edit fields to set overrides, Esc/click outside to leave"
                    .to_string();
        }
        cx.notify();
    }
}
