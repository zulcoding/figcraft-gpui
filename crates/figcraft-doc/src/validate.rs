//! Load validation + legacy migration (RFC 0001 §8).
use crate::document::MAX_SCHEMA_VERSION;
use crate::{Document, Node, NodeKind, Point, SizeMode};

const COORD: f32 = 1e6;
const OFFSET: f32 = 2e6;
const SIZE_MAX: f32 = 1e6;

fn check(v: f32, lo: f32, hi: f32, what: &str, id: u64) -> Result<(), String> {
    if v.is_finite() && v >= lo && v <= hi {
        Ok(())
    } else {
        Err(format!(
            "node {id}: {what} {v} outside supported domain {lo}..={hi}"
        ))
    }
}

/// Load path: validate, migrate legacy offsets, and for component
/// documents rebuild the expanded cache authoritatively before any
/// consumer observes the document (RFC 0002 §4.2.3/§10.2).
pub fn validate_and_migrate(doc: &mut Document) -> Result<(), String> {
    validate_inner(doc, true)
}

/// Save path: validate without rebuilding (canonicalize already
/// resolved with the caller's measurer).
pub fn validate_only(doc: &mut Document) -> Result<(), String> {
    validate_inner(doc, false)
}

fn validate_inner(doc: &mut Document, rebuild_cache: bool) -> Result<(), String> {
    let version = doc.schema_version;
    if version == 0 || version > MAX_SCHEMA_VERSION {
        return Err(format!(
            "unsupported schema_version {version} (supported: 1..={MAX_SCHEMA_VERSION})"
        ));
    }
    let component_payload = doc.has_components();
    let payload = doc.has_layout_payload() || component_payload;
    if version == 1 && payload {
        return Err(
            "layout/component intent present in schema_version 1 document; refusing to drop it"
                .into(),
        );
    }
    if component_payload {
        // §10.2 component validation + §6.2 caps. Component-free
        // documents below keep exactly the pre-PR29 validation,
        // including legacy text sizes above the component caps.
        let max_id = crate::components::validate_component_document(doc)?;
        doc.next_id = doc.next_id.max(max_id.saturating_add(1));
        doc.schema_version = 2;
        if rebuild_cache {
            // Stale cache is discarded; definitions + overrides are
            // authoritative. Resolve revalidates caps first, so this
            // allocation is bounded by the checked budgets.
            if !doc.resolve() {
                return Err("component expansion failed after validation".into());
            }
        }
        return Ok(());
    }
    // Numeric + structural validation; legacy derives offsets.
    fn walk(
        nodes: &mut [Node],
        parent: Option<(bool, f64, f64)>, // (parent freeform, working origin)
        version: u32,
    ) -> Result<(), String> {
        for n in nodes {
            if !n.children.is_empty() && n.kind != NodeKind::Frame {
                return Err(format!("node {}: children only valid on Frame", n.id));
            }
            if n.layout.is_some() && n.kind != NodeKind::Frame {
                return Err(format!("node {}: layout only valid on Frame", n.id));
            }
            match parent {
                None => {
                    check(n.x, -COORD, COORD, "x", n.id)?;
                    check(n.y, -COORD, COORD, "y", n.id)?;
                    if version == 2 && n.offset.is_some() {
                        return Err(format!("node {}: offset on top-level node", n.id));
                    }
                }
                Some((true, px, py)) => {
                    check(n.x, -OFFSET, OFFSET, "cache x", n.id)?;
                    check(n.y, -OFFSET, OFFSET, "cache y", n.id)?;
                    if version == 1 {
                        // Legacy derivation vs reconstructed parent origin (§5.4).
                        n.offset = Some(Point {
                            x: (f64::from(n.x) - px) as f32,
                            y: (f64::from(n.y) - py) as f32,
                        });
                    } else if n.offset.is_none() {
                        return Err(format!(
                            "node {}: freeform child missing offset in v2 document",
                            n.id
                        ));
                    }
                }
                Some((false, _, _)) => {
                    check(n.x, -OFFSET, OFFSET, "cache x", n.id)?;
                    check(n.y, -OFFSET, OFFSET, "cache y", n.id)?;
                    if version == 2 && n.offset.is_some() {
                        return Err(format!("node {}: offset on managed child", n.id));
                    }
                }
            }
            if let Some(o) = n.offset {
                check(o.x, -OFFSET, OFFSET, "offset.x", n.id)?;
                check(o.y, -OFFSET, OFFSET, "offset.y", n.id)?;
            }
            check(n.w, 1.0, SIZE_MAX, "w", n.id)?;
            check(n.h, 1.0, SIZE_MAX, "h", n.id)?;
            // Same domain as Document::set_font_size, Text nodes
            // only (font_size is meaningless elsewhere; component
            // validator scopes it the same way, and legacy files
            // may carry an unused value on non-Text nodes).
            if n.kind == NodeKind::Text
                && (!n.font_size.is_finite() || n.font_size <= 0.0 || n.font_size > SIZE_MAX)
            {
                return Err(format!(
                    "node {}: font_size {} outside supported domain (0, {SIZE_MAX}]",
                    n.id, n.font_size
                ));
            }
            for axis in [&n.sizing.width, &n.sizing.height] {
                if axis.mode == SizeMode::Fill {
                    check(axis.basis, 1.0, SIZE_MAX, "fill basis", n.id)?;
                } else if axis.basis != 0.0 {
                    return Err(format!("node {}: basis on non-Fill axis", n.id));
                }
            }
            if let Some(l) = n.layout {
                check(l.gap, 0.0, SIZE_MAX, "gap", n.id)?;
                for (v, name) in [
                    (l.padding.left, "padding.left"),
                    (l.padding.right, "padding.right"),
                    (l.padding.top, "padding.top"),
                    (l.padding.bottom, "padding.bottom"),
                ] {
                    check(v, 0.0, SIZE_MAX, name, n.id)?;
                }
            }
            // Working origin for children: reconstructed, unrounded (§5.4/§6).
            let (wx, wy) = match (parent, n.offset) {
                (Some((true, px, py)), Some(o)) => (px + f64::from(o.x), py + f64::from(o.y)),
                _ => (f64::from(n.x), f64::from(n.y)),
            };
            let freeform = n.layout.is_none();
            walk(&mut n.children, Some((freeform, wx, wy)), version)?;
        }
        Ok(())
    }
    walk(&mut doc.nodes, None, version)?;
    // Allocator invariant (Dot PR29 P2), same domain the component
    // validator enforces: ids are unique and in `1..u64::MAX`
    // (`u64::MAX` is only the exhausted `next_id` sentinel), and
    // `next_id` is raised above every existing id so a stale or
    // zero counter can never hand out a duplicate. A document
    // whose largest id is `u64::MAX - 1` loads with
    // `next_id == u64::MAX` and growth edits refuse cleanly.
    {
        let mut ids = std::collections::HashSet::new();
        let mut max_id = 0u64;
        let mut stack: Vec<&Node> = doc.nodes.iter().collect();
        while let Some(node) = stack.pop() {
            if node.id == 0 || node.id == u64::MAX {
                return Err(format!("node id {} outside allocator domain", node.id));
            }
            if !ids.insert(node.id) {
                return Err(format!("duplicate id {}", node.id));
            }
            max_id = max_id.max(node.id);
            stack.extend(node.children.iter());
        }
        doc.next_id = doc.next_id.max(max_id + 1).max(1);
    }
    // Canonical derived version (§8.1).
    doc.schema_version = if doc.has_layout_payload() { 2 } else { 1 };
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::{AutoLayout, Axis, AxisSizing, Document, Insets, NodeKind};

    fn legacy() -> &'static str {
        r#"{"nodes":[{"id":1,"kind":"Frame","name":"F","x":100.0,"y":50.0,"w":400.0,"h":300.0,"fill":{"r":1,"g":2,"b":3,"a":255},"text":"","font_size":16.0,"children":[{"id":2,"kind":"Rectangle","name":"R","x":130.0,"y":90.0,"w":50.0,"h":40.0,"fill":{"r":1,"g":2,"b":3,"a":255},"text":"","font_size":16.0,"children":[]}]}],"next_id":3}"#
    }

    #[test]
    fn legacy_derives_offset_and_resaves_v2() {
        let doc = Document::from_json(legacy()).unwrap();
        assert_eq!(doc.schema_version, 2);
        let o = doc.find(2).unwrap().offset.unwrap();
        assert_eq!((o.x, o.y), (30.0, 40.0));
        let json = doc.to_json().unwrap();
        assert!(json.contains("\"schema_version\": 2"));
        assert_eq!(Document::from_json(&json).unwrap(), doc);
    }

    #[test]
    fn legacy_move_child_save_reopen_preserves() {
        let mut doc = Document::from_json(legacy()).unwrap();
        doc.move_node(2, 25.0, -10.0);
        let back = Document::from_json(&doc.to_json().unwrap()).unwrap();
        let c = back.find(2).unwrap();
        assert_eq!((c.x, c.y), (155.0, 80.0));
        assert_eq!((c.offset.unwrap().x, c.offset.unwrap().y), (55.0, 30.0));
    }

    #[test]
    fn top_level_only_stays_v1_no_new_fields() {
        let mut doc = Document::new();
        doc.create(NodeKind::Rectangle, 0.0, 0.0, 10.0, 10.0);
        let json = doc.to_json().unwrap();
        assert!(!json.contains("schema_version"));
        assert!(!json.contains("layout"));
        assert!(!json.contains("offset"));
        assert_eq!(Document::from_json(&json).unwrap().schema_version, 1);
    }

    #[test]
    fn layout_round_trip() {
        let mut doc = Document::new();
        let f = doc.create(NodeKind::Frame, 0.0, 0.0, 400.0, 300.0);
        let c = doc
            .create_child(f, NodeKind::Rectangle, 16.0, 16.0, 100.0, 50.0)
            .unwrap();
        doc.find_mut(f).unwrap().layout = Some(AutoLayout {
            axis: Axis::Vertical,
            gap: 12.0,
            padding: Insets::uniform(16.0),
            ..Default::default()
        });
        doc.find_mut(c).unwrap().sizing.width = AxisSizing::fill(100.0);
        doc.find_mut(f).unwrap().sizing.height = AxisSizing::hug();
        let json = doc.to_json().unwrap();
        let back = Document::from_json(&json).unwrap();
        assert_eq!(back.schema_version, 2);
        assert_eq!(back.find(f).unwrap().layout.unwrap().gap, 12.0);
        assert_eq!(back.find(c).unwrap().sizing.width.basis, 100.0);
        assert!(back.find(c).unwrap().offset.is_none());
    }

    #[test]
    fn font_size_domain_enforced_on_load_and_save() {
        // Nested Text child (id 2) carries the meaningful font_size.
        let text_legacy = legacy().replace("\"kind\":\"Rectangle\"", "\"kind\":\"Text\"");
        for bad in ["0.0", "-1.0", "1000000.1"] {
            let json = text_legacy.replace(
                "\"id\":2,\"kind\":\"Text\",\"name\":\"R\",\"x\":130.0,\"y\":90.0,\"w\":50.0,\"h\":40.0,\"fill\":{\"r\":1,\"g\":2,\"b\":3,\"a\":255},\"text\":\"\",\"font_size\":16.0",
                &format!("\"id\":2,\"kind\":\"Text\",\"name\":\"R\",\"x\":130.0,\"y\":90.0,\"w\":50.0,\"h\":40.0,\"fill\":{{\"r\":1,\"g\":2,\"b\":3,\"a\":255}},\"text\":\"\",\"font_size\":{bad}"),
            );
            let err = Document::from_json(&json).unwrap_err();
            assert!(err.contains("font_size"), "{bad}: {err}");
        }
        // Boundary accepted, matching set_font_size's (0, 1e6].
        let json = text_legacy.replace(
            "\"text\":\"\",\"font_size\":16.0,\"children\":[]",
            "\"text\":\"\",\"font_size\":1000000.0,\"children\":[]",
        );
        assert!(Document::from_json(&json).is_ok());
        // Save path refuses too: never write a file that cannot reopen.
        let mut doc = Document::from_json(&text_legacy).unwrap();
        doc.find_mut(2).unwrap().font_size = 0.0;
        assert!(doc.to_json().unwrap_err().contains("font_size"));
        // Non-Text font_size is unused: legacy zero still round-trips.
        let json = legacy().replacen("\"font_size\":16.0", "\"font_size\":0.0", 1);
        let doc = Document::from_json(&json).unwrap();
        assert_eq!(Document::from_json(&doc.to_json().unwrap()).unwrap(), doc);
    }

    #[test]
    fn invalid_documents_error() {
        // v1 with payload
        let bad = legacy().replace("\"next_id\":3", "\"next_id\":3,\"schema_version\":1");
        // legacy has no payload fields, so inject layout on frame:
        let bad = bad.replace(
            "\"children\":[{",
            "\"layout\":{\"axis\":\"Horizontal\"},\"children\":[{",
        );
        assert!(Document::from_json(&bad).is_err());
        // future version
        let bad = legacy().replace("\"next_id\":3", "\"next_id\":3,\"schema_version\":99");
        assert!(Document::from_json(&bad).unwrap_err().contains("99"));
        // layout on non-frame (v2)
        let mut doc = Document::new();
        let r = doc.create(NodeKind::Rectangle, 0.0, 0.0, 10.0, 10.0);
        doc.find_mut(r).unwrap().layout = Some(AutoLayout::default());
        doc.schema_version = 2;
        let json = serde_json::to_string(&doc).unwrap();
        assert!(Document::from_json(&json).is_err());
        // out of domain
        let bad = legacy().replace("\"x\":100.0", "\"x\":2000000.0");
        assert!(Document::from_json(&bad).is_err());
        // v2 freeform child missing offset
        let doc = Document::from_json(legacy()).unwrap();
        let mut v: serde_json::Value = serde_json::from_str(&doc.to_json().unwrap()).unwrap();
        v["nodes"][0]["children"][0]
            .as_object_mut()
            .unwrap()
            .remove("offset");
        assert!(Document::from_json(&v.to_string()).is_err());
    }
    #[test]
    fn save_rejects_out_of_domain_offset() {
        let mut doc = Document::from_json(legacy()).unwrap();
        doc.find_mut(1).unwrap().x = 1_000_000.0;
        doc.find_mut(2).unwrap().x = -1_000_001.0;
        assert!(doc.to_json().is_err());
    }

    #[test]
    fn unchanged_save_preserves_small_offset_at_large_origin() {
        let mut doc = Document::new();
        let f = doc.create(NodeKind::Frame, 1_000_000.0, 0.0, 400.0, 300.0);
        let c = doc
            .create_child(f, NodeKind::Rectangle, 1_000_000.0, 10.0, 50.0, 50.0)
            .unwrap();
        doc.find_mut(c).unwrap().offset = Some(crate::Point { x: 0.01, y: 10.0 });
        let back = Document::from_json(&doc.to_json().unwrap()).unwrap();
        assert_eq!(back.find(c).unwrap().offset.unwrap().x, 0.01);
    }
    #[test]
    fn axis_edit_preserves_other_axis_offset() {
        let mut doc = Document::new();
        let f = doc.create(NodeKind::Frame, 1_000_000.0, 0.0, 400.0, 300.0);
        let c = doc
            .create_child(f, NodeKind::Rectangle, 1_000_000.0, 10.0, 50.0, 50.0)
            .unwrap();
        doc.find_mut(c).unwrap().offset = Some(crate::Point { x: 0.01, y: 10.0 });
        doc.move_node(c, 0.0, 1.0);
        let back = Document::from_json(&doc.to_json().unwrap()).unwrap();
        let o = back.find(c).unwrap().offset.unwrap();
        assert_eq!((o.x, o.y), (0.01, 11.0));
    }
}
