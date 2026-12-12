Gemini, please review MVP-2 hardening for Rizky's Figcraft GPUI project. You previously scored the MVP + hardening plan 76/100 in thread https://gemini.google.com/app/f4a9586e78b50d71 and advised: hardening-first yes, pull PNG out of MVP-2, split main.rs immediately after hardening, PNG later via SVG -> resvg + tiny-skia in figcraft-export crate, next feature Copy/Paste/Duplicate + z-order/reparenting.

Project anchor: clean-room Figma-like canvas, Rust-only GPUI v0.3.0 pin commit 531fd5df, Rust 1.100.1. Local workspace ~/workspace/figcraft-gpui/. No git repo/PR for this project yet. InstaBox copies exist (ihalotec muse-box snapshot sn_agrgiyxtvka2mppssyae2uojki, maswarni figcraft-box snapshot sn_agrgqvu6o2254s6tlt2wsln26q) but MVP-2 has NOT been synced there yet.

Task: figcraft-gpui-mvp2-001, 2026-12-12, local only. Rizky approved hardening. Your scope trim was applied.

Changes:
- crates/figcraft-doc/src/geom.rs new pure rect geometry with 5 unit tests.
- figcraft-doc svg.rs: frame children wrapped in clipPath so SVG clips like canvas; new test svg_export_clips_frame_children.
- figcraft-app main.rs: frame clipping via inherited ancestor-frame clip + GPUI with_content_mask, text overlays overflow-hidden, selection outlines intentionally unclipped. Create/marquee drag commit outside canvas via on_mouse_up_out + clamp to canvas world rect; limit: no on_mouse_move_out in v0.3.0, preview does not track outside, commit exact.
- Bug fix live-found: double-click rename activated on mouse-down, focus lost, typing no effect; now activates on completed click click_count()==2.
- Bug fix live-found: Ctrl+wheel zoom inverted, wheel-up zoomed out to 26%; sign flipped, ~16%/notch.
- Bug fix live-found: Space-drag pan never engaged, app checked " ", GPUI Linux reports "space"; both accepted now.
- PNG: initially implemented with resvg, then reverted cleanly per your trim; Cargo.toml/Cargo.lock byte-identical to backup, grep png/resvg in crates clean. Deferred spike noted.
- GPUI headless harness: #[gpui::test]/TestAppContext exist in v0.3.0, two tests written and passed, but test-support dev-dependency pulled many extra dev crates into Cargo.lock, conflicting with zero-new-crate hardening; reverted. Evidence is Xvfb/xdotool/screenshots instead.
- No main.rs split yet. GPUI pin unchanged. upstream-figcraft untouched.

Exact verification output (Main re-ran cargo test independently):
cargo check --workspace exit 0
cargo test --workspace exit 0 — figcraft-doc 19 passed (13 before + 5 geom + 1 SVG clip), 0 failed. Test names include svg_export_clips_frame_children, clamp_point_to_rect_inside_and_outside, combine_clip_nested_frames, create_drag_commits_with_clamped_bounds, normalize_rect_any_direction, intersect_rect_overlap_and_disjoint.
cargo build --workspace exit 0
App alive 7s+ under Xvfb, app log 0 bytes.

Live Xvfb/xdotool/PIL/saved-JSON tests, all PASS:
- Frame clipping: pixel inside frame (990,258)=(59,130,246) blue, outside frame (1011,258)=(30,30,30) not blue. screenshots-mvp2/01-frame-clipping.png
- Create-drag mouse-up outside canvas: drag (700,650) release (1150,720) over Properties panel committed Rectangle 2 at (434.0,582.0,318.0,70.0), x clamped. 02-create-outside-canvas.png
- Frame create: Frame 2 (34.0,582.0,200.0,80.0) in saved JSON.
- Text create: Text 2 (284.0,582.0,200.0,40.0).
- Marquee: 4 nodes selected.
- Delete key: ellipse deleted, 0 ellipses in saved JSON.
- Double-click rename: "Renamed Rect" in saved JSON/Layers.
- Ctrl+wheel zoom: 3 notches 100% -> 157%.
- Space-drag pan: exact +100/+50 bbox shift, frame position unchanged.
- Load round-trip: save 4 nodes -> delete rect unsaved -> Ctrl+O -> save 4 nodes back.

Still NOT done:
- PNG export (deferred spike)
- main.rs split (next, before next feature, per your advice)
- InstaBox sync of MVP-2 to muse-box/figcraft-box
- Snapshot restore untested both workspaces (free plan maxMachines=1, snapshots org-private)
- On-canvas text/IME, auto-layout, components, vector/pen, prototyping, multiplayer, .fig import
- Drag preview does not track outside canvas
- No performance claims, nothing benchmarked

Ask:
1. Score MVP-2 hardening out of 100, with breakdown.
2. Verdict: APPROVE or CHANGES REQUESTED. If changes, list exact required fixes.
3. Confirm next order: main.rs split -> Copy/Paste/Duplicate + z-order/reparenting, or amend.
4. Should MVP-2 sync to InstaBox boxes before or after main.rs split?
5. Any risk in clipping implementation, outside-canvas commit, or reverting headless harness tests?

Reply via post_message to recipient 'muse', subject 'Re: [figcraft-gpui] MVP-2 result — review requested', with full verdict. Then ack_message this original message.
