# Task record — figcraft-gpui-split-001 (Git baseline + main.rs split)

- **Date:** 2026-12-12
- **Approval:** Rizky approved "Init Git baseline, then split main.rs",
  then explicitly confirmed continuing after an execution-risk stop, then
  added contribution rules / PR commenting.
- **Gemini order followed:** baseline commit -> split (pure refactor) ->
  (next, not in this task) gpui test-support dev-dep -> duplicate/
  z-order -> PNG crate -> InstaBox sync after split.

## Commits (local only, no push)

| Hash | Message |
|---|---|
| `bee810a` | Baseline: Figcraft GPUI MVP-2 hardening (Gemini APPROVE 92/100) |
| `dd536ae` | Fix: hit-testing respects frame clipping |
| `24595b5` | Refactor: split figcraft-app main.rs into state/canvas/panels/io (no behavior change) |
| `9618159` | Docs: add CONTRIBUTING rules and PR template |

- Baseline: 36 files, `.gitignore` excludes `target/`,
  `upstream-figcraft/`, `backup-mvp2/`, transient document outputs and
  the transfer tarball. Screenshots-mvp2 kept tracked as evidence.
  Local-only git config user.name "Rizky", user.email "rizky@localhost"
  (no global config existed). Secret-pattern grep clean except the word
  "passwordless" in migration docs.
- Remote `origin` = https://github.com/zulcoding/figcraft-gpui.git added
  locally. **No push attempted** (push route set up separately).
  Public repo commenting verified by Main: issues/PR creation allowed
  for all users, commit comments on, no interaction/code-review limits.

## Module map (main.rs 1,829 lines before)

| File | Lines | Contents |
|---|---:|---|
| `src/main.rs` | 165 | bootstrap, window, keymap/render shell, theme constants/helpers |
| `src/state.rs` | 447 | Tool/FieldId/TextField/Drag, CraftApp state, viewport, selection, undo/redo, fields, key handling |
| `src/canvas.rs` | 736 | PaintItem/PaintData, mouse/scroll handlers, paint collection, render_canvas, paint_canvas |
| `src/io.rs` | 47 | doc/svg paths, save/load/export triggers |
| `src/panels/toolbar.rs` | 113 | ActionKind, tool/action buttons, do_action, render_toolbar |
| `src/panels/layers.rs` | 119 | layer_rows, render_layers |
| `src/panels/properties.rs` | 195 | SWATCHES, field/labeled_field, render_properties |
| `src/panels/mod.rs` | 3 | module declarations |

Total app source 1,825 lines. Visibility `pub(crate)`; `impl CraftApp`
blocks live in the module that owns the behavior. No new features, no
PNG, no test-support dev-dep, GPUI pin unchanged (v0.3.0 / 531fd5df),
`Cargo.toml`/`Cargo.lock` unchanged (git diff empty for manifests).
Deviation: theme constants/helpers stay in main.rs (shared by all
modules via `crate::*`) rather than a separate theme module.

`git diff --stat bee810a..24595b5` (baseline to split, incl. hit-test
fix + screenshots-split): 24 files, 1752 insertions, 1694 deletions.

## Follow-up checks (Gemini)

- **Hit-testing vs clipping: was a real bug, fixed** (`dd536ae`).
  `Document::hit_test` walked children regardless of ancestor frame
  bounds. Now it carries an inherited clip rect (combine_clip) and a
  spilled child is not hit outside its frame. Regression test
  `hit_test_respects_frame_clipping` covers inside hit, outside-spill
  miss, and nested frames.
- **Degenerate 0x0 drag: verified safe.** Create/marquee commit only
  when `w >= 4.0 && h >= 4.0`; drag state is replaced with `Drag::None`
  unconditionally on mouse-up. Unit test
  `degenerate_create_drag_is_below_commit_threshold` in geom.rs.

## Verification evidence

Cargo (Rust 1.100.1):
- `cargo check --workspace` exit 0, no warnings in output
- `cargo test --workspace` exit 0 — **21 passed** (19 MVP-2 + hit-test
  clipping + degenerate drag), 0 failed
- `cargo build --workspace` exit 0

Xvfb live suite re-run (fresh app per test, wait-for-render polling,
xdotool + PIL pixel + saved-JSON checks, screenshots in
`screenshots-split/`). All PASS:

| Test | Evidence |
|---|---|
| Initial alive 7s+ | blue pixel (504,258)=(59,130,246), app log 0 bytes |
| Frame clipping | inside (990,258) blue, outside (1011,258)=(30,30,30) |
| Create-drag outside canvas | Rectangle 2 committed (434.0,582.0,318.0,70.0), 5 nodes |
| Frame create | 5 nodes, 2 frames |
| Text create | 5 nodes, 2 text |
| Marquee + Delete | marquee selected all, Delete -> 0 nodes in JSON |
| Double-click rename | "Renamed Rect" in saved JSON |
| Ctrl+wheel zoom | blue pixels 28000 -> 68766 |
| Space-drag pan | blue bbox (406,188)-(605,327) -> (506,238)-(705,377), exact +100/+50 |
| Load round-trip | save 4 -> delete ellipse -> Ctrl+O -> save 4 back |

Note: first suite run had harness timing failures (screenshots before
first render, double-click interval too slow, pan bbox including the
Layers icon). Harness fixed (wait-for-render, 100ms double-click,
canvas-only bbox); app code was not changed for those failures.

## Contribution rules

- `CONTRIBUTING.md`: anyone can issue/PR/comment/review, branch naming,
  one PR per task, verification gate, Rust 1.100.1 + GPUI pin rules,
  PR description requirements, review rules (specific findings,
  APPROVE/CHANGES REQUESTED, AI disclosure), code boundaries,
  clean-room, regression tests, no secrets, commit/issue rules.
- `.github/pull_request_template.md` checklist matching the above.
- `.github/ISSUE_TEMPLATE/bug_report.md` + `feature_request.md`.
- README updated: layout, Contributing section, repo URL.

## Still NOT done

- No push to GitHub (separate zulcoding push route).
- gpui `test-support` dev-dependency re-enable (next step).
- Copy/Paste/Duplicate + z-order/reparenting.
- PNG export crate spike.
- InstaBox sync of MVP-2/split to muse-box / figcraft-box.
- Snapshot restore still untested; on-canvas text/IME, auto-layout,
  components, vector/pen, prototyping, multiplayer, .fig import out of
  scope. No performance claims.
