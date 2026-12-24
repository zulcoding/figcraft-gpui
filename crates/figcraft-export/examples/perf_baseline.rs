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

use figcraft_doc::{
    snap_move, Align, AutoLayout, Axis, AxisSizing, ComponentDef, Document, History, Insets,
    InstanceRef, LayoutSizing, Node, NodeKind, Override, OverrideSegment, OverrideValue, Rect,
    Variant,
};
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

/// Direct node construction (Document::create_child rescans for a
/// default name, O(n^2) fixture building at 10k).
fn node(id: u64, kind: NodeKind, w: f32, h: f32) -> Node {
    Node::new(id, kind, format!("N{id}"), 0.0, 0.0, w, h)
}

fn auto_frame(id: u64, axis: Axis, children: Vec<Node>) -> Node {
    let mut frame = node(id, NodeKind::Frame, 800.0, 600.0);
    frame.layout = Some(AutoLayout {
        axis,
        gap: 8.0,
        padding: Insets::uniform(16.0),
        ..Default::default()
    });
    frame.children = children;
    frame
}

/// One flat auto frame with `target - 1` children: rect/ellipse/
/// hug-text mix, every 10th child Fill-width (RFC §11 flat row).
fn flat_layout_fixture(target: usize) -> Document {
    let mut children = Vec::with_capacity(target - 1);
    for i in 0..target - 1 {
        let id = (i + 2) as u64;
        let mut child = match i % 3 {
            0 => node(id, NodeKind::Rectangle, 50.0, 40.0),
            1 => node(id, NodeKind::Ellipse, 50.0, 40.0),
            _ => {
                let mut t = node(id, NodeKind::Text, 50.0, 40.0);
                t.text = format!("Label {i}");
                t.sizing = LayoutSizing {
                    width: AxisSizing::hug(),
                    height: AxisSizing::hug(),
                };
                t
            }
        };
        if i % 10 == 9 {
            child.sizing.width = AxisSizing::fill(50.0);
        }
        children.push(child);
    }
    let mut doc = Document::new();
    doc.next_id = (target + 1) as u64;
    doc.nodes = vec![auto_frame(1, Axis::Horizontal, children)];
    doc.relayout();
    doc
}

/// Nested auto frames, mixed axes, `depth` levels; leaves pad the
/// deepest level until `target` nodes exist (RFC §11 nested row).
fn nested_layout_fixture(target: usize, depth: usize) -> Document {
    let leaves = target.saturating_sub(depth).max(1);
    let mut children: Vec<Node> = (0..leaves)
        .map(|i| node((depth + i + 1) as u64, NodeKind::Rectangle, 40.0, 30.0))
        .collect();
    for level in (1..=depth).rev() {
        let axis = if level % 2 == 0 {
            Axis::Vertical
        } else {
            Axis::Horizontal
        };
        children = vec![auto_frame(level as u64, axis, children)];
    }
    let mut doc = Document::new();
    doc.next_id = (target + 1) as u64;
    doc.nodes = children;
    doc.relayout();
    doc
}

fn bench_relayout(label: &str, doc: &Document, note: &str) {
    let mut work = doc.clone();
    let nodes = work.node_count();
    let iters = if nodes >= 10_000 { 20 } else { 100 };
    let (p50, p95) = bench(15, iters, || {
        work.relayout();
        let last = work.nodes[0].children.last().unwrap();
        black_box((last.x, last.y, last.w, last.h));
    });
    row(label, nodes, p50, p95, note);
}

fn layout_benches() {
    for &target in &[100usize, 1_000, 10_000] {
        bench_relayout(
            "relayout flat auto",
            &flat_layout_fixture(target),
            "1 frame, hug/fill mix",
        );
    }
    for &(target, depth) in &[(1_000usize, 8usize), (10_000, 8), (10_000, 32)] {
        bench_relayout(
            "relayout nested auto",
            &nested_layout_fixture(target, depth),
            &format!("depth {depth}, mixed axes"),
        );
    }
    // Mixed: half freeform grid + half flat auto (10k total).
    let mut mixed = fixture(5_000);
    let mut auto = flat_layout_fixture(5_000);
    fn offset_ids(nodes: &mut [Node], by: u64) {
        for n in nodes {
            n.id += by;
            offset_ids(&mut n.children, by);
        }
    }
    offset_ids(&mut auto.nodes, 10_000);
    mixed.nodes.extend(auto.nodes);
    mixed.next_id = 20_000;
    bench_relayout("relayout mixed", &mixed, "5k freeform + 5k auto");

    // Gap change on flat auto = set intent + full relayout.
    for &target in &[1_000usize, 10_000] {
        let mut work = flat_layout_fixture(target);
        let nodes = work.node_count();
        // Untimed witness: a wider gap must move child 1.
        let before = work.nodes[0].children[1].x;
        let wider = AutoLayout {
            gap: 12.0,
            ..work.nodes[0].layout.unwrap()
        };
        assert!(work.set_auto_layout(1, wider));
        work.relayout();
        assert!(work.nodes[0].children[1].x > before);
        let mut gap = 12.0f32;
        let (p50, p95) = bench(15, 20, || {
            gap = if gap == 8.0 { 12.0 } else { 8.0 };
            let layout = AutoLayout {
                gap,
                ..work.nodes[0].layout.unwrap()
            };
            black_box(work.set_auto_layout(1, layout));
            work.relayout();
        });
        row("gap change + relayout", nodes, p50, p95, "flat auto");
    }

    // Single-child resize in a 10k doc: full-relayout invalidation.
    let mut work = flat_layout_fixture(10_000);
    // Untimed witness: resizing child 0 must move child 1.
    let before = work.nodes[0].children[1].x;
    work.nodes[0].children[0].w = 64.0;
    work.relayout();
    assert!(work.nodes[0].children[1].x > before);
    work.nodes[0].children[0].w = 50.0;
    work.relayout();
    let mut w = 50.0f32;
    let (p50, p95) = bench(15, 20, || {
        w = if w == 50.0 { 64.0 } else { 50.0 };
        work.nodes[0].children[0].w = w;
        work.relayout();
        black_box(work.nodes[0].children[1].x);
    });
    row(
        "child resize + relayout",
        work.node_count(),
        p50,
        p95,
        "1 child in 10k flat auto",
    );

    // Hug text: 1k hug text children, measurer cost included.
    let children: Vec<Node> = (0..1_000)
        .map(|i| {
            let mut t = node((i + 2) as u64, NodeKind::Text, 50.0, 20.0);
            t.text = format!("Hug label number {i}");
            t.sizing = LayoutSizing {
                width: AxisSizing::hug(),
                height: AxisSizing::hug(),
            };
            t
        })
        .collect();
    let mut hug = Document::new();
    hug.next_id = 1_002;
    hug.nodes = vec![auto_frame(1, Axis::Vertical, children)];
    bench_relayout("relayout hug text", &hug, "1k hug text, approx measurer");

    // Save/load + history on a 10k layout document.
    let doc = flat_layout_fixture(10_000);
    let json = doc.to_json().expect("serialize layout fixture");
    let (p50, p95) = bench(15, 20, || {
        black_box(Document::from_json(black_box(&json)).expect("parse"));
    });
    row(
        "json load layout",
        doc.node_count(),
        p50,
        p95,
        &format!("{} KiB json", json.len() / 1024),
    );
    let (p50, p95) = bench(15, 20, || {
        let mut h = History::new();
        h.commit(black_box(&doc));
        black_box(h.retained_bytes());
    });
    // Retention after 100 commits under the PR25 byte cap.
    // Single-snapshot size from the retained clone, not the source.
    let mut hist = History::new();
    hist.commit(&doc);
    let one_snap = hist.retained_bytes();
    for _ in 1..100 {
        hist.commit(&doc);
    }
    row(
        "history commit layout",
        doc.node_count(),
        p50,
        p95,
        &format!(
            "1 snap ~{:.2} MiB est; 100 commits retain {} entries / {:.1} MiB est (cap {} MiB)",
            one_snap as f64 / 1048576.0,
            hist.undo_depth(),
            hist.retained_bytes() as f64 / 1048576.0,
            History::MAX_RETAINED_BYTES / 1048576,
        ),
    );
}

// ---------------------------------------------------------------------------
// Component resolve/history benches (RFC 0002 §12, PR35)
// ---------------------------------------------------------------------------

fn master_node(id: u64, kind: NodeKind, key: u64, w: f32, h: f32) -> Node {
    let mut n = Node::new(id, kind, format!("M{id}"), 0.0, 0.0, w, h);
    n.key = key;
    n
}

/// One component whose master has `master_nodes` authored nodes
/// (auto root + rect/text children, last child a Hug label),
/// instantiated `instances` times. Optional per-instance text
/// override on the label.
fn component_fixture(instances: usize, master_nodes: usize, overrides: bool) -> Document {
    let mut children = Vec::new();
    for i in 0..master_nodes - 1 {
        let id = 102 + i as u64;
        let key = 2 + i as u64;
        if i + 2 == master_nodes {
            let mut label = master_node(id, NodeKind::Text, key, 60.0, 20.0);
            label.text = "Label".into();
            label.sizing = LayoutSizing {
                width: AxisSizing::hug(),
                height: AxisSizing::hug(),
            };
            children.push(label);
        } else {
            children.push(master_node(id, NodeKind::Rectangle, key, 16.0, 16.0));
        }
    }
    let mut root = master_node(101, NodeKind::Frame, 1, 200.0, 40.0);
    root.layout = Some(AutoLayout {
        axis: Axis::Horizontal,
        gap: 4.0,
        padding: Insets::uniform(8.0),
        ..Default::default()
    });
    root.sizing = LayoutSizing {
        width: AxisSizing::hug(),
        height: AxisSizing::hug(),
    };
    root.children = children;
    let label_key = master_nodes as u64;
    let mut doc = Document::new();
    doc.schema_version = 2;
    doc.components = vec![ComponentDef {
        id: 100,
        name: "Bench".into(),
        axes: Vec::new(),
        variants: vec![Variant {
            id: 90,
            props: Vec::new(),
            root,
        }],
        default_variant: 90,
        next_key: label_key + 1,
    }];
    for i in 0..instances {
        let mut inst = Node::new(
            1000 + i as u64,
            NodeKind::Frame,
            format!("Instance {i}"),
            (i % 50) as f32 * 220.0,
            (i / 50) as f32 * 60.0,
            200.0,
            40.0,
        );
        inst.sizing = LayoutSizing {
            width: AxisSizing::hug(),
            height: AxisSizing::hug(),
        };
        inst.instance = Some(InstanceRef {
            component: 100,
            variant: 90,
            overrides: if overrides {
                vec![Override {
                    path: vec![OverrideSegment {
                        key: label_key,
                        component: 100,
                    }],
                    value: OverrideValue::Text(format!("Override {i}")),
                }]
            } else {
                Vec::new()
            },
        });
        doc.nodes.push(inst);
    }
    doc.next_id = 1000 + instances as u64;
    assert!(doc.resolve(), "component fixture must resolve within caps");
    doc
}

/// Chain of `depth` components, each nesting the next; one canvas
/// instance of the outermost.
fn nested_component_fixture(depth: usize) -> Document {
    let mut doc = Document::new();
    doc.schema_version = 2;
    for level in 0..depth {
        let comp = 100 + level as u64 * 10;
        let variant = comp + 1;
        let mut root = master_node(comp + 2, NodeKind::Frame, 1, 120.0, 40.0);
        root.layout = Some(AutoLayout {
            axis: Axis::Horizontal,
            gap: 4.0,
            padding: Insets::uniform(8.0),
            ..Default::default()
        });
        root.sizing = LayoutSizing {
            width: AxisSizing::hug(),
            height: AxisSizing::hug(),
        };
        if level + 1 < depth {
            let mut nested = master_node(comp + 3, NodeKind::Frame, 2, 100.0, 24.0);
            nested.sizing = LayoutSizing {
                width: AxisSizing::hug(),
                height: AxisSizing::hug(),
            };
            nested.instance = Some(InstanceRef {
                component: comp + 10,
                variant: comp + 11,
                overrides: Vec::new(),
            });
            root.children = vec![nested];
        } else {
            let mut label = master_node(comp + 3, NodeKind::Text, 2, 60.0, 20.0);
            label.text = "Leaf".into();
            label.sizing = LayoutSizing {
                width: AxisSizing::hug(),
                height: AxisSizing::hug(),
            };
            root.children = vec![label];
        }
        doc.components.push(ComponentDef {
            id: comp,
            name: format!("Level {level}"),
            axes: Vec::new(),
            variants: vec![Variant {
                id: variant,
                props: Vec::new(),
                root,
            }],
            default_variant: variant,
            next_key: 3,
        });
    }
    let mut inst = Node::new(1, NodeKind::Frame, "Outer".into(), 0.0, 0.0, 120.0, 40.0);
    inst.sizing = LayoutSizing {
        width: AxisSizing::hug(),
        height: AxisSizing::hug(),
    };
    inst.instance = Some(InstanceRef {
        component: 100,
        variant: 101,
        overrides: Vec::new(),
    });
    doc.nodes = vec![inst];
    doc.next_id = 1000;
    assert!(doc.resolve(), "nested fixture must resolve");
    doc
}

fn bench_resolve(label: &str, doc: &Document, note: &str) {
    let mut work = doc.clone();
    let nodes = work.node_count();
    let iters = if nodes >= 10_000 { 20 } else { 100 };
    let (p50, p95) = bench(15, iters, || {
        black_box(work.resolve());
        black_box(work.nodes[0].w);
    });
    row(label, nodes, p50, p95, note);
}

fn bench_history(label: &str, doc: &Document, note: &str) {
    let (p50, p95) = bench(15, 20, || {
        let mut h = History::new();
        h.commit(black_box(doc));
        black_box(h.retained_bytes());
    });
    let mut hist = History::new();
    hist.commit(doc);
    let one_snap = hist.retained_bytes();
    for _ in 1..100 {
        hist.commit(doc);
    }
    row(
        label,
        doc.node_count(),
        p50,
        p95,
        &format!(
            "{note}; 1 snap ~{:.2} MiB est; 100 commits retain {} entries / {:.1} MiB est (cap {} MiB)",
            one_snap as f64 / 1048576.0,
            hist.undo_depth(),
            hist.retained_bytes() as f64 / 1048576.0,
            History::MAX_RETAINED_BYTES / 1048576,
        ),
    );
}

fn component_benches() {
    let wide = component_fixture(100, 100, false);
    bench_resolve(
        "resolve components",
        &wide,
        "100 instances x 100-node master",
    );
    let many = component_fixture(10_000, 5, false);
    bench_resolve("resolve components", &many, "10k instances x 5-node master");
    bench_resolve(
        "resolve nested",
        &nested_component_fixture(8),
        "depth 8 chain",
    );
    let overridden = component_fixture(100, 100, true);
    bench_resolve(
        "resolve components overrides",
        &overridden,
        "100 instances x 100-node master, 1 text override each",
    );
    // Hug text-override remeasure: alternate the override text so
    // every resolve remeasures instead of hitting idempotent cache.
    let mut hug = component_fixture(100, 5, true);
    let nodes = hug.node_count();
    let mut flip = false;
    let (p50, p95) = bench(15, 20, || {
        flip = !flip;
        for node in &mut hug.nodes {
            if let Some(inst) = &mut node.instance {
                inst.overrides[0].value = OverrideValue::Text(
                    if flip {
                        "Short"
                    } else {
                        "A much longer override label"
                    }
                    .into(),
                );
            }
        }
        black_box(hug.resolve());
        black_box(hug.nodes[0].w);
    });
    row(
        "resolve hug text override",
        nodes,
        p50,
        p95,
        "100 hug instances, override text alternates",
    );
    bench_history("history commit components", &wide, "100 x 100-node master");
    bench_history("history commit components", &many, "10k x 5-node master");
    // Definition-heavy / canvas-light: 100 definitions of 100
    // authored nodes, one instance (§12 eviction check).
    let mut heavy = component_fixture(1, 100, false);
    for d in 1..100u64 {
        let mut def = heavy.components[0].clone();
        def.id = 100 + d * 1000;
        def.name = format!("Bench {d}");
        def.variants[0].id = def.id + 500;
        def.default_variant = def.id + 500;
        fn reid(node: &mut Node, base: u64) {
            node.id += base;
            for child in &mut node.children {
                reid(child, base);
            }
        }
        reid(&mut def.variants[0].root, d * 1000);
        heavy.components.push(def);
    }
    heavy.next_id = 200_000;
    assert!(heavy.resolve(), "definition-heavy fixture must resolve");
    bench_history(
        "history commit definitions",
        &heavy,
        "100 definitions x 100 nodes, 1 instance",
    );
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
        // Fontdb cached per process since PR16; cost is render size.
        let png_iters = if target >= 10_000 { 1 } else { 5 };
        let png_samples = if target >= 10_000 { 5 } else { 7 };
        let (p50, p95) = bench(png_samples, png_iters, || {
            black_box(export_png(black_box(&doc), PngOptions::new(1.0)).expect("png"));
        });
        row("png export 1x", nodes, p50, p95, "fontdb cached (PR16)");
    }
    layout_benches();
    component_benches();
    println!();
    println!(
        "Method: release build, warm-up, per-call us from timed batches; p50/p95 over batch means."
    );
}
