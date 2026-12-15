use crate::{Document, NodeKind};

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Export the document as a standalone SVG file.
pub fn to_svg(doc: &Document) -> String {
    let (x, y, w, h) = match doc.content_bounds() {
        Some((min_x, min_y, max_x, max_y)) => {
            // 40pt padding around the content.
            (
                min_x - 40.0,
                min_y - 40.0,
                (max_x - min_x) + 80.0,
                (max_y - min_y) + 80.0,
            )
        }
        None => (0.0, 0.0, 800.0, 600.0),
    };
    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w:.0}\" height=\"{h:.0}\" viewBox=\"{x:.1} {y:.1} {w:.1} {h:.1}\">\n",
    ));
    // Iterate TOP-LEVEL nodes only: write_node recurses into frame
    // children itself, so flatten() here would emit every child twice.
    for node in &doc.nodes {
        write_node(&mut out, node, 1);
    }
    out.push_str("</svg>\n");
    out
}

/// Export only the top-level selection (frame/selection export):
/// exact bbox of the selected roots, no padding, children clipped
/// to their frames as in whole-document export. `None` if no valid id.
pub fn to_svg_selection(doc: &Document, ids: &[u64]) -> Option<String> {
    let roots = doc.top_level_ids(ids);
    let root_set: std::collections::HashSet<u64> = roots.iter().copied().collect();
    let nodes: Vec<&crate::Node> = doc
        .flatten()
        .into_iter()
        .filter(|n| root_set.contains(&n.id))
        .collect();
    if nodes.is_empty() {
        return None;
    }
    let x = nodes.iter().map(|n| n.x).fold(f32::MAX, f32::min);
    let y = nodes.iter().map(|n| n.y).fold(f32::MAX, f32::min);
    let x1 = nodes.iter().map(|n| n.right()).fold(f32::MIN, f32::max);
    let y1 = nodes.iter().map(|n| n.bottom()).fold(f32::MIN, f32::max);
    let (w, h) = ((x1 - x).max(1.0), (y1 - y).max(1.0));
    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str(&format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w:.0}\" height=\"{h:.0}\" viewBox=\"{x:.1} {y:.1} {w:.1} {h:.1}\">\n"));
    for node in nodes {
        write_node(&mut out, node, 1);
    }
    out.push_str("</svg>\n");
    Some(out)
}

fn write_node(out: &mut String, node: &crate::Node, depth: usize) {
    let indent = "  ".repeat(depth);
    let fill = node.fill.to_svg();
    let opacity = node.fill.opacity();
    let opacity_attr = if opacity < 1.0 {
        format!(" fill-opacity=\"{opacity:.3}\"")
    } else {
        String::new()
    };
    match node.kind {
        NodeKind::Frame => {
            out.push_str(&format!(
                "{indent}<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\" fill=\"{fill}\"{opacity_attr} stroke=\"#52525b\" stroke-width=\"1\" />\n",
                node.x, node.y, node.w, node.h
            ));
            // Children are clipped to the frame bounds, matching the
            // canvas rendering (GPUI content mask).
            out.push_str(&format!(
                "{indent}<clipPath id=\"clip-{}\"><rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\" /></clipPath>\n",
                node.id, node.x, node.y, node.w, node.h
            ));
            out.push_str(&format!(
                "{indent}<g clip-path=\"url(#clip-{})\">\n",
                node.id
            ));
            for child in &node.children {
                write_node(out, child, depth + 1);
            }
            out.push_str(&format!("{indent}</g>\n"));
        }
        NodeKind::Rectangle => {
            out.push_str(&format!(
                "{indent}<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\" fill=\"{fill}\"{opacity_attr} />\n",
                node.x, node.y, node.w, node.h
            ));
        }
        NodeKind::Ellipse => {
            out.push_str(&format!(
                "{indent}<ellipse cx=\"{:.1}\" cy=\"{:.1}\" rx=\"{:.1}\" ry=\"{:.1}\" fill=\"{fill}\"{opacity_attr} />\n",
                node.center_x(),
                node.center_y(),
                node.w / 2.0,
                node.h / 2.0
            ));
        }
        NodeKind::Text => {
            out.push_str(&format!(
                "{indent}<text x=\"{:.1}\" y=\"{:.1}\" font-family=\"sans-serif\" font-size=\"{:.1}\" fill=\"{fill}\"{opacity_attr}>{}</text>\n",
                node.x,
                node.y + node.font_size,
                node.font_size,
                escape(&node.text)
            ));
        }
    }
}
