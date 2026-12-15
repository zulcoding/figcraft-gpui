# Performance baseline

Synthetic-document benchmarks for regression comparison. **These are
not FPS, startup, or user-facing performance claims** — CI runner
hardware varies and the fixtures are generated grids, not real
designs.

## How to run

Locally (release build):

```sh
cargo run --release -p figcraft-export --example perf_baseline
```

In CI (manual only, does not slow down normal PRs): run the `CI`
workflow via *workflow_dispatch*, or add the `perf` label to a PR.
Results land in the job summary and the `perf-baseline-results`
artifact.

## Method

- Fixtures: deterministic grid of frames with rectangle/ellipse/text
  children, 100 / 1,000 / 10,000 nodes (`fixture()` in
  `crates/figcraft-export/examples/perf_baseline.rs`).
- Ops: `.craft.json` load, `hit_test` (64 probe points), align all
  frames, `snap_move` against every node rect, `History::commit`
  snapshot clone, PNG export at 1x (includes the known per-export
  fontdb rescan; caching is planned separately).
- Timing: warm-up, then per-call microseconds from timed batches;
  p50/p95 over batch means. No criterion dependency.

## Results

First CI run recorded in PR #15 (see PR discussion for the exact
run link and runner CPU). Update this section when re-running:
paste the table, runner info, date, and commit.

## Known hotspots / recommendations

- PNG export rescans the system font database on every call
  (fontdb cache planned, export polish PR).
- Undo is whole-document snapshots (max 100): commit cost and
  retained memory scale linearly with document size; the bench
  reports a serialized-size proxy. Revisit only if 10k-node numbers
  hurt real usage.
- `snap_move` scans all target rects per mouse-move; fine at 1k,
  watch the 10k row before adding a spatial index.
- `hit_test` walks the tree; same guidance as snap.
