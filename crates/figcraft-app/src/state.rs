#[allow(unused_imports)]
use crate::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Tool {
    Select,
    Frame,
    Rectangle,
    Ellipse,
    Text,
}

impl Tool {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Tool::Select => "Select",
            Tool::Frame => "Frame",
            Tool::Rectangle => "Rect",
            Tool::Ellipse => "Ellipse",
            Tool::Text => "Text",
        }
    }

    pub(crate) fn shortcut(&self) -> &'static str {
        match self {
            Tool::Select => "V",
            Tool::Frame => "F",
            Tool::Rectangle => "R",
            Tool::Ellipse => "O",
            Tool::Text => "T",
        }
    }

    pub(crate) fn kind(&self) -> Option<NodeKind> {
        match self {
            Tool::Frame => Some(NodeKind::Frame),
            Tool::Rectangle => Some(NodeKind::Rectangle),
            Tool::Ellipse => Some(NodeKind::Ellipse),
            Tool::Text => Some(NodeKind::Text),
            Tool::Select => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum FieldId {
    Name,
    Text,
    X,
    Y,
    W,
    H,
    Hex,
    Gap,
    PadLeft,
    PadRight,
    PadTop,
    PadBottom,
    /// Component rename field in the picker/banner; `target` is a
    /// component id, not a node id.
    ComponentName,
    /// Font size: plain text intent, or a FontSize override when a
    /// cache text node is selected (RFC 0002 §7.1, PR32).
    FontSize,
}

impl FieldId {
    pub(crate) fn idx(&self) -> usize {
        match self {
            FieldId::Name => 0,
            FieldId::Text => 1,
            FieldId::X => 2,
            FieldId::Y => 3,
            FieldId::W => 4,
            FieldId::H => 5,
            FieldId::Hex => 6,
            FieldId::Gap => 7,
            FieldId::PadLeft => 8,
            FieldId::PadRight => 9,
            FieldId::PadTop => 10,
            FieldId::PadBottom => 11,
            FieldId::ComponentName => 12,
            FieldId::FontSize => 13,
        }
    }
}

/// One Properties field: shared `TextInput` primitive + focus +
/// the node/value it was activated for. `target`/`original` guard
/// against committing a stale buffer onto a changed selection or
/// recording history for an unchanged (display-rounded) value.
pub(crate) struct TextField {
    pub(crate) input: TextInput,
    pub(crate) focus: FocusHandle,
    pub(crate) active: bool,
    pub(crate) error: bool,
    pub(crate) target: Option<u64>,
    pub(crate) original: String,
    /// Painted bounds (window coords), for IME candidate anchoring.
    pub(crate) bounds: Rc<Cell<(f32, f32, f32, f32)>>,
}

impl TextField {
    pub(crate) fn new(cx: &mut App) -> Self {
        Self {
            input: TextInput::default(),
            focus: cx.focus_handle(),
            active: false,
            error: false,
            target: None,
            original: String::new(),
            bounds: Rc::new(Cell::new((0.0, 0.0, 0.0, 0.0))),
        }
    }
}

/// Characters that can ever validate in a field; everything else is
/// dropped on IME commit/paste (single-line always).
pub(crate) fn sanitize_field_text(id: FieldId, text: &str) -> String {
    text.chars()
        .filter(|c| match id {
            FieldId::X
            | FieldId::Y
            | FieldId::W
            | FieldId::H
            | FieldId::Gap
            | FieldId::PadLeft
            | FieldId::PadRight
            | FieldId::PadTop
            | FieldId::PadBottom
            | FieldId::FontSize => {
                c.is_ascii_digit() || matches!(c, '.' | ',' | '-' | '+' | 'e' | 'E' | 'p' | 'x')
            }
            FieldId::Hex => c.is_ascii_hexdigit() || *c == '#',
            FieldId::Name | FieldId::Text | FieldId::ComponentName => !c.is_control(),
        })
        .collect()
}

/// Parse a Properties number: trims, optional `px` suffix, decimal
/// comma accepted (id locale). Rejects non-finite/absurd values.
pub(crate) fn parse_field_number(buffer: &str) -> Option<f32> {
    let t = buffer
        .trim()
        .strip_suffix("px")
        .unwrap_or(buffer.trim())
        .trim();
    let t = if t.contains(',') && !t.contains('.') {
        t.replace(',', ".")
    } else {
        t.to_string()
    };
    let v: f32 = t.parse().ok()?;
    (v.is_finite() && v.abs() <= 100_000.0).then_some(v)
}

/// Gap/padding input (RFC §8.2): finite values clamp to `0..=1e6`
/// before intent is written instead of erroring.
pub(crate) fn parse_layout_number(buffer: &str) -> Option<f32> {
    let t = buffer
        .trim()
        .strip_suffix("px")
        .unwrap_or(buffer.trim())
        .trim();
    let t = if t.contains(',') && !t.contains('.') {
        t.replace(',', ".")
    } else {
        t.to_string()
    };
    let v: f32 = t.parse().ok()?;
    v.is_finite().then(|| v.clamp(0.0, 1e6))
}

/// w/h editable iff effective sizing is Fixed (unsupported Hug on a
/// leaf/freeform frame behaves as Fixed, RFC §5.2).
pub(crate) fn axis_editable(n: &Node, width_axis: bool) -> bool {
    let mode = if width_axis {
        n.sizing.width.mode
    } else {
        n.sizing.height.mode
    };
    let hug_supported = (n.kind == NodeKind::Frame && n.layout.is_some())
        || n.kind == NodeKind::Text
        || n.instance.is_some();
    mode == SizeMode::Fixed || (mode == SizeMode::Hug && !hug_supported)
}
/// Hug selector offered only where Hug is active (RFC §5.2).
pub(crate) fn hug_offered(n: &Node) -> bool {
    (n.kind == NodeKind::Frame && n.layout.is_some())
        || n.kind == NodeKind::Text
        || n.instance.is_some()
}

pub(crate) enum Drag {
    None,
    Pan {
        last: (f32, f32),
    },
    Create {
        kind: NodeKind,
        start: (f32, f32),
        cur: (f32, f32),
        snapshot: Document,
    },
    Move {
        start_world: (f32, f32),
        orig_bbox: Rect,
        snapshot: Document,
        valid: bool,
    },
    /// Managed-child drag (RFC §9): document untouched until drop;
    /// ghost follows pointer, insertion index from sibling
    /// midpoints. Esc cancels with no history.
    Reorder {
        id: u64,
        parent: u64,
        start_world: (f32, f32),
        orig: Rect,
        cur: (f32, f32),
        snapshot: Document,
    },
    Resize {
        handle: Handle,
        orig: (f32, f32, f32, f32),
        orig_offset: Option<DocPoint>,
        orig_sizing: figcraft_doc::LayoutSizing,
        start_world: (f32, f32),
        valid: bool,
        id: u64,
        snapshot: Document,
    },
    Marquee {
        start: (f32, f32),
        cur: (f32, f32),
    },
    /// Drag-selecting inside the inline text editor (PR #13): anchor
    /// stays in the session, cursor follows the pointer.
    TextSelect,
    /// Master-edit move: absolute offsets from gesture start, live
    /// definition mutation + resolve, one history entry on release.
    MasterMove {
        ids: Vec<(u64, DocPoint)>,
        start_world: (f32, f32),
        snapshot: Document,
    },
    /// Master-edit resize, mirroring canvas resize intent rules.
    MasterResize {
        handle: Handle,
        orig: Rect,
        orig_offset: Option<DocPoint>,
        orig_sizing: figcraft_doc::LayoutSizing,
        start_world: (f32, f32),
        id: u64,
        snapshot: Document,
    },
}

// ---------------------------------------------------------------------------
// Paint data (cloned into the canvas paint closure each frame)
// ---------------------------------------------------------------------------

/// Bounded FIFO shaped-text cache (PR25): at most
/// `MAX_ENTRIES` entries and `MAX_KEY_BYTES` of retained key text
/// (counting both the map and FIFO copies of each key),
/// evicting oldest-inserted first. Replaces the previous
/// clear-everything-at-4096 cliff, which forced a full reshape
/// storm after every overflow. FIFO (not LRU) keeps hit path O(1)
/// with no order maintenance; a single key larger than
/// `MAX_KEY_BYTES / 16` is never cached, so one huge text node
/// cannot flush the whole cache.
pub(crate) struct MeasureCacheInner {
    map: HashMap<(String, u32), (f32, f32)>,
    order: std::collections::VecDeque<(String, u32)>,
    key_bytes: usize,
}

impl MeasureCacheInner {
    pub(crate) const MAX_ENTRIES: usize = 4096;
    pub(crate) const MAX_KEY_BYTES: usize = 4 * 1024 * 1024;

    pub(crate) fn new() -> Self {
        Self {
            map: HashMap::new(),
            order: std::collections::VecDeque::new(),
            key_bytes: 0,
        }
    }

    pub(crate) fn get(&self, key: &(String, u32)) -> Option<(f32, f32)> {
        self.map.get(key).copied()
    }

    pub(crate) fn insert(&mut self, key: (String, u32), size: (f32, f32)) {
        if key.0.len() > Self::MAX_KEY_BYTES / 16 {
            return;
        }
        if self.map.insert(key.clone(), size).is_none() {
            // Map and FIFO each own a String copy of the key text;
            // charge both against the budget (Astra PR25 P2-2).
            self.key_bytes += key.0.len() * 2;
            self.order.push_back(key);
        }
        while self.map.len() > Self::MAX_ENTRIES || self.key_bytes > Self::MAX_KEY_BYTES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if self.map.remove(&oldest).is_some() {
                self.key_bytes -= oldest.0.len() * 2;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }
}

pub(crate) type MeasureCache = Rc<RefCell<MeasureCacheInner>>;

pub(crate) struct CraftApp {
    pub(crate) focus_handle: FocusHandle,
    pub(crate) doc: Document,
    pub(crate) history: History,
    pub(crate) selection: Vec<u64>,
    /// Internal copy/paste clipboard (not the OS clipboard).
    pub(crate) clipboard: Clipboard,
    pub(crate) tool: Tool,
    pub(crate) pan: (f32, f32),
    pub(crate) zoom: f32,
    pub(crate) drag: Drag,
    pub(crate) space_held: bool,
    pub(crate) status: String,
    pub(crate) fields: [TextField; 14],
    pub(crate) active_field: Option<FieldId>,
    pub(crate) text_edit: Option<TextEditSession>,
    pub(crate) snap_enabled: bool,
    pub(crate) export_scale: f32,
    pub(crate) export_solid_bg: bool,
    pub(crate) guides: Vec<SnapGuide>,
    /// Last known canvas rect in window coords: (origin_x, origin_y, w, h).
    pub(crate) canvas_rect: Rc<Cell<(f32, f32, f32, f32)>>,
    /// Shaped-text size cache for Hug measurement (text, font bits).
    pub(crate) measure_cache: MeasureCache,
    /// Paint text system, captured at construction so coordinate
    /// commands without a cx (field commit) solve geometry with
    /// the same measurer as paint (Dot PR31 P2).
    pub(crate) text_system: std::sync::Arc<gpui::TextSystem>,
    /// Master-edit stack (RFC 0002 §9.1): editor state, never
    /// document state. Empty = canvas mode. Nested Edit-master
    /// pushes; Exit pops back to the previous master or canvas.
    pub(crate) master_stack: Vec<MasterFrame>,
    /// Selection inside the edited master (authored node ids).
    pub(crate) master_selection: Vec<u64>,
    /// Component picker section visibility in the left panel.
    pub(crate) picker_open: bool,
    /// Component awaiting the detach-all-or-cancel choice (D5).
    pub(crate) pending_delete_component: Option<u64>,
    /// Properties override pagination (Sol PR32): the
    /// `(owner, component, variant)` the page indices below
    /// belong to. Rendering syncs this to the selected
    /// instance owner (see `sync_override_pagination`): any
    /// observed selection change — another instance, a swap to
    /// another component/variant, no instance at all — resets
    /// both indices to the first page, so returning to a
    /// previously expanded instance never resurrects its page.
    pub(crate) override_page_key: Option<(u64, u64, u64)>,
    /// Override-target page index for `override_page_key`
    /// (0 = first page). Prev/Next move the ONE rendered
    /// window; earlier pages are never retained.
    pub(crate) override_targets_page_idx: usize,
    /// Stored-override page index for `override_page_key`.
    pub(crate) override_list_page_idx: usize,
    /// Retained authored index for override-target pages
    /// (Sol PR32): reused across Properties renders of the
    /// same authored revision, so a repeated deep/last page
    /// is served from its retained window with zero cache
    /// visits instead of rebuilding a near-full master index
    /// or recounting past ~offset cache entries per render.
    /// Family lookups are dropped when the pagination context
    /// changes (selection / component / variant / master-edit)
    /// in `sync_override_pagination`; the registry position
    /// index is keyed by authored revision and survives owner
    /// switches, and a changed authored revision (master edit,
    /// undo/redo, load) resets the whole index inside the doc
    /// fetch.
    pub(crate) override_target_index: OverrideTargetIndex,
    /// Properties Swap chooser (Sol PR32): closed by default so
    /// rendering an instance builds ONE toggle control, never a
    /// button + cloned name per other component family. Open,
    /// it shows one bounded page (`swap_page_idx`) of targets.
    /// Both reset with the override pagination key (selection /
    /// component / variant change) in `sync_override_pagination`,
    /// so a chooser opened for one instance never resurrects
    /// for another.
    pub(crate) swap_picker_open: bool,
    /// Swap-target page index while `swap_picker_open`.
    pub(crate) swap_page_idx: usize,
    /// Properties variant-list pagination (PR33): the
    /// `(owner, component)` the page index below belongs to.
    /// Keyed without the variant — switching variant under the
    /// same owner keeps the list page (the user is browsing
    /// this component's variants), while selecting another
    /// instance/component or entering master-edit resets it in
    /// `sync_override_pagination`, so a deep page never
    /// resurrects for a different instance.
    pub(crate) variant_page_key: Option<(u64, u64)>,
    /// Variant-list page index for `variant_page_key`
    /// (0 = first page). Prev/Next move the ONE rendered
    /// window; earlier pages are never retained.
    pub(crate) variant_page_idx: usize,
    /// Axis-selector page index for `variant_page_key`
    /// (PR33): axes beyond the axis selector limit page
    /// instead of losing their selector/Add-value controls.
    pub(crate) axis_page_idx: usize,
    /// Per-axis value-selector pages (axis name, page) for
    /// `variant_page_key`: values past one page page instead
    /// of losing their selector (Sol PR33 turn 4 P2).
    pub(crate) axis_value_pages: Vec<(String, usize)>,
}

/// GPUI-backed text measurer (RFC §7): shaped line width with the
/// default font (same font canvas text renders with), line height
/// 1.3x font size matching the editor overlay. Cached per
/// (text, font_size) so per-frame relayout does not reshape.
pub(crate) struct GpuiMeasurer {
    text_system: WindowTextSystem,
    cache: MeasureCache,
}

impl TextMeasurer for GpuiMeasurer {
    fn measure(&self, text: &str, font_size: f32) -> (f32, f32) {
        let fs = if font_size.is_finite() && font_size > 0.0 {
            font_size
        } else {
            16.0
        };
        let key = (text.to_string(), fs.to_bits());
        if let Some(v) = self.cache.borrow().get(&key) {
            return v;
        }
        let mut width = 0.0f32;
        let lines: Vec<&str> = text.split('\n').collect();
        for line in &lines {
            if line.is_empty() {
                continue;
            }
            let run = TextRun {
                len: line.len(),
                font: Font::default(),
                color: Default::default(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shaped = self
                .text_system
                .shape_line(line.to_string().into(), px(fs), &[run], None);
            width = width.max(f32p(shaped.x_for_index(line.len())));
        }
        let size = (width, lines.len() as f32 * fs * 1.3);
        self.cache.borrow_mut().insert(key, size);
        size
    }
}

impl CraftApp {
    pub(crate) fn measurer(&self, _cx: &App) -> GpuiMeasurer {
        self.paint_measurer()
    }

    /// The paint measurer, available without a cx so field commits
    /// and coordinate commands bake the geometry the user sees.
    pub(crate) fn paint_measurer(&self) -> GpuiMeasurer {
        GpuiMeasurer {
            text_system: WindowTextSystem::new(self.text_system.clone()),
            cache: self.measure_cache.clone(),
        }
    }
    /// Recompute resolved geometry when the document carries layout
    /// intent (RFC §4.2). Called before paint, hit-testing after a
    /// commit, save and export — no path reads stale cache. Freeform
    /// documents skip entirely. Debug builds assert idempotence.
    ///
    /// Returns false when resolve is refused (component caps or
    /// id allocator exhausted, Dot PR29 P2): the status line says
    /// so instead of letting a caller report success over stale
    /// cache, and growth/save/export callers must not record
    /// history or claim success on a false return.
    pub(crate) fn relayout(&mut self, cx: &App) -> bool {
        if !self.doc.has_layout() && !self.doc.has_components() {
            return true;
        }
        let measurer = self.measurer(cx);
        // Complete resolve (RFC 0002 §8.1): expansion + solver.
        // Component-free documents take the plain solver path.
        let resolved = self.doc.resolve_with(&measurer);
        if !resolved {
            self.status =
                "Resolve refused: document exceeds component caps or id allocator is exhausted"
                    .to_string();
            return false;
        }
        #[cfg(debug_assertions)]
        {
            let once = self.doc.clone();
            let again = self.doc.resolve_with(&measurer);
            debug_assert!(again, "resolve must stay successful");
            debug_assert_eq!(self.doc, once, "resolve must be idempotent");
        }
        true
    }
}

impl CraftApp {
    pub(crate) fn new(cx: &mut App) -> Self {
        // Starter content so the first open is not an empty canvas.
        let mut doc = Document::new();
        let frame = doc.create(NodeKind::Frame, 100.0, 80.0, 640.0, 480.0);
        doc.create_child(frame, NodeKind::Rectangle, 140.0, 120.0, 200.0, 140.0);
        doc.create_child(frame, NodeKind::Ellipse, 400.0, 140.0, 160.0, 160.0);
        let text = doc
            .create_child(frame, NodeKind::Text, 140.0, 320.0, 320.0, 40.0)
            .unwrap();
        doc.set_text(text, "Hello, Figcraft GPUI");

        Self::with_document(cx, doc, "Ready — drag on canvas to create, Ctrl+S to save")
    }

    pub(crate) fn with_document(cx: &mut App, doc: Document, status: &str) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            doc,
            history: History::new(),
            selection: Vec::new(),
            clipboard: Clipboard::default(),
            tool: Tool::Select,
            pan: (40.0, 20.0),
            zoom: 1.0,
            drag: Drag::None,
            space_held: false,
            status: status.to_string(),
            fields: std::array::from_fn(|_| TextField::new(cx)),
            active_field: None,
            text_edit: None,
            snap_enabled: true,
            export_scale: 2.0,
            export_solid_bg: false,
            guides: Vec::new(),
            canvas_rect: Rc::new(Cell::new((0.0, 0.0, 0.0, 0.0))),
            measure_cache: Rc::new(RefCell::new(MeasureCacheInner::new())),
            text_system: cx.text_system().clone(),
            master_stack: Vec::new(),
            master_selection: Vec::new(),
            picker_open: true,
            pending_delete_component: None,
            override_page_key: None,
            override_targets_page_idx: 0,
            override_list_page_idx: 0,
            override_target_index: OverrideTargetIndex::new(),
            swap_picker_open: false,
            swap_page_idx: 0,
            variant_page_key: None,
            variant_page_idx: 0,
            axis_page_idx: 0,
            axis_value_pages: Vec::new(),
        }
    }

    // -- coordinates ---------------------------------------------------------
    pub(crate) fn screen_to_world(&self, sx: f32, sy: f32) -> (f32, f32) {
        let (ox, oy, _, _) = self.canvas_rect.get();
        (
            (sx - ox - self.pan.0) / self.zoom,
            (sy - oy - self.pan.1) / self.zoom,
        )
    }
    pub(crate) fn world_to_screen(&self, wx: f32, wy: f32) -> (f32, f32) {
        (wx * self.zoom + self.pan.0, wy * self.zoom + self.pan.1)
    }
    pub(crate) fn single_selection(&self) -> Option<u64> {
        if self.selection.len() == 1 {
            let id = self.selection[0];
            if self.doc.find(id).is_some() {
                return Some(id);
            }
        }
        None
    }
    /// Selected ids with no selected ancestor (so a frame move does not
    /// move its already-selected children twice).
    pub(crate) fn top_level_selection(&self) -> Vec<u64> {
        self.selection
            .iter()
            .copied()
            .filter(|&id| {
                let mut cur = id;
                while let Some(parent) = self.doc.parent_id(cur) {
                    if self.selection.contains(&parent) {
                        return false;
                    }
                    cur = parent;
                }
                true
            })
            .collect()
    }
    pub(crate) fn set_tool(&mut self, tool: Tool, cx: &mut Context<Self>) {
        if self.text_edit.is_some() && !self.commit_text_edit(cx) {
            // Refused commit (caps): session stays open, tool and
            // selection unchanged.
            cx.notify();
            return;
        }
        self.flush_active_field();
        self.tool = tool;
        self.status = format!("Tool: {}", tool.label());
        cx.notify();
    }
    pub(crate) fn prune_selection(&mut self) {
        self.selection.retain(|id| self.doc.find(*id).is_some());
    }
    /// Normalize the existing selection to authored identities
    /// before a Shift-click toggle (Sol PR32 P2): a lone cache node
    /// (instance context) becomes its outermost instance, stale ids
    /// drop, and duplicates collapse — so a multi-selection can
    /// never mix cache descendants with authored nodes, whatever
    /// route produced the previous selection.
    pub(crate) fn normalize_selection_to_authored(&mut self) {
        self.normalize_selection_to_authored_counted(&mut 0);
    }

    /// [`Self::normalize_selection_to_authored`] plus the
    /// traversal work it did — nodes examined — so tests can
    /// bound a Shift-click against a near-cap cache (Sol PR32)
    /// instead of only checking the normalized selection.
    ///
    /// An empty selection returns immediately: there is nothing
    /// to normalize, so a Shift-click from no selection must not
    /// index the whole document (e.g. a 60,000-child expanded
    /// instance) just to toggle one unrelated node. For a
    /// nonempty selection only the requested ids are retained —
    /// no whole-document present/owner indexes — and the walk
    /// stops as soon as every requested id is resolved. (A
    /// stale id can only be proven absent by reaching the end,
    /// so that case still walks the document once.) Selection
    /// order, deduplication, and stale-id dropping match the
    /// previous whole-index behavior.
    pub(crate) fn normalize_selection_to_authored_counted(&mut self, work: &mut usize) {
        if self.selection.is_empty() {
            return;
        }
        fn walk(
            nodes: &[Node],
            owner: Option<u64>,
            requested: &HashSet<u64>,
            resolved: &mut HashMap<u64, u64>,
            work: &mut usize,
        ) -> bool {
            for node in nodes {
                *work += 1;
                if requested.contains(&node.id) && !resolved.contains_key(&node.id) {
                    resolved.insert(node.id, owner.unwrap_or(node.id));
                    if resolved.len() == requested.len() {
                        return true;
                    }
                }
                let child_owner = match owner {
                    Some(_) => owner,
                    None if node.instance.is_some() => Some(node.id),
                    None => None,
                };
                if walk(&node.children, child_owner, requested, resolved, work) {
                    return true;
                }
            }
            false
        }
        let requested: HashSet<u64> = self.selection.iter().copied().collect();
        let mut resolved = HashMap::with_capacity(requested.len());
        walk(&self.doc.nodes, None, &requested, &mut resolved, work);
        let mut normalized: Vec<u64> = Vec::with_capacity(self.selection.len());
        let mut seen = HashSet::new();
        for id in std::mem::take(&mut self.selection) {
            if let Some(&authored) = resolved.get(&id) {
                if seen.insert(authored) {
                    normalized.push(authored);
                }
            }
        }
        self.selection = normalized;
    }
    pub(crate) fn delete_selection(&mut self, cx: &mut Context<Self>) {
        if let Some((component, variant)) = self.master_target() {
            if self.master_selection.is_empty() {
                return;
            }
            if self.master_selection.len() == 1
                && self
                    .master_selection
                    .contains(&self.master_root_id().unwrap_or(0))
            {
                self.status =
                    "Master root cannot be deleted (delete its children, or delete the component from the picker)"
                        .to_string();
                cx.notify();
                return;
            }
            let snapshot = self.doc.clone();
            let ids = self.master_selection.clone();
            let outcome = self.doc.master_delete_nodes(component, variant, &ids);
            if self.commit_master_outcome(snapshot, outcome, "Deleted from master", cx) {
                self.master_selection.clear();
            }
            cx.notify();
            return;
        }
        if self.selection.is_empty() {
            return;
        }
        if self
            .selection
            .iter()
            .any(|&id| self.doc.is_cache_descendant(id))
        {
            self.status =
                "Cannot delete inside a component instance (edit the master or detach)".to_string();
            cx.notify();
            return;
        }
        self.history.commit(&self.doc);
        let ids = std::mem::take(&mut self.selection);
        let count = ids.len();
        for id in ids {
            self.doc.remove(id);
        }
        self.status = format!("Deleted {count} node(s)");
        cx.notify();
    }

    // -- duplicate / copy / paste / z-order / reparent ---------------------
    // Each mutating op snapshots once, so it is a single undo step;
    // no-op ops record no history entry.
    pub(crate) fn duplicate_selection(&mut self, cx: &mut Context<Self>) {
        if let Some((component, variant)) = self.master_target() {
            let snapshot = self.doc.clone();
            let mut new_ids = Vec::new();
            let mut pruned = 0;
            for id in self.master_top_level_selection() {
                let (outcome, created) = self.doc.master_duplicate_node(component, variant, id);
                if let MasterEditOutcome::Changed { pruned: p } = outcome {
                    pruned += p;
                    if let Some(created) = created {
                        new_ids.push(created);
                    }
                }
            }
            if new_ids.is_empty() {
                self.status = "Duplicate refused: master root, caps, or allocator".to_string();
            } else {
                self.history.push_snapshot(snapshot);
                self.relayout(cx);
                self.master_selection = new_ids;
                self.status = format!(
                    "Duplicated in master{}",
                    if pruned > 0 {
                        format!(" — {pruned} override(s) pruned")
                    } else {
                        String::new()
                    }
                );
            }
            cx.notify();
            return;
        }
        let snapshot = self.doc.clone();
        let new_ids = self.doc.duplicate(&self.selection);
        if new_ids.is_empty() {
            // Refused growth (caps/allocator/domain): the document
            // is untouched and no history is recorded.
            self.status = if self
                .selection
                .iter()
                .any(|&id| self.doc.is_cache_descendant(id))
            {
                "Cache nodes cannot be duplicated (select the instance)".to_string()
            } else if self.selection.is_empty() {
                "Nothing to duplicate".to_string()
            } else {
                "Duplicate refused: component caps, id allocator, or destination domain".to_string()
            };
        } else if !self.relayout(cx) {
            // Resolve refused after growth: roll the whole edit
            // back rather than record history over stale cache.
            self.doc = snapshot;
        } else {
            self.history.push_snapshot(snapshot);
            self.status = format!("Duplicated {} node(s)", new_ids.len());
            self.selection = new_ids;
        }
        cx.notify();
    }
    /// PR30 basic components UI: turn the selected plain frame into
    /// a component; the canvas node becomes its first instance.
    pub(crate) fn create_component_selection(&mut self, cx: &mut Context<Self>) {
        if self.in_master() {
            self.status = "Exit master edit to create components".to_string();
            cx.notify();
            return;
        }
        let Some(id) = self.single_selection() else {
            self.status = "Select one frame to create a component".to_string();
            cx.notify();
            return;
        };
        let snapshot = self.doc.clone();
        match self.doc.create_component_from_frame(id) {
            Some(comp) if self.relayout(cx) => {
                self.history.push_snapshot(snapshot);
                let name = self
                    .doc
                    .components
                    .iter()
                    .find(|c| c.id == comp)
                    .map(|c| c.name.clone())
                    .unwrap_or_default();
                self.picker_open = true;
                self.status = format!(
                    "Component '{name}' created; node is now an instance (picker below Layers)"
                );
            }
            Some(_) => {
                self.doc = snapshot;
                self.status = "Create component refused: resolve failed".to_string();
            }
            None => {
                self.status = if self.doc.is_instance(id)
                    || self.doc.is_cache_descendant(id)
                    || self.doc.find(id).map(|n| n.kind) != Some(NodeKind::Frame)
                {
                    "Create component needs a plain frame (not an instance or cache node)"
                        .to_string()
                } else {
                    "Create component refused: component caps or id allocator".to_string()
                };
            }
        }
        cx.notify();
    }

    pub(crate) fn copy_selection(&mut self, cx: &mut Context<Self>) {
        // Clipboard closure (RFC 0002 §11): canvas instances and
        // master authored nodes copy with their definition closure.
        let (clip, had_cache) = if let Some((component, variant)) = self.master_target() {
            let ids = self.master_top_level_selection();
            if ids.contains(&self.master_root_id().unwrap_or(0)) {
                self.status = "Master root cannot be copied (copy its children)".to_string();
                cx.notify();
                return;
            }
            (
                self.doc.copy_from_master_with(
                    component,
                    variant,
                    &ids,
                    &self.paint_measurer(),
                ),
                false,
            )
        } else {
            let had_cache = self
                .selection
                .iter()
                .any(|&id| self.doc.is_cache_descendant(id));
            self.normalize_selection_to_authored();
            (self.doc.copy(&self.selection), had_cache)
        };
        if clip.is_empty() {
            self.status = "Nothing to copy".to_string();
        } else {
            self.status = format!(
                "Copied {} node(s){}",
                clip.nodes.len(),
                if had_cache {
                    " (cache selection copied as its instance)"
                } else {
                    ""
                }
            );
            self.clipboard = clip;
        }
        cx.notify();
    }
    pub(crate) fn paste_clipboard(&mut self, cx: &mut Context<Self>) {
        if self.clipboard.is_empty() {
            self.status = "Clipboard is empty".to_string();
            cx.notify();
            return;
        }
        let snapshot = self.doc.clone();
        let clip = self.clipboard.clone();
        let components_before = self.doc.components.len();
        if let Some((component, variant)) = self.master_target() {
            // Destination: single plain-frame/root selection pastes
            // into it; instance/non-frame pastes beside it under
            // its authored parent; otherwise the variant root.
            // Never into a nested instance (§9).
            let root = self.master_root_id().unwrap_or(0);
            let parent = match self.master_single_selection() {
                Some(sel) => match self.doc.master_node_ref(component, variant, sel) {
                    Some(n) if n.kind == NodeKind::Frame && n.instance.is_none() => sel,
                    _ => self.master_parent_id(sel).unwrap_or(root),
                },
                None => root,
            };
            let measurer = self.paint_measurer();
            let (outcome, new_ids) = self
                .doc
                .paste_into_master_with(component, variant, &clip, parent, &measurer);
            match outcome {
                MasterEditOutcome::Changed { pruned } => {
                    if self.relayout(cx) {
                        self.history.push_snapshot(snapshot);
                        let imported = self.doc.components.len() - components_before;
                        self.master_selection = new_ids.clone();
                        self.status = format!(
                            "Pasted {} node(s) in master{}{}",
                            new_ids.len(),
                            if imported > 0 {
                                format!(", imported {imported} component(s)")
                            } else {
                                String::new()
                            },
                            if pruned > 0 {
                                format!(" — {pruned} override(s) pruned")
                            } else {
                                String::new()
                            }
                        );
                    } else {
                        self.doc = snapshot;
                    }
                }
                MasterEditOutcome::Cycle => {
                    self.status = "Paste refused: would create a component cycle".to_string();
                }
                _ => {
                    self.status =
                        "Paste refused: component caps, id/key allocator, or destination domain"
                            .to_string();
                }
            }
            cx.notify();
            return;
        }
        // Paste into a single selected Frame; a single non-frame
        // selection pastes as its sibling; otherwise root. An
        // instance/cache selection redirects to the instance's
        // parent with a hint (§9: structure is the master's).
        let mut hint = false;
        let target = match self.single_selection() {
            Some(sel) => {
                let owner = self.doc.outermost_instance_ancestor(sel).unwrap_or(sel);
                if self.doc.is_instance(owner) {
                    hint = true;
                    self.doc.parent_id(owner)
                } else {
                    Some(sel)
                }
            }
            None => None,
        };
        let new_ids = self.doc.paste(&clip, target);
        if new_ids.is_empty() {
            self.status =
                "Paste refused: component caps, id allocator, or destination domain".to_string();
        } else if !self.relayout(cx) {
            self.doc = snapshot;
        } else {
            self.history.push_snapshot(snapshot);
            let imported = self.doc.components.len() - components_before;
            self.status = format!(
                "Pasted {} node(s){}{}",
                new_ids.len(),
                if imported > 0 {
                    format!(", imported {imported} component(s)")
                } else {
                    String::new()
                },
                if hint {
                    " (pasted beside the instance — its structure is the master's)"
                } else {
                    ""
                }
            );
            self.selection = new_ids;
        }
        cx.notify();
    }
    pub(crate) fn apply_z_order(&mut self, op: ZOrder, cx: &mut Context<Self>) {
        if let Some((component, variant)) = self.master_target() {
            let snapshot = self.doc.clone();
            let ids = self.master_selection.clone();
            let outcome = self.doc.master_z_order(component, variant, &ids, op);
            let label = match op {
                ZOrder::BringForward => "Brought forward in master",
                ZOrder::SendBackward => "Sent backward in master",
                ZOrder::BringToFront => "Brought to front in master",
                ZOrder::SendToBack => "Sent to back in master",
            };
            if outcome == MasterEditOutcome::Unchanged {
                self.status = "Already at the edge".to_string();
            } else {
                self.commit_master_outcome(snapshot, outcome, label, cx);
            }
            cx.notify();
            return;
        }
        let snapshot = self.doc.clone();
        if self.doc.z_order(&self.selection, op) {
            self.history.push_snapshot(snapshot);
            self.status = match op {
                ZOrder::BringForward => "Brought forward".to_string(),
                ZOrder::SendBackward => "Sent backward".to_string(),
                ZOrder::BringToFront => "Brought to front".to_string(),
                ZOrder::SendToBack => "Sent to back".to_string(),
            };
        } else if self
            .selection
            .iter()
            .any(|&id| self.doc.is_cache_descendant(id))
        {
            self.status = "Z-order inside a component is master intent".to_string();
        } else {
            self.status = "Already at the edge".to_string();
        }
        cx.notify();
    }
    /// Reparent every top-level selected node to `new_parent`
    /// (None = root), preserving world positions, as one undo step.
    /// Returns how many nodes actually moved.
    pub(crate) fn reparent_selection(
        &mut self,
        new_parent: Option<u64>,
        cx: &mut Context<Self>,
    ) -> usize {
        if let Some((component, variant)) = self.master_target() {
            let snapshot = self.doc.clone();
            // Batch against one rect snapshot: sibling moves cannot
            // reflow the source stack mid-operation (Dot PR31 P2).
            let moves: Vec<(u64, Option<u64>)> = self
                .master_top_level_selection()
                .into_iter()
                .map(|id| (id, new_parent))
                .collect();
            let measurer = self.paint_measurer();
            let (_outcome, moved) = self
                .doc
                .master_reparent_nodes_with(component, variant, &moves, &measurer);
            if moved > 0 {
                self.history.push_snapshot(snapshot);
                self.relayout(cx);
                self.status = format!("Reparented {moved} node(s) in master");
            } else {
                self.status = "Cannot reparent there in master".to_string();
            }
            cx.notify();
            return moved;
        }
        let roots = self.doc.top_level_ids(&self.selection);
        let snapshot = self.doc.clone();
        let mut moved = 0;
        for id in roots {
            if self.doc.reparent_node(id, new_parent, None) {
                moved += 1;
            }
        }
        if moved > 0 {
            self.history.push_snapshot(snapshot);
            self.status = format!("Reparented {moved} node(s)");
        } else {
            self.status = "Cannot reparent there".to_string();
        }
        cx.notify();
        moved
    }
    /// Layers "into frame": move the selection into the nearest
    /// usable Frame — a sibling frame of the first selected node if
    /// one exists, otherwise the first frame that is not selected,
    /// not a descendant of the selection, and not already the parent
    /// of every selected node. World positions are preserved.
    pub(crate) fn reparent_selection_into_frame(&mut self, cx: &mut Context<Self>) {
        if self.in_master() {
            // Nearest usable plain frame in the master tree.
            let nodes = self.master_authored_nodes();
            let roots = self.master_top_level_selection();
            let target = nodes
                .iter()
                .find(|n| {
                    n.kind == NodeKind::Frame
                        && n.instance.is_none()
                        && !roots.contains(&n.id)
                        && !roots.iter().any(|&r| self.master_is_descendant(r, n.id))
                        && !roots
                            .iter()
                            .all(|&r| self.master_parent_id(r) == Some(n.id))
                })
                .map(|n| n.id);
            match target {
                Some(frame_id) => {
                    self.reparent_selection(Some(frame_id), cx);
                }
                None => {
                    self.status = "No frame to move into in master".to_string();
                    cx.notify();
                }
            }
            return;
        }
        let roots = self.doc.top_level_ids(&self.selection);
        let usable = |frame_id: u64| {
            !roots.contains(&frame_id)
                && !roots.iter().any(|&r| self.doc.is_descendant(r, frame_id))
                && !roots
                    .iter()
                    .all(|&r| self.doc.parent_id(r) == Some(frame_id))
        };
        let sibling_frame = roots.first().and_then(|&first| {
            let parent = self.doc.parent_id(first);
            let siblings: Vec<u64> = match parent {
                None => self.doc.nodes.iter().map(|n| n.id).collect(),
                Some(p) => self
                    .doc
                    .find(p)
                    .map(|n| n.children.iter().map(|c| c.id).collect())
                    .unwrap_or_default(),
            };
            siblings.into_iter().find(|&id| {
                id != first
                    && self.doc.find(id).map(|n| n.kind) == Some(NodeKind::Frame)
                    && usable(id)
            })
        });
        let target = sibling_frame.or_else(|| {
            self.doc
                .flatten()
                .iter()
                .find(|n| n.kind == NodeKind::Frame && usable(n.id))
                .map(|n| n.id)
        });
        match target {
            Some(frame_id) => {
                self.reparent_selection(Some(frame_id), cx);
            }
            None => {
                self.status = "No frame to move into".to_string();
                cx.notify();
            }
        }
    }
    /// Layers "out": move each top-level selected node to its
    /// grandparent (or root), preserving world positions.
    pub(crate) fn reparent_selection_out(&mut self, cx: &mut Context<Self>) {
        if let Some((component, variant)) = self.master_target() {
            let snapshot = self.doc.clone();
            // Resolve every destination first, then batch against
            // one rect snapshot (Dot PR31 P2).
            let mut moves: Vec<(u64, Option<u64>)> = Vec::new();
            for id in self.master_top_level_selection() {
                let Some(parent) = self.master_parent_id(id) else {
                    continue;
                };
                if Some(parent) == self.master_root_id() {
                    continue;
                }
                moves.push((id, self.master_parent_id(parent)));
            }
            let measurer = self.paint_measurer();
            let (_outcome, moved) = self
                .doc
                .master_reparent_nodes_with(component, variant, &moves, &measurer);
            if moved > 0 {
                self.history.push_snapshot(snapshot);
                self.relayout(cx);
                self.status = format!("Moved {moved} node(s) out in master");
            } else {
                self.status = "Already at master top level".to_string();
            }
            cx.notify();
            return;
        }
        let roots = self.doc.top_level_ids(&self.selection);
        let snapshot = self.doc.clone();
        let mut moved = 0;
        for id in roots {
            let Some(parent) = self.doc.parent_id(id) else {
                continue;
            };
            let grandparent = self.doc.parent_id(parent);
            if self.doc.reparent_node(id, grandparent, None) {
                moved += 1;
            }
        }
        if moved > 0 {
            self.history.push_snapshot(snapshot);
            self.status = format!("Moved {moved} node(s) out");
        } else {
            self.status = "Already at top level".to_string();
        }
        cx.notify();
    }
    pub(crate) fn align_selection(&mut self, align: Align, cx: &mut Context<Self>) {
        // Properties/chrome mutation (Sol PR32 audit): finish
        // any inline edit first; a refused commit aborts, so
        // this never mutates over a pending text buffer.
        if !self.finish_inline_edit(cx) {
            return;
        }
        self.flush_active_field();
        if let Some((component, variant)) = self.master_target() {
            let snapshot = self.doc.clone();
            let ids = self.master_selection.clone();
            let measurer = self.paint_measurer();
            let outcome = self
                .doc
                .master_align_with(component, variant, &ids, align, &measurer);
            if outcome == MasterEditOutcome::Refused {
                self.status =
                    "Align rejected: master selection contains a managed child or the root"
                        .to_string();
            } else {
                self.commit_master_outcome(
                    snapshot,
                    outcome,
                    &format!("Aligned {align:?} in master"),
                    cx,
                );
            }
            cx.notify();
            return;
        }
        if self
            .top_level_selection()
            .iter()
            .any(|&id| self.doc.is_managed(id) || self.doc.is_cache_descendant(id))
        {
            self.status =
                "Align rejected: selection contains a managed or component-cache child".to_string();
            cx.notify();
            return;
        }
        let snapshot = self.doc.clone();
        if self.doc.align(&self.selection, align) {
            self.history.push_snapshot(snapshot);
            self.status = format!("Aligned {align:?}");
        } else {
            self.status = "Align needs 2+ nodes or a node in a frame".to_string();
        }
        cx.notify();
    }
    pub(crate) fn distribute_selection(&mut self, dir: Distribute, cx: &mut Context<Self>) {
        // Properties/chrome mutation (Sol PR32 audit): finish
        // any inline edit first; a refused commit aborts, so
        // this never mutates over a pending text buffer.
        if !self.finish_inline_edit(cx) {
            return;
        }
        self.flush_active_field();
        if let Some((component, variant)) = self.master_target() {
            let snapshot = self.doc.clone();
            let ids = self.master_selection.clone();
            let measurer = self.paint_measurer();
            let outcome = self
                .doc
                .master_distribute_with(component, variant, &ids, dir, &measurer);
            if outcome == MasterEditOutcome::Refused {
                self.status = "Distribute needs 3+ freeform master nodes".to_string();
            } else {
                self.commit_master_outcome(snapshot, outcome, "Distributed in master", cx);
            }
            cx.notify();
            return;
        }
        if self
            .top_level_selection()
            .iter()
            .any(|&id| self.doc.is_managed(id) || self.doc.is_cache_descendant(id))
        {
            self.status =
                "Distribute rejected: selection contains a managed or component-cache child"
                    .to_string();
            cx.notify();
            return;
        }
        let snapshot = self.doc.clone();
        if self.doc.distribute(&self.selection, dir) {
            self.history.push_snapshot(snapshot);
            self.status = format!("Distributed {dir:?}");
        } else {
            self.status = "Distribute needs 3+ nodes".to_string();
        }
        cx.notify();
    }
    // -- auto-layout properties (PR23, RFC §9) ------------------------------
    // Every committed edit: relayout first (resolved cache current for
    // basis/geometry capture), snapshot once, mutate intent, relayout.
    // No-op/rejected edits record no history.
    pub(crate) fn toggle_auto_layout(&mut self, cx: &mut Context<Self>) {
        // Properties/chrome mutation (Sol PR32 audit): finish
        // any inline edit first; a refused commit aborts, so
        // this never mutates over a pending text buffer.
        if !self.finish_inline_edit(cx) {
            return;
        }
        self.flush_active_field();
        if let Some((component, variant)) = self.master_target() {
            let Some(sel) = self.master_single_selection() else {
                return;
            };
            let enabled = self
                .doc
                .master_node(component, variant, sel)
                .map(|n| n.layout.is_some())
                .unwrap_or(false);
            let snapshot = self.doc.clone();
            let measurer = self.paint_measurer();
            let outcome = self.doc.master_set_layout_with(
                component,
                variant,
                sel,
                if enabled {
                    None
                } else {
                    Some(AutoLayout::default())
                },
                &measurer,
            );
            self.commit_master_outcome(
                snapshot,
                outcome,
                if enabled {
                    "Master auto-layout off (geometry preserved)"
                } else {
                    "Master auto-layout on (horizontal)"
                },
                cx,
            );
            cx.notify();
            return;
        }
        let Some(sel) = self.single_selection() else {
            return;
        };
        self.relayout(cx);
        let snapshot = self.doc.clone();
        let enabled = self
            .doc
            .find(sel)
            .map(|n| n.layout.is_some())
            .unwrap_or(false);
        let changed = if enabled {
            let measurer = self.measurer(cx);
            self.doc.disable_auto_layout_with(sel, &measurer)
        } else {
            self.doc.enable_auto_layout(sel)
        };
        if changed && !self.relayout(cx) {
            self.doc = snapshot;
        } else if changed {
            self.history.push_snapshot(snapshot);
            self.status = if enabled {
                "Auto-layout off (geometry preserved)".to_string()
            } else {
                "Auto-layout on (horizontal)".to_string()
            };
        } else {
            self.status = if self.doc.is_instance(sel) || self.doc.is_cache_descendant(sel) {
                "Auto-layout inside a component is master intent".to_string()
            } else if enabled {
                "Cannot disable: derived intent out of domain".to_string()
            } else {
                "Auto-layout needs a frame".to_string()
            };
        }
        cx.notify();
    }
    pub(crate) fn update_layout(
        &mut self,
        edit: impl Fn(&mut AutoLayout),
        label: &str,
        cx: &mut Context<Self>,
    ) {
        // Properties/chrome mutation (Sol PR32 audit): finish
        // any inline edit first; a refused commit aborts, so
        // this never mutates over a pending text buffer.
        if !self.finish_inline_edit(cx) {
            return;
        }
        self.flush_active_field();
        if let Some((component, variant)) = self.master_target() {
            let Some(sel) = self.master_single_selection() else {
                return;
            };
            let Some(mut layout) = self
                .doc
                .master_node(component, variant, sel)
                .and_then(|n| n.layout)
            else {
                return;
            };
            edit(&mut layout);
            let snapshot = self.doc.clone();
            let measurer = self.paint_measurer();
            let outcome =
                self.doc
                    .master_set_layout_with(component, variant, sel, Some(layout), &measurer);
            self.commit_master_outcome(snapshot, outcome, label, cx);
            cx.notify();
            return;
        }
        let Some(sel) = self.single_selection() else {
            return;
        };
        let Some(mut layout) = self.doc.find(sel).and_then(|n| n.layout) else {
            return;
        };
        let current = layout;
        edit(&mut layout);
        if layout == current {
            // Clicking the already-active direction/align (Sol
            // PR32): no history, and on a cache frame no pinned
            // Layout override for an unchanged effective value.
            self.status = "Unchanged".to_string();
            cx.notify();
            return;
        }
        if self.doc.is_cache_descendant(sel) {
            // Layout override (§7.1): whole AutoLayout value on the
            // owning instance; nested-instance boundaries refuse in
            // the doc API and surface as a status message.
            self.apply_cache_override(OverrideValue::Layout(layout), label);
            cx.notify();
            return;
        }
        self.relayout(cx);
        let snapshot = self.doc.clone();
        if self.doc.set_auto_layout(sel, layout) {
            if self.relayout(cx) {
                self.history.push_snapshot(snapshot);
                self.status = label.to_string();
            } else {
                self.doc = snapshot;
            }
        }
        cx.notify();
    }
    pub(crate) fn set_sizing(&mut self, width_axis: bool, mode: SizeMode, cx: &mut Context<Self>) {
        // Properties/chrome mutation (Sol PR32 audit): finish
        // any inline edit first; a refused commit aborts, so
        // this never mutates over a pending text buffer.
        if !self.finish_inline_edit(cx) {
            return;
        }
        self.flush_active_field();
        if let Some((component, variant)) = self.master_target() {
            let Some(sel) = self.master_single_selection() else {
                return;
            };
            let snapshot = self.doc.clone();
            let measurer = self.paint_measurer();
            let outcome = self
                .doc
                .master_set_sizing_with(component, variant, sel, width_axis, mode, &measurer);
            self.commit_master_outcome(
                snapshot,
                outcome,
                &format!(
                    "Master {} sizing: {mode:?}",
                    if width_axis { "Width" } else { "Height" }
                ),
                cx,
            );
            cx.notify();
            return;
        }
        let Some(sel) = self.single_selection() else {
            return;
        };
        self.relayout(cx);
        let snapshot = self.doc.clone();
        if self.doc.set_sizing_mode(sel, width_axis, mode) {
            if self.relayout(cx) {
                self.history.push_snapshot(snapshot);
                self.status = format!(
                    "{} sizing: {mode:?}",
                    if width_axis { "Width" } else { "Height" }
                );
            } else {
                self.doc = snapshot;
            }
        } else if self.doc.is_cache_descendant(sel) {
            self.status = "Sizing inside a component is master intent".to_string();
        }
        cx.notify();
    }
    /// Whether a Properties field is editable for the current single
    /// selection (RFC §9: managed x/y read-only, w/h Fixed-only,
    /// gap/padding only on auto frames).
    pub(crate) fn field_enabled(&self, id: FieldId) -> bool {
        if id == FieldId::ComponentName {
            return false; // rendered directly by picker/banner
        }
        if let Some((component, variant)) = self.master_target() {
            let Some(sel) = self.master_single_selection() else {
                return false;
            };
            let Some(n) = self.doc.master_node(component, variant, sel) else {
                return false;
            };
            let instance = n.instance.is_some();
            let is_root = Some(sel) == self.master_root_id();
            let managed = self
                .master_parent_id(sel)
                .and_then(|p| self.doc.master_node(component, variant, p))
                .map(|p| p.layout.is_some())
                .unwrap_or(false);
            return match id {
                FieldId::X | FieldId::Y => !is_root && !managed,
                FieldId::W => {
                    axis_editable(&n, true) && !(is_root && n.sizing.width.mode == SizeMode::Hug)
                }
                FieldId::H => {
                    axis_editable(&n, false) && !(is_root && n.sizing.height.mode == SizeMode::Hug)
                }
                FieldId::Gap
                | FieldId::PadLeft
                | FieldId::PadRight
                | FieldId::PadTop
                | FieldId::PadBottom => n.layout.is_some() && !instance,
                FieldId::Text => n.kind == NodeKind::Text && !instance,
                FieldId::Name => true,
                FieldId::Hex => !instance,
                FieldId::ComponentName => false,
                // Master font size is not edited in Properties yet;
                // the field exists for canvas/override use.
                FieldId::FontSize => false,
            };
        }
        let Some(sel) = self.single_selection() else {
            return false;
        };
        let Some(n) = self.doc.find(sel) else {
            return false;
        };
        if self.doc.is_cache_descendant(sel) {
            // RFC 0002 §9 cache-node Properties: override-capable
            // fields write overrides; geometry/name/sizing stay
            // read-only master intent. A nested instance node is a
            // boundary, never an override endpoint (§6.2).
            if n.instance.is_some() {
                return false;
            }
            return match id {
                FieldId::Text | FieldId::FontSize => n.kind == NodeKind::Text,
                FieldId::Hex => true,
                FieldId::Gap
                | FieldId::PadLeft
                | FieldId::PadRight
                | FieldId::PadTop
                | FieldId::PadBottom => n.kind == NodeKind::Frame && n.layout.is_some(),
                _ => false,
            };
        }
        let instance = n.instance.is_some();
        match id {
            FieldId::X | FieldId::Y => !self.doc.is_managed(sel),
            FieldId::W => axis_editable(n, true),
            FieldId::H => axis_editable(n, false),
            FieldId::Gap
            | FieldId::PadLeft
            | FieldId::PadRight
            | FieldId::PadTop
            | FieldId::PadBottom => n.layout.is_some() && !instance,
            FieldId::Text => n.kind == NodeKind::Text && !instance,
            FieldId::Name => true,
            FieldId::Hex => !instance,
            FieldId::ComponentName => false,
            FieldId::FontSize => n.kind == NodeKind::Text && !instance,
        }
    }
    /// Snap targets: every node except the selection and its
    /// descendants (selected objects never snap to themselves).
    pub(crate) fn snap_targets(&self) -> Vec<Rect> {
        let roots = self.top_level_selection();
        self.doc
            .flatten()
            .iter()
            .filter(|n| {
                !roots.contains(&n.id) && !roots.iter().any(|&r| self.doc.is_descendant(r, n.id))
            })
            .map(|n| (n.x, n.y, n.w, n.h))
            .collect()
    }
    pub(crate) fn selection_bbox(&self) -> Option<Rect> {
        let rects: Vec<Rect> = self
            .top_level_selection()
            .iter()
            .filter_map(|id| self.doc.find(*id).map(|n| (n.x, n.y, n.w, n.h)))
            .collect();
        selection_bbox(&rects)
    }
    pub(crate) fn undo(&mut self, cx: &mut Context<Self>) {
        // Mid-edit undo is session-local; document history is only
        // touched by the single commit entry.
        if self.text_edit.is_some() || self.active_field.is_some() {
            if let Some(input) = self.active_input_mut() {
                input.session_undo();
            }
            cx.notify();
            return;
        }
        if self.history.undo(&mut self.doc) {
            self.prune_selection();
            self.status = "Undo".to_string();
            // §9.1 reconciliation: exit master if its target vanished.
            self.reconcile_editor_state();
            let reconciled = self.status.clone();
            if self.relayout(cx) {
                self.status = reconciled;
            }
        } else {
            self.status = "Nothing to undo".to_string();
        }
        cx.notify();
    }
    pub(crate) fn redo(&mut self, cx: &mut Context<Self>) {
        if self.text_edit.is_some() || self.active_field.is_some() {
            if let Some(input) = self.active_input_mut() {
                input.session_redo();
            }
            cx.notify();
            return;
        }
        if self.history.redo(&mut self.doc) {
            self.prune_selection();
            self.status = "Redo".to_string();
            // §9.1 reconciliation: exit master if its target vanished.
            self.reconcile_editor_state();
            let reconciled = self.status.clone();
            if self.relayout(cx) {
                self.status = reconciled;
            }
        } else {
            self.status = "Nothing to redo".to_string();
        }
        cx.notify();
    }
    pub(crate) fn nudge(&mut self, dx: f32, dy: f32, big: bool, cx: &mut Context<Self>) {
        if let Some((component, variant)) = self.master_target() {
            if self.master_selection.is_empty() {
                return;
            }
            let step = if big { 10.0 } else { 1.0 };
            let snapshot = self.doc.clone();
            let mut moved = false;
            for id in self.master_top_level_selection() {
                let Some(node) = self.doc.master_node(component, variant, id) else {
                    continue;
                };
                let Some(offset) = node.offset else {
                    continue;
                };
                if self
                    .doc
                    .master_move_node_to(
                        component,
                        variant,
                        id,
                        DocPoint {
                            x: offset.x + dx * step,
                            y: offset.y + dy * step,
                        },
                    )
                    .is_changed()
                {
                    moved = true;
                }
            }
            if moved {
                self.history.push_snapshot(snapshot);
                self.relayout(cx);
                self.status = format!("Moved in master by ({:.0}, {:.0})", dx * step, dy * step);
            } else {
                self.status =
                    "Nudge ignored: master root or managed child position is layout-owned"
                        .to_string();
            }
            cx.notify();
            return;
        }
        if self.selection.is_empty() {
            return;
        }
        if self
            .top_level_selection()
            .iter()
            .any(|&id| self.doc.is_managed(id) || self.doc.is_cache_descendant(id))
        {
            self.status =
                "Nudge ignored: position is managed by parent auto-layout or a component master"
                    .to_string();
            cx.notify();
            return;
        }
        let step = if big { 10.0 } else { 1.0 };
        let snapshot = self.doc.clone();
        let mut moved = false;
        for id in self.top_level_selection() {
            moved |= self.doc.move_node(id, dx * step, dy * step);
        }
        if moved {
            self.history.push_snapshot(snapshot);
        }
        self.status = format!("Moved by ({:.0}, {:.0})", dx * step, dy * step);
        cx.notify();
    }
    pub(crate) fn zoom_at(&mut self, cx: f32, cy: f32, factor: f32) {
        let old = self.zoom;
        let new = (old * factor).clamp(0.1, 8.0);
        let r = new / old;
        self.pan.0 = cx - (cx - self.pan.0) * r;
        self.pan.1 = cy - (cy - self.pan.1) * r;
        self.zoom = new;
    }
    pub(crate) fn zoom_centered(&mut self, factor: f32, cx: &mut Context<Self>) {
        let (_, _, w, h) = self.canvas_rect.get();
        self.zoom_at(w / 2.0, h / 2.0, factor);
        self.status = format!("Zoom {:.0}%", self.zoom * 100.0);
        cx.notify();
    }
    pub(crate) fn field_value(&self, id: FieldId) -> String {
        if id == FieldId::ComponentName {
            return self.fields[id.idx()]
                .target
                .map(|component| self.component_name(component))
                .unwrap_or_default();
        }
        if let Some((component, variant)) = self.master_target() {
            let Some(sel) = self.master_single_selection() else {
                return String::new();
            };
            let Some(n) = self.doc.master_node(component, variant, sel) else {
                return String::new();
            };
            // Geometry fields show resolved preview rect (root at
            // origin); intent fields show authored values.
            let rect = if matches!(id, FieldId::X | FieldId::Y | FieldId::W | FieldId::H) {
                self.doc
                    .master_preview_with(component, variant, &self.paint_measurer())
                    .and_then(|preview| {
                        fn find(node: &Node, id: u64) -> Option<Rect> {
                            if node.id == id {
                                return Some((node.x, node.y, node.w, node.h));
                            }
                            node.children.iter().find_map(|c| find(c, id))
                        }
                        find(&preview.root, sel)
                    })
            } else {
                None
            }
            .unwrap_or((n.x, n.y, n.w, n.h));
            return match id {
                FieldId::Name => n.name.clone(),
                FieldId::Text => n.text.clone(),
                FieldId::X => fmt_num(rect.0),
                FieldId::Y => fmt_num(rect.1),
                FieldId::W => fmt_num(rect.2),
                FieldId::H => fmt_num(rect.3),
                FieldId::Hex => n.fill.to_hex(),
                FieldId::Gap => fmt_num(n.layout.map(|l| l.gap).unwrap_or(0.0)),
                FieldId::PadLeft => fmt_num(n.layout.map(|l| l.padding.left).unwrap_or(0.0)),
                FieldId::PadRight => fmt_num(n.layout.map(|l| l.padding.right).unwrap_or(0.0)),
                FieldId::PadTop => fmt_num(n.layout.map(|l| l.padding.top).unwrap_or(0.0)),
                FieldId::PadBottom => fmt_num(n.layout.map(|l| l.padding.bottom).unwrap_or(0.0)),
                FieldId::ComponentName => String::new(),
                FieldId::FontSize => fmt_num(n.font_size),
            };
        }
        let Some(sel) = self.single_selection() else {
            return String::new();
        };
        let Some(n) = self.doc.find(sel) else {
            return String::new();
        };
        match id {
            FieldId::Name => n.name.clone(),
            FieldId::Text => n.text.clone(),
            FieldId::X => fmt_num(n.x),
            FieldId::Y => fmt_num(n.y),
            FieldId::W => fmt_num(n.w),
            FieldId::H => fmt_num(n.h),
            FieldId::Hex => n.fill.to_hex(),
            FieldId::Gap => fmt_num(n.layout.map(|l| l.gap).unwrap_or(0.0)),
            FieldId::PadLeft => fmt_num(n.layout.map(|l| l.padding.left).unwrap_or(0.0)),
            FieldId::PadRight => fmt_num(n.layout.map(|l| l.padding.right).unwrap_or(0.0)),
            FieldId::PadTop => fmt_num(n.layout.map(|l| l.padding.top).unwrap_or(0.0)),
            FieldId::PadBottom => fmt_num(n.layout.map(|l| l.padding.bottom).unwrap_or(0.0)),
            FieldId::ComponentName => String::new(),
            FieldId::FontSize => fmt_num(n.font_size),
        }
    }
    pub(crate) fn activate_field(
        &mut self,
        id: FieldId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.text_edit.is_some() && !self.commit_text_edit(cx) {
            // Refused commit (caps): session stays open, no field
            // is activated over it.
            cx.notify();
            return;
        }
        if let Some(active) = self.active_field {
            if active == id {
                return; // re-click handled by field_mouse_down (cursor)
            }
            self.flush_active_field();
        }
        if id == FieldId::ComponentName {
            return; // activated via activate_component_rename
        }
        let Some(sel) = (if self.in_master() {
            self.master_single_selection()
        } else {
            self.single_selection()
        }) else {
            return;
        };
        if !self.field_enabled(id) {
            self.status = match id {
                FieldId::X | FieldId::Y => "Position is managed by parent auto-layout".to_string(),
                FieldId::W | FieldId::H => "Size is Hug/Fill — use the sizing selector".to_string(),
                _ => "Field is not editable for this node".to_string(),
            };
            cx.notify();
            return;
        }
        let value = self.field_value(id);
        let focus = self.fields[id.idx()].focus.clone();
        let field = &mut self.fields[id.idx()];
        field.input.reset(value.clone(), true); // select-all on focus
        field.original = value;
        field.target = Some(sel);
        field.active = true;
        field.error = false;
        self.active_field = Some(id);
        self.status = format!("Editing {id:?} — Enter commit, Esc cancel, Tab next");
        window.focus(&focus, cx);
        cx.notify();
    }
    /// Click inside a field: first click activates (select-all),
    /// clicks while active place/extend the cursor from the shaped
    /// line, committing any live IME composition first.
    pub(crate) fn field_mouse_down(
        &mut self,
        id: FieldId,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_field != Some(id) {
            self.activate_field(id, window, cx);
            return;
        }
        let (fx, _fy, _fw, _fh) = self.fields[id.idx()].bounds.get();
        let buffer = self.fields[id.idx()].input.buffer.clone();
        let shaped = self.shape_editor_line(window, &buffer, 14.0);
        let byte = shaped
            .closest_index_for_x(px(f32p(ev.position.x) - fx - 8.0))
            .min(buffer.len());
        let input = &mut self.fields[id.idx()].input;
        input.marked = None;
        input.move_cursor(byte, ev.modifiers.shift);
        cx.notify();
    }
    pub(crate) fn clear_field_error(&mut self) {
        if let Some(id) = self.active_field {
            self.fields[id.idx()].error = false;
        }
    }
    fn deactivate_field(&mut self, id: FieldId) {
        let field = &mut self.fields[id.idx()];
        field.active = false;
        field.error = false;
        field.target = None;
        field.input.marked = None;
        if self.active_field == Some(id) {
            self.active_field = None;
        }
    }
    /// Cancel: buffer dropped, document/history untouched.
    pub(crate) fn cancel_field(&mut self, id: FieldId) {
        let value = self.field_value(id);
        self.fields[id.idx()].input.reset(value, false);
        self.deactivate_field(id);
        self.status = "Edit cancelled".to_string();
    }
    /// Validate + apply once. Returns false (staying active, error
    /// flagged) on invalid input so Enter never loses the buffer;
    /// unchanged values record no history. One undo entry per commit.
    pub(crate) fn commit_field(&mut self, id: FieldId) -> bool {
        // Flush live IME composition: marked text becomes final.
        // A refused commit restores the marked range (Dot PR29
        // P3): the field stays active, so the composition must
        // survive exactly as it was, not silently unmark.
        let marked = self.fields[id.idx()].input.marked.take();
        let buffer = self.fields[id.idx()].input.buffer.clone();
        let original = self.fields[id.idx()].original.clone();
        let target = self.fields[id.idx()].target;
        if id == FieldId::ComponentName {
            return self.commit_component_rename(buffer, original, target, marked);
        }
        if self.in_master() {
            return self.commit_master_field(id, buffer, original, target, marked);
        }
        if target.is_none() || self.single_selection() != target {
            // Selection moved under the edit: never apply stale input
            // to a different node.
            self.deactivate_field(id);
            self.status = "Edit discarded (selection changed)".to_string();
            return true;
        }
        let sel = target.unwrap();
        if self.doc.is_cache_descendant(sel) {
            // RFC 0002 §9: override-capable fields write overrides
            // on the owning instance (PR32); everything else inside
            // an instance stays master intent.
            return self.commit_cache_field(id, buffer, original, marked);
        }
        if self.doc.is_instance(sel)
            && matches!(
                id,
                FieldId::Text
                    | FieldId::Hex
                    | FieldId::Gap
                    | FieldId::PadLeft
                    | FieldId::PadRight
                    | FieldId::PadTop
                    | FieldId::PadBottom
                    | FieldId::FontSize
            )
        {
            self.deactivate_field(id);
            self.status = "Instance root fields are master intent (override a descendant instead)"
                .to_string();
            return true;
        }
        if buffer == original {
            self.deactivate_field(id);
            self.status = "Unchanged".to_string();
            return true;
        }
        let invalid = |this: &mut Self, msg: &str| -> bool {
            this.fields[id.idx()].input.marked = marked.clone();
            this.fields[id.idx()].error = true;
            this.status = msg.to_string();
            false
        };
        match id {
            FieldId::Name => {
                let name = buffer.trim();
                if name.is_empty() {
                    return invalid(self, "Name must not be empty");
                }
                if name.chars().count() > 200 {
                    return invalid(self, "Name too long (max 200 chars)");
                }
                if self.doc.find(sel).map(|n| n.name.as_str()) != Some(name) {
                    // Name growth is transactional (Dot PR29 P2),
                    // like text: caps are validated inside
                    // `set_name` before history is recorded, so a
                    // refused rename (Properties field or Layers
                    // double-click, which activates this same
                    // field) leaves document, selection, and
                    // history untouched and the field active with
                    // its buffer. No resolve: a canvas name is
                    // not cache content.
                    let snapshot = self.doc.clone();
                    if !self.doc.set_name(sel, name) {
                        return invalid(self, "Name refused: component caps exceeded");
                    }
                    self.history.push_snapshot(snapshot);
                }
                self.status = format!("Renamed to \"{name}\"");
            }
            FieldId::Text => {
                if buffer.chars().count() > 10_000 {
                    return invalid(self, "Text too long (max 10000 chars)");
                }
                if self.doc.find(sel).map(|n| n.text.as_str()) != Some(buffer.as_str()) {
                    // Text growth is transactional (Dot PR29 P2):
                    // caps are validated inside `set_text` and the
                    // document must resolve before history is
                    // recorded. Refusal keeps the field active
                    // with its buffer, document/selection/history
                    // untouched (blur reverts, as for any invalid
                    // field value).
                    let snapshot = self.doc.clone();
                    if !self.doc.set_text(sel, &buffer) {
                        return invalid(self, "Text refused: component caps exceeded");
                    }
                    if self.doc.has_components() && !self.doc.resolve() {
                        self.doc = snapshot;
                        return invalid(
                            self,
                            "Text refused: resolve failed (component caps or id allocator)",
                        );
                    }
                    self.history.push_snapshot(snapshot);
                }
                self.status = "Text updated".to_string();
            }
            FieldId::Hex => match Color::from_hex(buffer.trim()) {
                Some(c) => {
                    if self.doc.find(sel).map(|n| n.fill) != Some(c) {
                        self.history.commit(&self.doc);
                        self.doc.set_fill(sel, c);
                    }
                    self.status = format!("Fill {}", c.to_hex());
                }
                None => return invalid(self, "Invalid hex colour (use #rrggbb)"),
            },
            FieldId::Gap
            | FieldId::PadLeft
            | FieldId::PadRight
            | FieldId::PadTop
            | FieldId::PadBottom => {
                let Some(v) = parse_layout_number(&buffer) else {
                    return invalid(self, "Invalid number");
                };
                let Some(mut layout) = self.doc.find(sel).and_then(|n| n.layout) else {
                    self.deactivate_field(id);
                    return true;
                };
                match id {
                    FieldId::Gap => layout.gap = v,
                    FieldId::PadLeft => layout.padding.left = v,
                    FieldId::PadRight => layout.padding.right = v,
                    FieldId::PadTop => layout.padding.top = v,
                    FieldId::PadBottom => layout.padding.bottom = v,
                    _ => unreachable!(),
                }
                let snapshot = self.doc.clone();
                let mut refused = false;
                if self.doc.set_auto_layout(sel, layout) {
                    // Immediate resolved geometry; render relayouts
                    // with the GPUI measurer before paint anyway. A
                    // refused resolve rolls the edit back with no
                    // history instead of reporting success.
                    if self.doc.resolve() {
                        self.history.push_snapshot(snapshot);
                    } else {
                        self.doc = snapshot;
                        refused = true;
                    }
                }
                self.status = if refused {
                    "Edit refused: resolve failed (component caps or id allocator)".to_string()
                } else {
                    format!("{id:?} = {}", fmt_num(v))
                };
            }
            FieldId::X | FieldId::Y | FieldId::W | FieldId::H => {
                let Some(v) = parse_field_number(&buffer) else {
                    return invalid(self, "Invalid number");
                };
                if matches!(id, FieldId::W | FieldId::H) && v < 1.0 {
                    return invalid(self, "Width/height must be at least 1");
                }
                if self.doc.find(sel).is_none() {
                    self.deactivate_field(id);
                    return true;
                }
                let axis = match id {
                    FieldId::X => RectAxis::X,
                    FieldId::Y => RectAxis::Y,
                    FieldId::W => RectAxis::W,
                    FieldId::H => RectAxis::H,
                    _ => unreachable!(),
                };
                let snapshot = self.doc.clone();
                match self.doc.set_rect_axis_intent(sel, axis, v) {
                    RectEdit::Changed => {
                        if self.doc.resolve() {
                            self.history.push_snapshot(snapshot);
                            self.status = format!("{id:?} = {}", fmt_num(v));
                        } else {
                            self.doc = snapshot;
                            self.status =
                                "Edit refused: resolve failed (component caps or id allocator)"
                                    .to_string();
                        }
                    }
                    RectEdit::Unchanged => self.status = "Unchanged".to_string(),
                    RectEdit::Rejected => {
                        return invalid(self, "Value out of domain for this node");
                    }
                }
            }
            FieldId::FontSize => {
                let Some(v) = parse_field_number(&buffer) else {
                    return invalid(self, "Invalid number");
                };
                if v <= 0.0 || v > 1e6 {
                    return invalid(self, "Font size must be in (0, 1000000]");
                }
                if self.doc.find(sel).map(|n| n.font_size) != Some(v) {
                    let snapshot = self.doc.clone();
                    if !self.doc.set_font_size(sel, v) {
                        return invalid(self, "Font size refused: component caps exceeded");
                    }
                    if self.doc.has_components() && !self.doc.resolve() {
                        self.doc = snapshot;
                        return invalid(
                            self,
                            "Font size refused: resolve failed (component caps or id allocator)",
                        );
                    }
                    self.history.push_snapshot(snapshot);
                }
                self.status = format!("Font size = {}", fmt_num(v));
            }
            FieldId::ComponentName => unreachable!("handled above"),
        }
        self.deactivate_field(id);
        true
    }

    /// Cache-node Properties commit (RFC 0002 §9, PR32): the field
    /// value becomes an override on the owning instance — one undo
    /// step, refusal keeps the field active with its buffer (same
    /// contract as plain commits). Geometry/name/sizing fields are
    /// read-only here and never reach this path enabled.
    fn commit_cache_field(
        &mut self,
        id: FieldId,
        buffer: String,
        original: String,
        marked: Option<std::ops::Range<usize>>,
    ) -> bool {
        if buffer == original {
            self.deactivate_field(id);
            self.status = "Unchanged".to_string();
            return true;
        }
        let invalid = |this: &mut Self, msg: &str| -> bool {
            this.fields[id.idx()].input.marked = marked.clone();
            this.fields[id.idx()].error = true;
            this.status = msg.to_string();
            false
        };
        let Some(sel) = self.single_selection() else {
            self.deactivate_field(id);
            return true;
        };
        let value = match id {
            FieldId::Text => {
                if buffer.chars().count() > 10_000 {
                    return invalid(self, "Text too long (max 10000 chars)");
                }
                OverrideValue::Text(buffer)
            }
            FieldId::FontSize => {
                let Some(v) = parse_field_number(&buffer) else {
                    return invalid(self, "Invalid number");
                };
                if v <= 0.0 || v > 1e6 {
                    return invalid(self, "Font size must be in (0, 1000000]");
                }
                OverrideValue::FontSize(v)
            }
            FieldId::Hex => match Color::from_hex(buffer.trim()) {
                Some(c) => OverrideValue::Fill(c),
                None => return invalid(self, "Invalid hex colour (use #rrggbb)"),
            },
            FieldId::Gap
            | FieldId::PadLeft
            | FieldId::PadRight
            | FieldId::PadTop
            | FieldId::PadBottom => {
                let Some(v) = parse_layout_number(&buffer) else {
                    return invalid(self, "Invalid number");
                };
                let Some(mut layout) = self.doc.find(sel).and_then(|n| n.layout) else {
                    self.deactivate_field(id);
                    self.status =
                        "Layout overrides need an auto-layout frame in the master".to_string();
                    return true;
                };
                match id {
                    FieldId::Gap => layout.gap = v,
                    FieldId::PadLeft => layout.padding.left = v,
                    FieldId::PadRight => layout.padding.right = v,
                    FieldId::PadTop => layout.padding.top = v,
                    FieldId::PadBottom => layout.padding.bottom = v,
                    _ => unreachable!(),
                }
                OverrideValue::Layout(layout)
            }
            _ => {
                self.deactivate_field(id);
                self.status =
                    "That field is master intent inside a component (edit the master or detach)"
                        .to_string();
                return true;
            }
        };
        // Parsed-vs-effective, not raw-string, equality (Sol
        // PR32): reformatting an unchanged value (`8` -> `8.0`,
        // `16` -> `16.0`, hex case) must not pin an override or
        // record undo — the instance keeps tracking the master.
        // An already-pinned override with this same effective
        // value is left in place, also with no history.
        let unchanged = self.doc.find(sel).is_some_and(|node| match &value {
            OverrideValue::Text(s) => node.text == *s,
            OverrideValue::Fill(c) => node.fill == *c,
            OverrideValue::FontSize(v) => node.font_size == *v,
            OverrideValue::Layout(l) => node.layout == Some(*l),
        });
        if unchanged {
            self.deactivate_field(id);
            self.status = "Unchanged".to_string();
            return true;
        }
        let label = format!("{id:?} override");
        if self.apply_cache_override(value, &label) {
            self.deactivate_field(id);
            true
        } else {
            // Refused (caps/eligibility): keep buffer + composition.
            self.fields[id.idx()].input.marked = marked;
            self.fields[id.idx()].error = true;
            false
        }
    }

    /// Component rename commit (picker/banner field): collision and
    /// invalid names keep the field active with its buffer; a
    /// committed rename is one undo step, unchanged records none.
    fn commit_component_rename(
        &mut self,
        buffer: String,
        original: String,
        target: Option<u64>,
        marked: Option<std::ops::Range<usize>>,
    ) -> bool {
        let id = FieldId::ComponentName;
        let Some(component) = target else {
            self.deactivate_field(id);
            self.status = "Rename discarded (component gone)".to_string();
            return true;
        };
        if buffer.trim() == original.trim() {
            self.deactivate_field(id);
            self.status = "Unchanged".to_string();
            return true;
        }
        let snapshot = self.doc.clone();
        match self.doc.rename_component(component, &buffer) {
            RenameComponentOutcome::Renamed => {
                self.history.push_snapshot(snapshot);
                self.status = format!("Component renamed to \"{}\"", buffer.trim());
                self.deactivate_field(id);
                true
            }
            RenameComponentOutcome::Unchanged => {
                self.deactivate_field(id);
                self.status = "Unchanged".to_string();
                true
            }
            RenameComponentOutcome::Collision => {
                self.fields[id.idx()].input.marked = marked;
                self.fields[id.idx()].error = true;
                self.status = format!("A component named \"{}\" already exists", buffer.trim());
                false
            }
            RenameComponentOutcome::Invalid => {
                self.fields[id.idx()].input.marked = marked;
                self.fields[id.idx()].error = true;
                self.status = "Component name must be 1-200 chars, no controls".to_string();
                false
            }
            RenameComponentOutcome::NotFound => {
                self.deactivate_field(id);
                self.status = "Rename discarded (component gone)".to_string();
                true
            }
            RenameComponentOutcome::Refused => {
                self.fields[id.idx()].input.marked = marked;
                self.fields[id.idx()].error = true;
                self.status = "Rename refused: component caps exceeded".to_string();
                false
            }
        }
    }

    /// Master-mode Properties commit: same field contract as canvas
    /// (invalid keeps buffer, unchanged records no history), applied
    /// through the transactional master ops as one undo step.
    fn commit_master_field(
        &mut self,
        id: FieldId,
        buffer: String,
        original: String,
        target: Option<u64>,
        marked: Option<std::ops::Range<usize>>,
    ) -> bool {
        let Some((component, variant)) = self.master_target() else {
            self.deactivate_field(id);
            return true;
        };
        if target.is_none() || self.master_single_selection() != target {
            self.deactivate_field(id);
            self.status = "Edit discarded (selection changed)".to_string();
            return true;
        }
        let sel = target.unwrap();
        if buffer == original {
            self.deactivate_field(id);
            self.status = "Unchanged".to_string();
            return true;
        }
        let invalid = |this: &mut Self, msg: &str| -> bool {
            this.fields[id.idx()].input.marked = marked.clone();
            this.fields[id.idx()].error = true;
            this.status = msg.to_string();
            false
        };
        let snapshot = self.doc.clone();
        let outcome = match id {
            FieldId::Name => {
                let name = buffer.trim();
                if name.is_empty() {
                    return invalid(self, "Name must not be empty");
                }
                if name.chars().count() > 200 {
                    return invalid(self, "Name too long (max 200 chars)");
                }
                self.doc.master_set_name(component, variant, sel, name)
            }
            FieldId::Text => {
                if buffer.chars().count() > 10_000 {
                    return invalid(self, "Text too long (max 10000 chars)");
                }
                self.doc.master_set_text(component, variant, sel, &buffer)
            }
            FieldId::Hex => match Color::from_hex(buffer.trim()) {
                Some(c) => self.doc.master_set_fill(component, variant, sel, c),
                None => return invalid(self, "Invalid hex colour (use #rrggbb)"),
            },
            FieldId::Gap
            | FieldId::PadLeft
            | FieldId::PadRight
            | FieldId::PadTop
            | FieldId::PadBottom => {
                let Some(v) = parse_layout_number(&buffer) else {
                    return invalid(self, "Invalid number");
                };
                let Some(mut layout) = self
                    .doc
                    .master_node(component, variant, sel)
                    .and_then(|n| n.layout)
                else {
                    self.deactivate_field(id);
                    return true;
                };
                match id {
                    FieldId::Gap => layout.gap = v,
                    FieldId::PadLeft => layout.padding.left = v,
                    FieldId::PadRight => layout.padding.right = v,
                    FieldId::PadTop => layout.padding.top = v,
                    FieldId::PadBottom => layout.padding.bottom = v,
                    _ => unreachable!(),
                }
                let measurer = self.paint_measurer();
                self.doc
                    .master_set_layout_with(component, variant, sel, Some(layout), &measurer)
            }
            FieldId::X | FieldId::Y | FieldId::W | FieldId::H => {
                let Some(v) = parse_field_number(&buffer) else {
                    return invalid(self, "Invalid number");
                };
                if matches!(id, FieldId::W | FieldId::H) && v < 1.0 {
                    return invalid(self, "Width/height must be at least 1");
                }
                let axis = match id {
                    FieldId::X => RectAxis::X,
                    FieldId::Y => RectAxis::Y,
                    FieldId::W => RectAxis::W,
                    FieldId::H => RectAxis::H,
                    _ => unreachable!(),
                };
                let measurer = self.paint_measurer();
                self.doc
                    .master_set_rect_axis_with(component, variant, sel, axis, v, &measurer)
            }
            FieldId::ComponentName => unreachable!("handled above"),
            // Disabled in master mode (field_enabled); refuse if a
            // stale activation ever reaches commit.
            FieldId::FontSize => MasterEditOutcome::Refused,
        };
        match outcome {
            MasterEditOutcome::Changed { pruned } => {
                self.history.push_snapshot(snapshot);
                self.status = if pruned > 0 {
                    format!("Master updated — {pruned} override(s) pruned")
                } else {
                    "Master updated — instances re-expanded".to_string()
                };
            }
            MasterEditOutcome::Unchanged => {
                self.status = "Unchanged".to_string();
            }
            MasterEditOutcome::Refused | MasterEditOutcome::Cycle => {
                return invalid(self, "Edit refused: component caps or value out of domain");
            }
        }
        self.deactivate_field(id);
        true
    }
    /// Blur/chrome-action path: commit if valid, revert if not, so a
    /// half-typed invalid value never traps focus or reaches the doc.
    pub(crate) fn flush_active_field(&mut self) {
        if let Some(id) = self.active_field {
            if !self.commit_field(id) {
                let msg = self.status.clone();
                self.cancel_field(id);
                self.status = format!("{msg} — reverted");
            }
        }
    }
    fn next_field(&self, id: FieldId, backwards: bool) -> FieldId {
        if id == FieldId::ComponentName {
            return id;
        }
        // Tab order follows panel order, skipping read-only fields
        // (managed x/y, Hug/Fill w/h) and absent sections.
        let mut order = Vec::new();
        if self.field_enabled(FieldId::Name) {
            order.push(FieldId::Name);
        }
        for f in [FieldId::X, FieldId::Y, FieldId::W, FieldId::H] {
            if self.field_enabled(f) {
                order.push(f);
            }
        }
        if self.field_enabled(FieldId::Text) {
            order.push(FieldId::Text);
        }
        if self.field_enabled(FieldId::FontSize) {
            order.push(FieldId::FontSize);
        }
        if self.field_enabled(FieldId::Gap) {
            order.extend([
                FieldId::Gap,
                FieldId::PadLeft,
                FieldId::PadRight,
                FieldId::PadTop,
                FieldId::PadBottom,
            ]);
        }
        if self.field_enabled(FieldId::Hex) {
            order.push(FieldId::Hex);
        }
        if order.is_empty() {
            return id;
        }
        let pos = order.iter().position(|f| *f == id).unwrap_or(0);
        let len = order.len();
        order[if backwards {
            (pos + len - 1) % len
        } else {
            (pos + 1) % len
        }]
    }
    pub(crate) fn field_key_down(
        &mut self,
        id: FieldId,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_field != Some(id) {
            return;
        }
        let m = &ev.keystroke.modifiers;
        let ctrl = m.control || m.platform;
        let key = ev.keystroke.key.as_str();
        let composing = self.fields[id.idx()].input.marked.is_some();
        let root = self.focus_handle.clone();
        match key {
            // Escape cancels composition first, the field second.
            "escape" if composing => {
                self.fields[id.idx()].input.cancel_composition();
                cx.stop_propagation();
                cx.notify();
            }
            "escape" => {
                self.cancel_field(id);
                window.focus(&root, cx);
                cx.stop_propagation();
                cx.notify();
            }
            // Enter commits composition first, the field second.
            "enter" if composing => {
                self.fields[id.idx()].input.marked = None;
                cx.stop_propagation();
                cx.notify();
            }
            "enter" => {
                if self.commit_field(id) {
                    window.focus(&root, cx);
                }
                cx.stop_propagation();
                cx.notify();
            }
            "tab" => {
                if self.commit_field(id) {
                    let next = self.next_field(id, m.shift);
                    self.activate_field(next, window, cx);
                }
                cx.stop_propagation();
                cx.notify();
            }
            "backspace" => {
                self.fields[id.idx()].input.backspace();
                self.clear_field_error();
                cx.stop_propagation();
                cx.notify();
            }
            "delete" => {
                self.fields[id.idx()].input.delete_forward();
                self.clear_field_error();
                cx.stop_propagation();
                cx.notify();
            }
            "left" | "arrowleft" => {
                let input = &mut self.fields[id.idx()].input;
                let (a, b) = input.selection_range();
                let to = if !m.shift && a != b {
                    a
                } else {
                    input.prev_boundary(input.cursor)
                };
                input.move_cursor(to, m.shift);
                cx.stop_propagation();
                cx.notify();
            }
            "right" | "arrowright" => {
                let input = &mut self.fields[id.idx()].input;
                let (a, b) = input.selection_range();
                let to = if !m.shift && a != b {
                    b
                } else {
                    input.next_boundary(input.cursor)
                };
                input.move_cursor(to, m.shift);
                cx.stop_propagation();
                cx.notify();
            }
            "home" => {
                self.fields[id.idx()].input.move_cursor(0, m.shift);
                cx.stop_propagation();
                cx.notify();
            }
            "end" => {
                let end = self.fields[id.idx()].input.buffer.len();
                self.fields[id.idx()].input.move_cursor(end, m.shift);
                cx.stop_propagation();
                cx.notify();
            }
            "a" if ctrl => {
                self.fields[id.idx()].input.select_all();
                cx.stop_propagation();
                cx.notify();
            }
            "c" if ctrl => {
                let text = self.fields[id.idx()].input.selected_text();
                if !text.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                cx.stop_propagation();
            }
            "x" if ctrl => {
                let input = &mut self.fields[id.idx()].input;
                let cut = input.selected_text();
                if !cut.is_empty() {
                    input.push_undo();
                    input.delete_selection();
                    input.marked = None;
                }
                if !cut.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(cut));
                }
                self.clear_field_error();
                cx.stop_propagation();
                cx.notify();
            }
            "v" if ctrl => {
                if let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) {
                    let text = sanitize_field_text(id, &text);
                    if !text.is_empty() {
                        let input = &mut self.fields[id.idx()].input;
                        input.push_undo();
                        input.marked = None;
                        input.insert(&text);
                    }
                }
                self.clear_field_error();
                cx.stop_propagation();
                cx.notify();
            }
            "z" if ctrl && m.shift => {
                self.fields[id.idx()].input.session_redo();
                cx.stop_propagation();
                cx.notify();
            }
            "z" if ctrl => {
                self.fields[id.idx()].input.session_undo();
                cx.stop_propagation();
                cx.notify();
            }
            "y" if ctrl => {
                self.fields[id.idx()].input.session_redo();
                cx.stop_propagation();
                cx.notify();
            }
            // Other Ctrl/Alt combos stay with the field.
            _ if ctrl || m.alt => {
                cx.stop_propagation();
            }
            // Plain character: NOT inserted here — the platform
            // inserts via replace_text_in_range (IME path), exactly
            // like the canvas editor; inserting key_char too would
            // double every character.
            _ => {}
        }
    }
    pub(crate) fn on_key_down(
        &mut self,
        ev: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.text_edit_key_down(ev, cx) {
            return; // editor consumes keys; tool shortcuts type instead
        }
        if self.active_field.is_some() {
            return; // the focused field handles its own keys
        }
        if !matches!(self.drag, Drag::None | Drag::TextSelect)
            && ev.keystroke.key.as_str() != "escape"
        {
            return; // no intervening edits mid-gesture (Astra P2-08)
        }
        let m = &ev.keystroke.modifiers;
        let ctrl = m.control || m.platform;
        let key = ev.keystroke.key.as_str();
        if m.alt && !ctrl {
            // Figma-style align shortcuts; Alt+G toggles snapping,
            // Alt+Shift+H/V distributes.
            match key {
                "a" => self.align_selection(Align::Left, cx),
                "d" => self.align_selection(Align::Right, cx),
                "w" => self.align_selection(Align::Top, cx),
                "s" => self.align_selection(Align::Bottom, cx),
                "h" if m.shift => self.distribute_selection(Distribute::Horizontal, cx),
                "v" if m.shift => self.distribute_selection(Distribute::Vertical, cx),
                "h" => self.align_selection(Align::CenterX, cx),
                "v" => self.align_selection(Align::CenterY, cx),
                "g" => {
                    self.snap_enabled = !self.snap_enabled;
                    self.guides.clear();
                    self.status =
                        format!("Snapping {}", if self.snap_enabled { "on" } else { "off" });
                    cx.notify();
                }
                _ => {}
            }
            return;
        }
        if ctrl {
            match key {
                "z" => {
                    if m.shift {
                        self.redo(cx);
                    } else {
                        self.undo(cx);
                    }
                }
                "y" => self.redo(cx),
                "s" => self.save(cx),
                // Ctrl+Shift+E = PNG; plain Ctrl+E = SVG. Some
                // layouts report Shift+E as "E".
                "e" | "E" => {
                    if m.shift || key == "E" {
                        self.export_png(cx);
                    } else {
                        self.export_svg(cx);
                    }
                }
                "o" => self.load(cx),
                "a" => {
                    if self.in_master() {
                        let root = self.master_root_id();
                        self.master_selection = self
                            .master_authored_nodes()
                            .iter()
                            .map(|n| n.id)
                            .filter(|id| Some(*id) != root)
                            .collect();
                        self.status =
                            format!("Selected {} master nodes", self.master_selection.len());
                    } else {
                        // Cache descendants are not selectable en
                        // masse (§9 mixed-selection normalization:
                        // their instance represents them). One
                        // traversal skipping cache subtrees
                        // entirely (Sol PR32 P2).
                        self.selection = self.doc.authored_selection_ids();
                        self.status = format!("Selected {} nodes", self.selection.len());
                    }
                    cx.notify();
                }
                "d" => self.duplicate_selection(cx),
                "c" => self.copy_selection(cx),
                "v" => self.paste_clipboard(cx),
                // Shift+] may report as "}" on some layouts.
                "]" | "}" => {
                    if m.shift || key == "}" {
                        self.apply_z_order(ZOrder::BringToFront, cx);
                    } else {
                        self.apply_z_order(ZOrder::BringForward, cx);
                    }
                }
                "[" | "{" => {
                    if m.shift || key == "{" {
                        self.apply_z_order(ZOrder::SendToBack, cx);
                    } else {
                        self.apply_z_order(ZOrder::SendBackward, cx);
                    }
                }
                _ => {}
            }
            return;
        }
        match key {
            "delete" | "backspace" => self.delete_selection(cx),
            "v" => self.set_tool(Tool::Select, cx),
            "f" => self.set_tool(Tool::Frame, cx),
            "r" => self.set_tool(Tool::Rectangle, cx),
            "o" => self.set_tool(Tool::Ellipse, cx),
            "t" => self.set_tool(Tool::Text, cx),
            // GPUI on Linux reports the space key as "space", not " "
            // (gpui_platform_linux platform.rs: Keysym::space => "space").
            // Checking only " " meant Space-drag pan never engaged and the
            // drag moved the frame instead (MVP-2 live test).
            "space" | " " => {
                self.space_held = true;
                cx.notify();
            }
            "escape" => {
                // Cancel an in-flight drag gesture: restore the
                // pre-gesture document, no history entry (RFC §9/§10).
                match std::mem::replace(&mut self.drag, Drag::None) {
                    Drag::Move { snapshot, .. }
                    | Drag::Resize { snapshot, .. }
                    | Drag::Reorder { snapshot, .. }
                    | Drag::MasterMove { snapshot, .. }
                    | Drag::MasterResize { snapshot, .. }
                    | Drag::Create { snapshot, .. } => {
                        self.doc = snapshot;
                        self.guides.clear();
                        self.status = "Drag cancelled".to_string();
                    }
                    Drag::Pan { .. } => {}
                    Drag::Marquee { .. } if self.in_master() => {
                        self.master_selection.clear();
                    }
                    _ if self.in_master() => {
                        // Esc exits one master level (§9.1 exit
                        // affordance); drag/field/text Esc are
                        // handled before this point.
                        self.exit_master(cx);
                        return;
                    }
                    _ => self.selection.clear(),
                }
                cx.notify();
            }
            "up" | "arrowup" => self.nudge(0.0, -1.0, m.shift, cx),
            "down" | "arrowdown" => self.nudge(0.0, 1.0, m.shift, cx),
            "left" | "arrowleft" => self.nudge(-1.0, 0.0, m.shift, cx),
            "right" | "arrowright" => self.nudge(1.0, 0.0, m.shift, cx),
            _ => {}
        }
    }
    pub(crate) fn on_key_up(
        &mut self,
        ev: &KeyUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if (ev.keystroke.key == "space" || ev.keystroke.key == " ") && self.space_held {
            self.space_held = false;
            cx.notify();
        }
    }
}

#[cfg(test)]
mod measure_cache_tests {
    use super::MeasureCacheInner;

    fn key(s: &str) -> (String, u32) {
        (s.to_string(), 16.0f32.to_bits())
    }

    #[test]
    fn fifo_evicts_oldest_not_everything() {
        let mut cache = MeasureCacheInner::new();
        for i in 0..MeasureCacheInner::MAX_ENTRIES + 10 {
            cache.insert(key(&format!("t{i}")), (1.0, 1.0));
        }
        assert_eq!(cache.len(), MeasureCacheInner::MAX_ENTRIES);
        assert!(cache.get(&key("t0")).is_none(), "oldest evicted");
        assert!(cache.get(&key("t9")).is_none());
        assert!(cache.get(&key("t10")).is_some(), "rest retained");
        assert!(cache
            .get(&key(&format!("t{}", MeasureCacheInner::MAX_ENTRIES + 9)))
            .is_some());
    }

    #[test]
    fn byte_pressure_evicts_counting_both_key_copies() {
        let mut cache = MeasureCacheInner::new();
        // 256 KiB keys: each charges 512 KiB (map + FIFO copies),
        // so the 4 MiB budget retains exactly 8.
        for i in 0..16 {
            let text = format!("{i:06}") + &"x".repeat(256 * 1024 - 6);
            cache.insert(key(&text), (1.0, 1.0));
        }
        assert_eq!(cache.len(), 8);
    }

    #[test]
    fn oversized_key_never_cached_and_reinsert_no_double_count() {
        let mut cache = MeasureCacheInner::new();
        let huge = "x".repeat(MeasureCacheInner::MAX_KEY_BYTES / 16 + 1);
        cache.insert(key("keep"), (1.0, 1.0));
        cache.insert(key(&huge), (1.0, 1.0));
        assert_eq!(cache.len(), 1, "oversized key must not flush cache");
        assert!(cache.get(&key("keep")).is_some());
        cache.insert(key("a"), (1.0, 1.0));
        cache.insert(key("a"), (2.0, 2.0));
        assert_eq!(cache.len(), 2, "keep + a; reinsert adds no entry");
        assert_eq!(cache.get(&key("a")), Some((2.0, 2.0)));
    }
}
