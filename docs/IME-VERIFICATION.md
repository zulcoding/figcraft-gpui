# IME verification — status: real IBus/Fcitx5 UNVERIFIED

Honest status (PR #26): IME composition is implemented through
GPUI's `EntityInputHandler` and covered by a **synthetic** test
matrix that calls the handler exactly as a platform IME would
(`crates/figcraft-app/src/interaction_tests.rs`, PR #10/#13/#17/#26:
marked cancel/commit, UTF-16 surrogate ranges, reversed/clamped
selection, inner composition selection, unmark, empty mark,
numeric-field sanitisation, multiline candidate bounds, hug-text
resize on commit = one undo, and focus transitions mid-composition:
Properties Tab / field switch and canvas <-> Properties flush the
preedit exactly once with no marked state leaking into the next
input).

Synthetic tests do **not** prove a real input-method session works.
No real IBus or Fcitx5 smoke test has been run yet; do not claim
CJK IME support beyond "implemented, synthetic-tested" until the
checklist below is executed and recorded with evidence.

## Manual checklist (run on a real Linux desktop, record results)

For each of IBus (e.g. ibus-anthy / ibus-libpinyin) and Fcitx5
(e.g. fcitx5-mozc / fcitx5-chinese-addons), on X11 and on native
Wayland (not XWayland):

- [ ] Canvas: double-click text, compose, candidate window appears
      at the caret (not top-left), preedit underlined.
- [ ] Canvas: commit candidate with Enter/number key; text lands
      exactly once; session stays open until Enter/click-outside.
- [ ] Canvas: Escape during composition cancels preedit only;
      second Escape cancels session; no undo entry either way.
- [ ] Canvas: click elsewhere during composition — preedit kept
      once, cursor moves; no lost/duplicated text.
- [ ] Canvas: hug text in an auto-layout frame resizes on commit,
      not during preedit; one Ctrl+Z reverts text + geometry.
- [ ] Properties Name field: compose + commit, Enter applies,
      one undo; Escape cancels composition, field stays active.
- [ ] Properties numeric field: composition of non-digits is
      rejected without wiping the select-all value.
- [ ] Switch input method mid-session; focus loss/gain does not
      duplicate or drop preedit.
- [ ] Record: distro, compositor, IME + engine versions, binary
      SHA (`--version`), screenshots/video, pass/fail per row.

Until a filled-in copy of this checklist exists in evidence, the
status line at the top stays UNVERIFIED.

## Evidence format + validator (synthetic fixtures are not evidence)

Deterministic synthetic IME event fixtures (composition
start/update, candidate selection, commit, cancel, unmark, focus
loss/gain) replay against the text-input handler in
`crates/figcraft-app/src/ime_evidence.rs` and render canonical
traces headed `source: synthetic-fixture`. They prove handler
behaviour only.

A recorded session is a pair of files in `docs/ime-evidence/`:
`<name>.manifest` (`key: value` lines: format, kind, ime, engine,
engine/ime versions, distro, compositor, display_server
`x11|wayland` — XWayland does not count, binary version +
SHA-256, UTC `started_at`/`ended_at`, trace SHA-256 + event
count, checklist rows, hashed artifacts) and `<name>.trace`
(`event: t_ms=<ms> kind=<composition-start|composition-update|
candidate-select|commit|cancel|unmark|focus-loss|focus-gain> ...`
lines, non-decreasing `t_ms`). Checklist row ids, in checklist
order above: `canvas-candidate-at-caret`, `canvas-commit-once`,
`canvas-escape-cancel`, `canvas-click-elsewhere`,
`canvas-hug-resize`, `properties-name`, `properties-numeric`,
`switch-ime-focus`.

Validate before committing evidence (CI also validates every
committed pair):

    figcraft-gpui --validate-ime-evidence docs/ime-evidence/<name>.manifest docs/ime-evidence/<name>.trace [path/to/tested-binary]

Exit 0 = `REAL-CLAIM STRUCTURALLY VALID` (complete record, every
row `pass`, trace hash/count match, no synthetic marker, artifact
bytes present beside the manifest and hash-matching, binary
hash-matching when given); exit 3 = `SYNTHETIC-ONLY` (well-formed
synthetic record such as `synthetic-example.*`); exit 2 =
rejected, with every problem listed (missing session metadata,
synthetic labelled as real, placeholder/mismatched/missing
artifact or binary hashes, missing or failed checklist rows, bad
timestamps, tampered trace).

A manifest is self-authored data and can never prove its own
provenance: exit 0 is **not** verification and not a release
gate. The status line at the top may change only after an
independent reviewer attests, per IBus and per Fcitx5, that the
recorded session actually happened on the named binary (watching
the session or its unedited recording, checking artifacts against
the checklist rows) — the validator only keeps incomplete or
mislabelled records out.
