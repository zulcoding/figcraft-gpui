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
