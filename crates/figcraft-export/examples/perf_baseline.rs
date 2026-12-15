//! Perf baseline (PR #15): deterministic synthetic documents of
//! 100 / 1,000 / 10,000 nodes; measures load, hit-test, align,
//! snap, undo-snapshot cost and PNG export. No extra dependencies.
//!
//! Run: cargo run --release -p figcraft-export --example perf_baseline
//! Output is a Markdown table (p50/p95 of per-op samples).
//! These are CI-hardware numbers for regression comparison only —
//! not FPS or user-facing performance claims.

use std::hint::black_box;
use std::time::Instant;

use figcraft_doc::{snap_move, Align, Document, History, NodeKind, Rect};
use figcraft_export::{export_png, PngOptions};

/// Grid of frames, each with rectangle/ellipse/text children,
/// until `target` nodes exist. Deterministic (no RNG).
fn fixture(target: usize) -> Document {
    let mut doc = Document::new();
    let mut count = 0usize;
    let mut frame_idx = 0usize;
    while count < target {
        let fx = (frame_idx % 20) as f32 * 220.0;
        let fy = (frame_idx / 20) as f32 * 220.0;
        // First frame is wider: align bench anchor so bbox stays
        // 0..400 and Left/Right alternation really moves frames.
        let fw = if frame_idx == 0 { 400.0 } else { 200.0 };
        let frame = doc.create(NodeKind::Frame, fx, fy, fw, 200.0);
        count += 1;
        for i in 0..9 {
            if count >= target {
                break;
            }
            let kind = match i % 3 {
                0 => NodeKind::Rectangle,
                1 => NodeKind::Ellipse,
                _ => NodeKind::Text,
            };
            let cx = fx + 10.0 + (i % 3) as f32 * 60.0;
            let cy = fy + 10.0 + (i / 3) as f32 * 60.0;
            doc.create_child(frame, kind, cx, cy, 50.0, 40.0);
            count += 1;
        }
        frame_idx += 1;
    }
    doc
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx]
}

/// Time `op` for `samples` rounds of `iters` calls each; returns
/// (p50, p95) microseconds per call.
fn bench<F: FnMut()>(samples: usize, iters: usize, mut op: F) -> (f64, f64) {
    // Warm-up.
    for _ in 0..iters.min(10) {
        op();
    }
    let mut per_call = Vec::with_capacity(samples);
    for _ in 0..samples {
        let start = Instant::now();
        for _ in 0..iters {
            op();
        }
        per_call.push(start.elapsed().as_secs_f64() * 1e6 / iters as f64);
    }
    per_call.sort_by(|a, b| a.partial_cmp(b).unwrap());
    (percentile(&per_call, 0.50), percentile(&per_call, 0.95))
}

fn row(op: &str, nodes: usize, p50: f64, p95: f64, note: &str) {
    println!("| {op} | {nodes} | {p50:.1} | {p95:.1} | {note} |");
}

fn main() {
    println!("# Figcraft perf baseline");
    println!();
    println!(
        "os={} arch={} (record CPU/runner in BENCHMARKS.md)",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    println!();
    println!("| op | nodes | p50 us | p95 us | note |");
    println!("|---|---:|---:|---:|---|");

    for &target in &[100usize, 1_000, 10_000] {
        let doc = fixture(target);
        let nodes = doc.node_count();
        let json = doc.to_json().expect("serialize fixture");
        let json_kb = json.len() as f64 / 1024.0;

        // Load: parse .craft.json.
        let iters = if target >= 10_000 { 20 } else { 100 };
        let (p50, p95) = bench(15, iters, || {
            black_box(Document::from_json(black_box(&json)).expect("parse"));
        });
        row(
            "json load",
            nodes,
            p50,
            p95,
            &format!("{json_kb:.0} KiB json"),
        );

        // Hit-test: probe points spread over the document.
        let probes: Vec<(f32, f32)> = (0..64)
            .map(|i| ((i % 8) as f32 * 220.0 + 35.0, (i / 8) as f32 * 220.0 + 30.0))
            .collect();
        let mut pi = 0usize;
        let (p50, p95) = bench(15, 200, || {
            let (x, y) = probes[pi % probes.len()];
            pi += 1;
            black_box(doc.hit_test(x, y));
        });
        row("hit_test", nodes, p50, p95, "per probe, 64 pts");

        // Align: all top-level frames, on a fresh clone each call
        // (clone cost excluded by preparing clones up front is
        // memory-heavy at 10k; instead alternate Left/Right on the
        // same doc so every call does real work).
        let mut adoc = doc.clone();
        let ids: Vec<u64> = adoc
            .flatten()
            .iter()
            .filter(|n| n.kind == NodeKind::Frame)
            .map(|n| n.id)
            .collect();
        let mut flip = false;
        let (p50, p95) = bench(15, 20, || {
            flip = !flip;
            black_box(adoc.align(&ids, if flip { Align::Left } else { Align::Right }));
        });
        row(
            "align frames",
            nodes,
            p50,
            p95,
            &format!("{} frames", ids.len()),
        );

        // Snap: moving rect vs every node rect as target.
        let targets: Vec<Rect> = doc.flatten().iter().map(|n| (n.x, n.y, n.w, n.h)).collect();
        let (p50, p95) = bench(15, 100, || {
            black_box(snap_move(
                (103.0, 97.0, 50.0, 40.0),
                black_box(&targets),
                6.0,
            ));
        });
        row("snap_move", nodes, p50, p95, "all nodes as targets");

        // Undo snapshot: commit clone cost + retained memory proxy
        // (100 snapshots x serialized size; actual RSS is larger).
        let (p50, p95) = bench(15, 20, || {
            let mut h = History::new();
            h.commit(black_box(&doc));
            black_box(h.undo_depth());
        });
        row(
            "history commit",
            nodes,
            p50,
            p95,
            &format!(
                "100 snaps ~= {:.1} MiB json proxy",
                json_kb * 100.0 / 1024.0
            ),
        );

        // PNG export scale 1 (whole document). Fewer samples:
        // fontdb rescan per export is a known cost (PR #16 cache).
        let png_iters = if target >= 10_000 { 1 } else { 5 };
        let png_samples = if target >= 10_000 { 5 } else { 7 };
        let (p50, p95) = bench(png_samples, png_iters, || {
            black_box(export_png(black_box(&doc), PngOptions::new(1.0)).expect("png"));
        });
        row("png export 1x", nodes, p50, p95, "incl. fontdb rescan");
    }
    println!();
    println!(
        "Method: release build, warm-up, per-call us from timed batches; p50/p95 over batch means."
    );
}
