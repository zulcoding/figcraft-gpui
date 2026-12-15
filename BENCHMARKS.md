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

In CI (manual only, does not slow down normal PRs): run the
`Perf baseline` workflow (`.github/workflows/perf.yml`) via
*workflow_dispatch*, or add the `perf` label to a PR.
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

First run: 2026-12-15, GitHub Actions ubuntu-24.04 runner
(Intel Xeon 6975P-C, 15 GiB RAM), commit `23fdafd`, perf workflow
run 49496258942. Microseconds per call, p50/p95.

| op | nodes | p50 us | p95 us | note |
|---|---:|---:|---:|---|
| json load | 100 | 47.9 | 49.4 | 37 KiB json |
| hit_test | 100 | 0.0 | 0.0 | per probe, 64 pts |
| align frames | 100 | 5.7 | 6.8 | 10 frames |
| snap_move | 100 | 0.6 | 0.7 | all nodes as targets |
| history commit | 100 | 3.6 | 4.2 | 100 snaps ~= 3.6 MiB json proxy |
| png export 1x | 100 | 15978.4 | 16167.7 | incl. fontdb rescan |
| json load | 1000 | 482.6 | 488.4 | 370 KiB json |
| hit_test | 1000 | 0.3 | 0.3 | per probe, 64 pts |
| align frames | 1000 | 573.5 | 579.8 | 100 frames |
| snap_move | 1000 | 5.8 | 5.9 | all nodes as targets |
| history commit | 1000 | 33.2 | 34.0 | 100 snaps ~= 36.1 MiB json proxy |
| png export 1x | 1000 | 116538.6 | 117166.1 | incl. fontdb rescan |
| json load | 10000 | 4846.8 | 4871.9 | 3731 KiB json |
| hit_test | 10000 | 3.3 | 3.5 | per probe, 64 pts |
| align frames | 10000 | 58210.1 | 58350.9 | 1000 frames |
| snap_move | 10000 | 57.6 | 57.8 | all nodes as targets |
| history commit | 10000 | 388.6 | 395.5 | 100 snaps ~= 364.4 MiB json proxy |
| png export 1x | 10000 | 1073561.0 | 1077001.6 | incl. fontdb rescan |

Reading: load/hit-test/snap scale linearly and stay sub-ms at 10k
(hit-test 3.3us, snap 58us). Two hotspots stand out:
`align frames` at 10k nodes / 1000 frames is ~58ms — align looks up
each id with a tree walk, so it is O(frames x nodes); fix by
indexing rects once per align call. PNG export is dominated by
render size + fontdb rescan (1k nodes 117ms, 10k 1.07s); fontdb
cache is the planned first step. History commit clone is 0.39ms at
10k but 100 snapshots retain ~364 MiB serialized-size proxy.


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
