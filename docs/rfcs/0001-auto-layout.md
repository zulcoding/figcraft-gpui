# RFC 0001 — Auto-layout v1

- **Status:** Proposed (PR19, docs only — no production code in this PR)
- **Baseline:** `main` @ `c18d14b` (Milestone B complete, Astra overall 88/100)
- **Milestone:** C — Layout Foundation (target 90–91/100)
- **Decision needed from Rizky:** approve the v1 scope in §3 and the
  defaults in §14 before PR20 starts implementation.

This RFC exists so the layout *document semantics* are decided before any
button, panel, or rendering code locks them in. Every behavior that PR20–PR27
will implement is specified here; anything not specified here is out of
scope for v1 (§3.2), not an invitation to improvise it in a UI PR.

## 1. Problem

Today every node stores a world-absolute rect (`x/y/w/h` in
`crates/figcraft-doc/src/node.rs`), frames hold `children: Vec<Node>`, and
all placement is manual: drag, resize handles, align/distribute, snapping
(PR14). There is no way to say "these children flow left-to-right with 12pt
gaps and 16pt padding, and the frame hugs them" — the single most valuable
capability for maintainable design work, and the largest UX gap Astra's
overall review #3 identified.

Auto-layout touches serialization, undo, selection, snapping, hit-testing,
rendering, export, and the properties panel. Getting the model wrong is
far more expensive to fix after files in the wild depend on it, so the
model comes first (this RFC), implementation second (PR20+).

## 2. Current model facts this RFC builds on

Verified against `c18d14b`, not assumed:

- `Node { id, kind, name, x, y, w, h, fill, text, font_size, children }`;
  kinds are `Frame | Rectangle | Ellipse | Text`. Only frames have
  meaningful children. Coordinates are world-absolute points (`f32`);
  frame children move with their frame via subtree translation.
- `children` order is z-order: later siblings paint and hit-test on top.
- `Document { nodes, next_id }`, serialized as pretty JSON
  (`.craft.json`) with serde. There is **no schema version field today**.
  `examples/welcome.craft.json` is the shipped legacy fixture and already
  has a load/round-trip test.
- Undo is whole-document snapshots (`History`, max 100 entries); the app
  commits the pre-mutation document once per user action. PR15 measured a
  ~364 MiB serialized-size proxy for 100 snapshots of a 10k-node document.
- `figcraft-doc` is pure Rust (serde only, no GPUI). Canvas, hit-testing,
  align/snap, SVG export, and PNG export (via SVG) all read `x/y/w/h`
  directly. Text is single-line (Enter commits the editor); there is no
  text wrapping. Canvas text is shaped by GPUI; export text is rendered
  by resvg with system fonts — two different text stacks.
- Frame clipping already exists in canvas, hit-testing, and SVG export:
  children spilling outside an ancestor frame are clipped and not hit.

## 3. Scope

### 3.1 In scope for v1

- A **frame** may opt in to auto-layout: horizontal or vertical flow of its
  direct children.
- `gap` (uniform, main axis), `padding` (per-side insets).
- Main-axis alignment: `Start | Center | End | SpaceBetween`.
- Cross-axis alignment: `Start | Center | End`.
- Per-node, per-axis sizing: `Fixed | Hug | Fill` (semantics in §5.3).
- Nested auto-layout (auto frame inside auto frame, mixed axes).
- Layout-aware resize, child reorder by drag, reparent in/out.
- Properties UI for all of the above, reusing the PR17 `TextInput`.
- Undo/redo, serialization compatibility, export consistency, benchmarks.

### 3.2 Explicit non-goals for v1

- Wrap layout, grid layout, responsive breakpoints.
- Full CSS Flexbox compatibility (no flex-grow weights, no flex-shrink,
  no min/max constraints, no baseline alignment, no `align-self`).
- Absolute-positioned ("ignore auto-layout") children inside an auto
  frame. Workaround in v1: nest a freeform frame. Revisit after v1.
- Text wrapping / multi-line text measurement.
- Components, variants, constraints/pinning for freeform frames.
- Hidden/locked nodes (the model has no such fields yet; when they are
  added, hidden children must be excluded from layout — noted here so
  that future RFC cannot silently break this one).
- Multiplayer/CRDT considerations.

## 4. Core decision: intent vs. resolved geometry

Three categories of state, kept strictly separate:

| Category | Examples | Persisted | Source of truth |
|---|---|---|---|
| Document intent | axis, gap, padding, alignment, sizing modes, child order, fixed sizes, freeform rects | Yes | **Yes — the only one** |
| Resolved geometry | computed position/size of managed children and hug containers | As cache only (§4.2) | No — always derivable |
| Editor transient state | hover, insertion preview, drag ghost, guides | No | No |

**Principle: one source of truth for layout intent. Resolved geometry is
a deterministic function of intent and is never edited directly.**

### 4.1 Options considered

**A. Materialized cache (chosen).** After every mutation, a pure
`Document::relayout()` recomputes resolved geometry and writes it back
into the existing `x/y/w/h` fields of managed nodes. All current
consumers (canvas, hit-test, selection, snap targets, align, SVG/PNG
export, properties) keep reading `x/y/w/h` and automatically agree with
each other. Intent lives in new fields (§5); for a managed node, `x/y`
(and `w/h` when sizing is Hug/Fill) are cache, not intent.

**B. Separate resolved map.** `resolve(doc) -> HashMap<Id, Rect>` computed
per frame; every consumer refactored to read the map instead of node
fields. Purer, but it rewrites canvas/hit-test/snap/align/export/
properties in one step, and during the transition any consumer still
reading `x/y/w/h` silently diverges — exactly the two-sources-of-truth
failure this RFC must avoid.

**C. Parent-relative coordinates.** Migrating all coordinates to
parent-relative space is a bigger breaking change than auto-layout needs
and would invalidate hit-testing, clipping, align, and export math that
currently work. Rejected.

### 4.2 Rules that keep option A honest

1. `relayout()` is pure, deterministic, and total: same intent + same
   text measurer (§7) ⇒ same resolved geometry, on every run.
2. Every mutating `Document` operation that can affect layout ends by
   relayouting, or the app layer relayouts immediately after the
   operation and before paint. No code path may paint, hit-test, export,
   or save a document whose managed geometry is stale. PR22 adds a
   debug-build assertion (relayout is idempotent: running it again
   changes nothing) to catch bypasses in tests.
3. On load, managed `x/y/w/h` from the file are treated as a cache hint
   and overwritten by relayout before first paint. A hand-edited or stale
   cache in a file can therefore never corrupt layout.
4. Direct geometry edits (drag, resize handles, properties x/y/w/h,
   align, nudge) never write a managed node's cache fields as intent;
   they are translated into intent changes or rejected per the behavior
   matrix (§9).
5. Because the cache is serialized in the existing fields, a pre-PR20
   binary opening a layout document shows the correct static geometry
   (graceful degradation) — but see §8.3: it will drop layout intent if
   it re-saves. Forward compatibility is explicitly not promised.

## 5. Data model (PR20 implements exactly this)

New types in `figcraft-doc` (pure, no GPUI types):

```rust
pub enum Axis { Horizontal, Vertical }
pub enum MainAlign { Start, Center, End, SpaceBetween }
pub enum CrossAlign { Start, Center, End }
pub enum SizeMode { Fixed, Hug, Fill }

pub struct Insets { pub left: f32, pub right: f32, pub top: f32, pub bottom: f32 }

pub struct AutoLayout {
    pub axis: Axis,
    pub gap: f32,            // >= 0, finite
    pub padding: Insets,     // each >= 0, finite
    pub main_align: MainAlign,
    pub cross_align: CrossAlign,
}

pub struct LayoutSizing {
    pub width: SizeMode,     // default Fixed
    pub height: SizeMode,    // default Fixed
}
```

`Node` gains two fields, both serde-defaulted so legacy files parse
unchanged:

```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
pub layout: Option<AutoLayout>,        // Some only on Frame; None = freeform
#[serde(default, skip_serializing_if = "LayoutSizing::is_default")]
pub sizing: LayoutSizing,              // Fixed/Fixed unless set
```

`Document` gains a schema version (§8):

```rust
#[serde(default = "legacy_schema_version")]  // absent = 1
pub schema_version: u32,
```

### 5.1 Invariants

- `layout: Some(..)` is only valid on `NodeKind::Frame`. Load validation
  rejects it on other kinds with a clear error (§8.2) rather than
  silently ignoring intent.
- Freeform remains first-class: `layout: None` frames and top-level nodes
  behave exactly as today. Auto-layout is opt-in per frame.
- Node ids are stable across enable/disable/reorder/relayout.
- **Child order is `children` Vec order, which is also z-order.** There
  is no second ordering list. Reordering a managed child therefore also
  changes its z-order among siblings; this is accepted for v1 (children
  of an auto frame rarely overlap by construction) and documented in the
  UI copy if it ever surprises. Layers panel order and layout order can
  never disagree because they are the same list.
- A node is **managed** iff its parent frame has `layout: Some(..)`.
  Managed-ness is derived from the parent, never stored on the child.

### 5.2 What `x/y/w/h` mean, per node

| Node situation | `x/y` | `w/h` |
|---|---|---|
| Top-level, or child of freeform frame | Intent (authoritative) | Intent if sizing Fixed; cache if Hug (text, or auto frame) |
| Managed child | Cache (resolved) | Intent per-axis if Fixed; cache per-axis if Hug/Fill |
| Auto frame that is itself managed | Cache | As managed child |
| Auto frame, free/top-level | Intent | Intent if Fixed; cache if Hug |

`Fill` outside a managed context (top-level, freeform parent) has no
container to fill: it behaves as `Fixed` at its current size, and the
intent is preserved so reparenting into an auto frame activates it.
Likewise `Hug` on a Rectangle/Ellipse (no intrinsic content) behaves as
`Fixed`; the properties UI only offers Hug for auto frames and text.

### 5.3 Sizing semantics

- **Fixed:** the stored `w`/`h` on that axis is the intent. Minimum 1pt,
  as today.
- **Hug:** size on that axis is derived from content: for an auto frame,
  padding + children extent on that axis; for text, measured intrinsic
  size (§7). `Hug` on a **freeform** frame is not supported in v1 and
  behaves as `Fixed`: with world-absolute child coordinates a freeform
  hug would have to either move the frame's authoritative `x/y` or clip
  children outside it, and neither is acceptable silently. Enabling
  auto-layout is the v1 way to get a content-sized frame.
- **Fill:** size on that axis is allocated by the parent auto-layout
  (§6). Equal share among Fill siblings on that axis; no weights in v1.

## 6. Layout algorithm (PR21 implements exactly this)

Deterministic two-phase layout, recursive over the tree. No iteration to
fixpoint, no constraint solver, no dependence on hash-map order.

```text
relayout(doc, measurer):
  for each top-level node: layout_node(node, available = None)

layout_node(node, available):        # returns resolved size
  Phase A — measure (bottom-up):
    intrinsic size per axis from sizing mode:
      Fixed -> stored size
      Hug   -> content extent (children measured first, recursively)
      Fill  -> intrinsic fallback (see §6.2) for measuring purposes
    text intrinsic comes from the injected measurer (§7)
  Phase B — arrange (top-down), only if node is an auto frame:
    inner main size  = resolved main size - main padding (clamped >= 0)
    fixed/intrinsic children take their measured main size
    remaining = inner - sum(fixed/intrinsic) - gap * (n - 1)
    each Fill child gets max(1.0, remaining / fill_count) on main axis
    cross axis: Fill child gets inner cross size (max 1.0);
                others keep measured size, offset by cross_align
    main positions from main_align; SpaceBetween distributes any
    positive remaining as extra inter-child space on top of gap
    recurse into child frames with their resolved rect as available
  write resolved x/y/w/h cache for managed children / hug sizes
```

### 6.1 Edge cases (all defined, all unit-tested in PR21)

| Case | Behavior |
|---|---|
| Empty auto frame, Fixed | Keeps fixed size; nothing to arrange |
| Empty auto frame, Hug | Size = padding sum per axis, min 1pt |
| Single child | No gap applied; `SpaceBetween` behaves as `Start` |
| `SpaceBetween` with Fill children | Fill children consume positive remaining space first; main alignment then operates on post-Fill remaining space, which is 0, so `SpaceBetween` adds nothing beyond `gap` when any Fill child expanded |
| Multiple Fill children | Equal split of remaining main space |
| Remaining space <= 0 | Fill children get 1pt main size; overflow, no shrink of fixed children (no flex-shrink in v1) |
| Children larger than container | Overflow in flow direction; existing frame clipping applies visually and in hit-testing |
| Padding larger than fixed size | Inner size clamps to 0; children start at padding offset and overflow/clip |
| `Center`/`End` with overflow | Formula still applied: content may start before the padding edge (center overflows both sides). No special-casing |
| Fractional sizes | `f32` throughout, no integer rounding; positions may be fractional exactly as freeform geometry already is |
| Nested mixed axes | Recursion handles it; a hug parent measures an auto child by the child's own layout rules |
| Deep nesting | Recursion depth = tree depth; PR21 tests depth >= 32; stack safety for pathological depth is a PR25 benchmark item, not a v1 solver concern |

### 6.2 Hug/Fill dependency (the cycle case)

```text
Parent width: Hug
└── Child width: Fill
```

The parent needs the child's size; the child needs the parent's. V1
resolves this by **deterministic intrinsic fallback, without rewriting
intent**: when measuring a hug container, a Fill child contributes its
intrinsic size (text measured, frame content extent, leaf current size).
Since a hug container by construction has no spare main-axis space, a
main-axis Fill child is then arranged at exactly that intrinsic size.
On the **cross axis** of a hug-cross container, a Fill child contributes
its intrinsic size during measurement, then stretches to the container's
resolved inner cross size (matching the tallest/widest sibling) — that
is the expected fill behavior, not a contradiction of the fallback. A
leaf's intrinsic fallback size is its last materialized `w/h`; there is
no separate hidden saved-size field. If the parent later becomes Fixed
(or is itself given more space as a Fill child of *its* parent), the
same child intent starts filling for real — no mode was destroyed.

There is no relayout loop: measure is one bottom-up pass, arrange is one
top-down pass, and the fallback makes every size well-defined in the
measure pass.

## 7. Text measurement boundary

Hug text needs an intrinsic size, but `figcraft-doc` must stay pure and
font-free. Therefore:

```rust
pub trait TextMeasurer {
    /// Intrinsic single-line size of `text` at `font_size`.
    fn measure(&self, text: &str, font_size: f32) -> (f32, f32);
}
```

- The app injects a GPUI-backed measurer (shaped line width, font line
  height) — the same shaping the editor already uses for cursor
  hit-testing (PR13), so hug size matches what the user sees.
- Tests and headless use inject a deterministic fake (fixed per-char
  advance). Layout correctness tests never depend on real fonts.
- `figcraft-doc` ships a documented approximate default measurer
  (advance estimate from `font_size`) used only when no measurer is
  injected; it is labeled approximate wherever exposed.
- Export does **not** re-layout: PNG/SVG export reads materialized
  resolved geometry (§4), so canvas and export cannot diverge even
  though resvg's font stack differs from GPUI's. This is a deliberate
  consequence of option A.
- Hug text size is therefore font-dependent across machines, like every
  design tool. The serialized cache (§4.2 rule 3) gives the opening
  machine the author's geometry until its first relayout with local
  fonts.
- During inline text editing, the container does not resize live;
  relayout happens once on commit (one undo, §10). The editor overlay
  uses the pre-edit resolved rect.

## 8. Serialization & compatibility (PR20)

### 8.1 Legacy documents

- Files without `layout`/`sizing`/`schema_version` (everything written
  up to `c18d14b`, including `examples/welcome.craft.json`) load
  unchanged: every frame freeform, every sizing Fixed/Fixed,
  `schema_version = 1`. No destructive migration; re-saving a legacy
  document that never uses layout produces no layout fields
  (`skip_serializing_if` above).
- `schema_version` written is `2` iff the document contains any
  `layout: Some(..)` or non-default `sizing`; otherwise `1`. This keeps
  layout-free files readable by old binaries forever.

### 8.2 Validation on load

Clear load errors (no silent intent loss) for: `layout` on a non-frame,
non-finite or negative `gap`/padding, unknown enum values (serde already
errors), and `schema_version` outside `1..=MAX_SUPPORTED` — including
`0` — (error names the version found and the version supported). UI input validation
clamps gap/padding to finite `>= 0` before intent is written, reusing
PR17 field validation patterns.

### 8.3 Forward compatibility

Explicitly **not** promised: a pre-PR20 binary ignores unknown fields,
shows correct static geometry from the cache, but drops layout intent if
it re-saves. `schema_version: 2` exists so current and future binaries
can detect and error clearly; it cannot retroactively protect old
binaries. This limitation goes in RELEASE.md known limitations when
PR20 lands.

### 8.4 Round-trip

Save → load → relayout must reproduce identical intent and identical
resolved geometry (with the same measurer). PR20 adds fixtures: legacy
welcome file, nested auto-layout document, invalid-layout documents.

## 9. Interaction behavior matrix (PR23/PR24 implement exactly this)

| Interaction | Behavior |
|---|---|
| Enable auto-layout on frame | Children keep order (= z-order) and sizes (sizing Fixed/Fixed); container Fixed at current size; defaults axis Horizontal, gap 0, padding 0, align Start/Start; children rearrange immediately; one undo |
| Disable auto-layout | Resolved rects materialize as authoritative freeform geometry (visual position unchanged); `layout = None`; children sizing reset to Fixed/Fixed; the frame's own Hug axes reset to Fixed at resolved size (freeform Hug is unsupported, §5.3), while a Fill axis is preserved if the frame is itself managed by an outer auto frame; one undo |
| Create/draw shape or text inside auto frame | New node appended at end of flow with Fixed/Fixed at drawn size, relayout immediately; one undo |
| Multi-selection drag containing managed children | Rejected as a whole with a status message, matching align/distribute; v1 reorder drag is single-child only |
| Change axis/gap/padding/align | Intent change + relayout; one undo per committed field edit |
| Resize Fixed auto container | Container size intent changes; Fill children reallocate; one undo per gesture |
| Resize Hug container (handle drag) | That axis converts Hug → Fixed at the dragged size; other axis unchanged; one undo |
| Resize managed Fill/Hug child | That axis converts to Fixed at the dragged size; other axis unchanged; one undo |
| Resize managed Fixed child | Size intent changes; siblings reflow; one undo |
| Drag managed child within parent | Reorder: insertion index from pointer position vs. sibling main-axis midpoints, insertion indicator shown, dragged child follows pointer as ghost; drop commits order change, one undo; Esc cancels with no history entry |
| Drag managed child out of parent | Past parent bounds, drop reparents to the frame under the pointer (or top level), preserving visual rect; sizing reset Fixed/Fixed if the new parent is freeform; one undo |
| Drag free node into auto frame | Insert at index from pointer position; sizing Fixed/Fixed at current size; one undo |
| Drag auto container itself | Moves as a whole (subtree translation, as today); if managed, dragging reorders it among siblings instead |
| Align/distribute selection containing a managed child | Rejected as a whole with a status message (no partial application to the free subset) |
| Arrow-key nudge managed child | No-op with status message (position is layout-owned) |
| Snapping | Managed children are never snap-moved; the container snaps as a whole; resolved rects of managed nodes remain valid snap *targets* for free nodes |
| Properties x/y of managed child | Read-only resolved values (disabled fields) |
| Properties w/h | Editable only when that axis is Fixed; otherwise the sizing-mode selector is the control |
| Duplicate managed child | Clone inserted immediately after source, copying sizing and (for frames) layout intent deep; fresh ids; one undo |
| Copy/paste into auto frame | Pasted at end of flow, intent copied deep; paste into freeform preserves visual rect as today |
| Delete managed child | Siblings reflow in the same transaction; one undo |
| Text commit inside auto frame | Relayout once on commit; container hug size updates; one undo total for the edit |
| Layers panel reorder (z-order buttons) on managed child | Same list as layout order (§5.1): z-order change is a flow reorder; both update together; one undo |

Smart guides must never suggest a position the layout engine will
immediately override: guides apply to free nodes and containers, not to
managed children.

## 10. Undo/redo & history

- **One user action = one undo entry.** Relayout is an internal
  consequence and never commits history per affected child. This matches
  the existing snapshot-once pattern in `state.rs`.
- Snapshots store intent + cache together (whole `Document` clone, as
  today); undo restores both, and relayout idempotence (§4.2) guarantees
  the restored cache matches restored intent.
- History memory: layout fields add a small constant per node; the
  dominant term remains whole-document snapshots (~364 MiB proxy at
  10k nodes / 100 entries, PR15). V1 does not rewrite history
  speculatively. PR25 re-measures with layout documents and only then
  evaluates delta history / structural sharing / snapshot budget, based
  on evidence.

## 11. Performance requirements (PR25 measures; targets set here)

Workloads to add to the existing perf baseline (`BENCHMARKS.md`,
`perf_baseline` example, manual `perf` label / dispatch — normal PRs are
not slowed):

| Scenario | Sizes | What it proves |
|---|---|---|
| Flat auto frame, relayout | 100 / 1k / 10k children | Near-linear arrange cost |
| Nested auto frames (mixed axes) | 1k / 10k nodes, depth 8/32 | No recursive amplification |
| Mixed freeform + auto document | 10k nodes | Relayout cost when most of the doc is freeform |
| Single child resize in 10k doc | — | Invalidation scope of full relayout |
| Gap/padding change | 1k / 10k | Recompute cost of the common edit |
| Hug text change | 1k text nodes | Measurer cost, cache need |
| Save/load layout document | 10k nodes | Serialization overhead vs. PR15 baseline |
| History commit, layout document | 10k nodes | Snapshot memory proxy vs. ~364 MiB baseline |

Design targets (proposed, not measured claims): relayout cost grows
near-linearly in processed nodes; v1 does full-document relayout per
mutation and only adds incremental invalidation if PR25 numbers show a
material problem. Regression gate once baselined: p95 within 2× of the
recorded baseline on the same workflow, or an explicit explanation in
the PR. Microbenchmarks are never presented as FPS/frame-time claims.

## 12. Dependency decision

Implement the solver in `figcraft-doc` with **no new dependency** for v1.
The v1 rule set (single-axis flow, gap, padding, three sizing modes) is
small, and owning it keeps the pure crate serde-only and the semantics
exactly as specified here. A general layout library (e.g. a flexbox/grid
engine) was considered and deferred: it brings a much larger style model
than v1 needs, a mapping layer that can diverge from this RFC, and
dependency-governance cost under the PR18 `cargo-deny` policy. Revisit
only if wrap/grid enters scope, with a dependency review per PR18 rules.
This is a scope decision, not a claim that libraries are worse in
general; no library was benchmarked for this RFC.

## 13. PR20–PR27 plan (Milestone C)

Each PR: Gemini pre-push review with inline diff, push, exact-head CI
green (default + wayland-only + package + clean-distro + supply-chain),
Astra High final review, merge when gate ≥90 is met. No Rust builds on
the VM; CI is the build evidence. Publish remains Rizky's decision only.

| PR | Scope | Acceptance gate |
|---|---|---|
| PR19 | This RFC (docs only) | Architecture approval; Rizky approves v1 scope (§14) |
| PR20 | Layout model & serialization (§5, §8); no UI, no solver behavior change | Legacy fixture loads unchanged; layout round-trip; invalid intent errors clearly; freeform behavior identical |
| PR21 | Pure layout engine (§6, §7 trait + fake measurer) | Deterministic unit tests with explicit expected geometry for every §6.1 case; no non-finite geometry from valid intent |
| PR22 | Resolved-geometry integration: relayout wiring, canvas/hit-test/selection/snap/export consistency, GPUI measurer | Canvas and PNG/SVG export agree on nested fixtures; visual evidence from CI artifact; freeform regression tests green |
| PR23 | Properties UI: enable/disable, axis, gap, padding, align, sizing selectors (PR17 `TextInput` reuse) | Single undo per edit; save/reopen/undo consistent; visual evidence |
| PR24 | Resize/reorder/reparent interactions per §9 (split into sub-PRs if scope demands) | Deterministic interaction scenarios; cancel-gesture safety; nested visual evidence |
| PR25 | Performance & history hardening (§11 workloads) | Before/after evidence with method; invalidation strategy documented from numbers |
| PR26 | Real IME verification (IBus/Fcitx5, canvas + properties), interaction regression scenarios, evidence refresh | Manual evidence or explicit `unverified` status — unit tests do not substitute |
| PR27 | Milestone C stabilization: fixtures, export verification, known limitations, release notes draft | Astra overall review #4; publish still Rizky's call |

## 14. Decisions for Rizky

Defaults below are already baked into the sections above so PR20 is not
blocked on answers; Rizky approving this RFC approves them, and any
single one can be flipped before PR20 without redesigning the rest.

| # | Decision | RFC default |
|---|---|---|
| D1 | V1 scope (§3) | Horizontal/vertical, gap, padding, Fixed/Hug/Fill, nested; no wrap/grid/absolute children |
| D2 | Geometry ownership (§4) | Materialized cache in `x/y/w/h`, intent in new fields; export never re-layouts |
| D3 | Hug/Fill cycle (§6.2) | Intrinsic fallback, intent preserved (no mode rewriting) |
| D4 | Child order = z-order (§5.1) | One list; reorder changes both |
| D5 | Forward compatibility (§8.3) | Not promised; legacy-read guaranteed, `schema_version` for clear errors |
| D6 | Solver dependency (§12) | Own pure implementation, no new dependency in v1 |

## 15. Approval checklist

- [x] Data model specified (§5)
- [x] Source-of-truth rules specified (§4)
- [x] Hug/Fill cycle behavior specified (§6.2)
- [x] Nested layout algorithm specified (§6)
- [x] Resize/interaction matrix specified (§9)
- [x] Undo transaction semantics specified (§10)
- [x] Serialization compatibility specified (§8)
- [x] Text measurement boundary specified (§7)
- [x] Performance workloads specified (§11)
- [x] Dependency decision recorded (§12)
- [x] Explicit non-goals listed (§3.2)
- [ ] Rizky approves v1 scope and §14 defaults
