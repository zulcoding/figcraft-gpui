# Task record — figcraft-gpui-mvp2-001 (MVP-2 hardening)

- **Task ID:** figcraft-gpui-mvp2-001
- **Date:** 2026-12-12
- **Brief:** Fix known gaps + live-test untested interactions, locally only.
  No InstaBox sync in this task. Rizky approved "Start MVP-2 hardening
  (fix gaps + live-test)".
- **Scope trim (Gemini Neon review, 76/100, relayed by Main):** PNG export
  pulled OUT of MVP-2 (zero-new-feature bug fixing + verification only, no
  new crate); no main.rs split mid-hardening (split into
  main/state/canvas/panels/io happens immediately after hardening passes,
  before next feature). Both applied — see PNG note below.
- **Worker:** direct work by task assistant, no Pi worker, no nested
  delegation.
- **Backups before editing:** `backup-mvp2/` (main.rs, figcraft-app
  Cargo.toml as `Cargo.toml`, figcraft-doc lib.rs/svg.rs/document.rs,
  README.md, Cargo.lock).
- **Status:** COMPLETE. All acceptance items pass; evidence below.

## Changes per file

- `crates/figcraft-doc/src/geom.rs` (new): pure rect geometry —
  `normalize_rect`, `intersect_rect`, `clamp_point_to_rect`,
  `clipped_child_rect`, `combine_clip` — with 5 unit tests (clipping,
  nested-frame clip, clamped create-drag commit).
- `crates/figcraft-doc/src/lib.rs`: export geom module/functions.
- `crates/figcraft-doc/src/svg.rs`: frame children wrapped in
  `<clipPath id="clip-{id}">` + `<g clip-path=...>` so SVG export clips
  like the canvas. Existing duplicate-children test updated for the extra
  clip rect; new test `svg_export_clips_frame_children`.
- `crates/figcraft-doc/src/document.rs`: test changes above only.
- `crates/figcraft-app/src/main.rs`:
  - Frame clipping: paint items collected depth-first carrying inherited
    ancestor-frame clip (`collect_paint_items`); shapes painted under
    `window.with_content_mask(Some(ContentMask { bounds }))` (GPUI v0.3.0
    public API, verified in pinned checkout `window.rs`). Text overlays
    clipped via overflow-hidden wrapper (`collect_text_overlays`).
    Selection outlines/handles intentionally unclipped. Fully
    clipped-out children paint nothing.
  - Create/marquee drag commit outside canvas: `on_mouse_up_out`
    (Left + Middle) wired to `canvas_mouse_up`, which now uses the actual
    release position clamped to the canvas rect in world coords
    (`clamp_point_to_rect`). Limit: GPUI v0.3.0 has no
    `on_mouse_move_out`, so the drag preview does not track outside the
    canvas, but the commit position is exact/clamped.
  - Bug fix (found live): double-click rename in Layers activated the
    Name field on mouse-down but focus was lost, so typing/Backspace/
    Return had no effect. Now activates on completed click with
    `ev.click_count() == 2` in `on_click`.
  - Bug fix (found live): Ctrl+wheel zoom direction inverted (wheel-up
    zoomed OUT to 26% after 3 notches). GPUI Linux/X11 wheel-up reports
    positive delta y (+3 lines/notch). Factor sign flipped; line factor
    0.15 -> 0.05 (~16%/notch, 3 notches = 157%). Plain-scroll pan sign
    flipped to match document scrolling.
  - Bug fix (found live): Space-drag pan never engaged — app checked key
    `" "`, GPUI Linux reports `"space"`
    (gpui_platform_linux `Keysym::space => "space"`). Drag moved the
    frame instead of panning. Both `"space"` and `" "` now accepted on
    key down/up.
- `README.md`: clipping + outside-canvas commit documented; clipping
  removed from out-of-scope; PNG deferred note; layout updated.
- No changes: GPUI pin (v0.3.0 / 531fd5df), `Cargo.toml`/`Cargo.lock`
  (byte-identical to backup after PNG revert — verified with `diff`),
  upstream-figcraft/ untouched.

## PNG export — deferred (scope trim)

PNG was initially implemented (resvg direct dependency, Ctrl+Shift+E,
toolbar button) and compiled, then **reverted cleanly** per Gemini scope
trim before any live PNG verification: code, toolbar/keyboard wiring,
Cargo.toml and Cargo.lock restored (`grep -rn png/resvg crates/` clean;
resvg remains only as a pre-existing GPUI transitive entry in
Cargo.lock). Recommendation for a separate spike: SVG -> resvg +
tiny-skia -> PNG in a separate `figcraft-export` crate. Note resvg
0.49.0/usvg/tiny-skia/png/flate2 are already in Cargo.lock as GPUI
transitive dependencies, and the SVG now carries frame clipPaths, so
that spike starts from a good place. No PNG claim is made for MVP-2.

## GPUI headless test harness — investigated, not kept

`#[gpui::test]` / `TestAppContext` exist in pinned v0.3.0
(`crates/gpui/examples/testing.rs`). Two headless tests (paint-item clip
collection; delete + zoom logic) were written and **passed**, but they
require the gpui `test-support` feature via dev-dependencies, which
pulled many extra dev crates into Cargo.lock (criterion etc.). That
conflicts with zero-new-crate hardening, so the harness tests and
dev-dependency were reverted and Cargo.lock restored. Interaction
evidence below is Xvfb + xdotool + screenshots/pixel/JSON checks instead.
Revisit the harness after the main.rs split.

## Verification evidence

Tools: Xvfb :99 1280x800x24, xdotool, ImageMagick `import`, Python PIL
pixel checks, saved-JSON state checks (Ctrl+S -> document.craft.json in
/tmp/mvp2-test). App alive after 7s, app log 0 bytes, each run.
Screenshots in `screenshots-mvp2/` (14 PNGs listed below).

Cargo (final, after all fixes):
- `cargo check --workspace` exit 0
- `cargo test --workspace` exit 0 — figcraft-doc **19 passed**
  (13 before + 5 geom + 1 SVG clip), figcraft-app 0 tests
- `cargo build --workspace` exit 0

Live tests (all PASS after fixes; initial failures were real bugs above
plus two test-script errors — marquee starting inside the frame moved it,
and Load test overwrote the save file before loading):

| Test | Evidence |
|---|---|
| Frame clipping | Rect dragged to spill past frame right edge; pixel inside frame (990,258)=(59,130,246) blue, outside frame (1011,258)=(30,30,30) not blue. `01-frame-clipping.png` |
| Create-drag mouse-up outside canvas | Rect tool drag (700,650)->release (1150,720) over Properties panel committed Rectangle 2 at (434.0,582.0,318.0,70.0), x clamped to canvas edge. `02-create-outside-canvas.png` |
| Frame create drag | Frame 2 created (34.0,582.0,200.0,80.0) in saved JSON. `03-frame-create.png` |
| Text create drag | Text 2 created (284.0,582.0,200.0,40.0). `04-text-create.png` |
| Marquee select | Drag from empty canvas over all nodes: Properties "4 nodes selected", status "Selected 4 nodes". `05-marquee-select.png` |
| Delete key | Ellipse selected + Delete: 0 ellipses in saved JSON, centre pixel no longer orange. `06-delete-key.png` |
| Double-click rename | Layers double-click -> Name field -> "Renamed Rect" -> Return: saved JSON name updated, Layers/status show it. `07a-rename-field-active.png`, `07-double-click-rename.png` |
| Ctrl+wheel zoom | 3 wheel-up notches: 100% -> **157%**, blue-rect pixels 28000 -> 68766. `08a-before-zoom.png`, `08-ctrl-wheel-zoom.png` |
| Space-drag pan | Space+drag (+100,+50): blue bbox (406,188)-(605,327) -> (506,238)-(705,377), exact shift, frame position unchanged. `09a-before-space-pan.png`, `09-space-drag-pan.png` |
| Load round-trip | Save (4 nodes) -> Delete rect (unsaved) -> Ctrl+O -> Save: 4 nodes back, names [Ellipse 1, Frame 1, Rectangle 1, Text 1]. `10-load-roundtrip.png` |

Also `00-initial.png` (starter document render).

## Still NOT done

- PNG export (deferred spike, above).
- main.rs split (next step after hardening, before next feature).
- InstaBox sync of MVP-2 to muse-box / figcraft-box (Main to ask Rizky).
- Snapshot restore still untested in both InstaBox workspaces.
- Text editing on-canvas / IME, auto-layout, components, vector/pen,
  prototyping, multiplayer, .fig import — still out of scope.
- Drag preview does not track outside canvas (no on_mouse_move_out in
  GPUI v0.3.0); commit on release is clamped and correct.
- No performance claims; nothing benchmarked.
