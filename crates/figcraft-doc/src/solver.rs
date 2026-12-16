//! Pure auto-layout solver (RFC 0001 §6–§7). No UI, no new dependency.
//!
//! Two phases: measure (bottom-up intrinsic contributions) then arrange
//! (top-down resolved geometry). All intermediates are `f64`; working
//! origins are propagated unrounded and saturation to the materialized
//! `f32` cache domain happens only when writing `x/y/w/h` (§6).

use crate::layout::{AutoLayout, Axis, AxisSizing, CrossAlign, MainAlign, SizeMode};
use crate::{Document, Node, NodeKind, Point};

/// Intrinsic single-line text size source (RFC §7). The app injects a
/// GPUI-backed measurer; tests inject a deterministic fake.
/// Implementations must be deterministic for the same text/font_size:
/// the solver's idempotence guarantee depends on it.
pub trait TextMeasurer {
    /// Intrinsic single-line size of `text` at `font_size`, in points.
    /// Output is sanitized by the solver: non-finite becomes 1, each
    /// axis clamps to `1..=1e6`.
    fn measure(&self, text: &str, font_size: f32) -> (f32, f32);
}

impl<F> TextMeasurer for F
where
    F: Fn(&str, f32) -> (f32, f32),
{
    fn measure(&self, text: &str, font_size: f32) -> (f32, f32) {
        self(text, font_size)
    }
}

/// Approximate default measurer, used only when none is injected.
/// Advance estimate `0.6 * font_size` per char, line height
/// `1.2 * font_size`. Labeled approximate: real hug sizes come from the
/// app's shaped-text measurer (PR22).
#[derive(Clone, Copy, Debug, Default)]
pub struct ApproxTextMeasurer;

impl TextMeasurer for ApproxTextMeasurer {
    fn measure(&self, text: &str, font_size: f32) -> (f32, f32) {
        let fs = if font_size.is_finite() && font_size > 0.0 {
            font_size
        } else {
            16.0
        };
        (text.chars().count() as f32 * 0.6 * fs, 1.2 * fs)
    }
}

/// Deterministic fake for tests/headless use: `0.5 * font_size` advance
/// per char, line height `font_size`. Never depends on real fonts.
#[derive(Clone, Copy, Debug, Default)]
pub struct FakeTextMeasurer;

impl TextMeasurer for FakeTextMeasurer {
    fn measure(&self, text: &str, font_size: f32) -> (f32, f32) {
        let fs = if font_size.is_finite() && font_size > 0.0 {
            font_size
        } else {
            16.0
        };
        (text.chars().count() as f32 * 0.5 * fs, fs)
    }
}

const MAX_SIZE: f64 = 1e6;
const MAX_ORIGIN: f64 = 2e6;

fn sanitize_size(v: f32) -> f64 {
    if v.is_finite() {
        f64::from(v).clamp(1.0, MAX_SIZE)
    } else {
        1.0
    }
}
fn sanitize_nonneg(v: f32) -> f64 {
    if v.is_finite() {
        f64::from(v).clamp(0.0, MAX_SIZE)
    } else {
        0.0
    }
}
fn sanitize_measured(v: f32) -> f64 {
    // RFC §6.1: non-finite (incl. NaN) measurer output treated as 1.
    sanitize_size(v)
}
fn finite_or_zero(v: f32) -> f64 {
    if v.is_finite() {
        f64::from(v)
    } else {
        0.0
    }
}
fn materialize_size(v: f64) -> f32 {
    if v.is_finite() {
        v.clamp(1.0, MAX_SIZE) as f32
    } else if v > 0.0 {
        MAX_SIZE as f32
    } else {
        1.0
    }
}
fn materialize_origin(v: f64) -> f32 {
    if v.is_finite() {
        v.clamp(-MAX_ORIGIN, MAX_ORIGIN) as f32
    } else if v > 0.0 {
        MAX_ORIGIN as f32
    } else if v < 0.0 {
        -MAX_ORIGIN as f32
    } else {
        0.0 // NaN cannot arise from valid intent; stay total anyway.
    }
}

fn is_auto_frame(node: &Node) -> bool {
    node.kind == NodeKind::Frame && node.layout.is_some()
}

/// Phase A result: intrinsic contribution plus measured children.
struct Measured {
    intrinsic: (f64, f64),
    children: Vec<Measured>,
}

/// Content extent of an auto frame from measured children (RFC §6).
fn content_extent(node: &Node, children: &[Measured]) -> (f64, f64) {
    let layout = node.layout.expect("auto frame");
    let pad = layout.padding;
    let (pad_w, pad_h) = (
        sanitize_nonneg(pad.left) + sanitize_nonneg(pad.right),
        sanitize_nonneg(pad.top) + sanitize_nonneg(pad.bottom),
    );
    if children.is_empty() {
        // Empty Hug = padding sum per axis, min 1pt (§6.1).
        return (pad_w.max(1.0), pad_h.max(1.0));
    }
    let gap = sanitize_nonneg(layout.gap);
    let gaps = gap * (children.len() - 1) as f64;
    // Fixed evaluation order: children Vec order (§6 determinism).
    let (mut main, mut cross) = (0.0f64, 0.0f64);
    for child in children {
        let (cm, cc) = match layout.axis {
            Axis::Horizontal => (child.intrinsic.0, child.intrinsic.1),
            Axis::Vertical => (child.intrinsic.1, child.intrinsic.0),
        };
        main += cm;
        if cc > cross {
            cross = cc;
        }
    }
    match layout.axis {
        Axis::Horizontal => ((main + gaps + pad_w).max(1.0), (cross + pad_h).max(1.0)),
        Axis::Vertical => ((cross + pad_w).max(1.0), (main + gaps + pad_h).max(1.0)),
    }
}

/// Intrinsic contribution of one axis (RFC §5.3/§6.2).
fn axis_intrinsic(
    node: &Node,
    mode: SizeMode,
    basis: f32,
    stored: f32,
    content: Option<f64>,
    text_measured: Option<f64>,
) -> f64 {
    match mode {
        SizeMode::Fixed => sanitize_size(stored),
        SizeMode::Hug => {
            if is_auto_frame(node) {
                content.expect("auto frame content")
            } else if node.kind == NodeKind::Text {
                text_measured.expect("text measured")
            } else {
                // Unsupported Hug (leaf/freeform frame) behaves as Fixed.
                sanitize_size(stored)
            }
        }
        SizeMode::Fill => {
            if is_auto_frame(node) {
                content.expect("auto frame content")
            } else if node.kind == NodeKind::Text {
                text_measured.expect("text measured")
            } else {
                // Leaf/freeform frame: persisted basis (§6.2), never cache.
                sanitize_size(basis)
            }
        }
    }
}

fn measure(node: &Node, measurer: &dyn TextMeasurer) -> Measured {
    let children: Vec<Measured> = node.children.iter().map(|c| measure(c, measurer)).collect();
    let content = if is_auto_frame(node) {
        Some(content_extent(node, &children))
    } else {
        None
    };
    // Skip shaping when neither axis can consume intrinsic text size
    // (Fixed/Fixed): PR21 Astra P3, avoids GPUI shaping cost in PR22.
    let needs_text = node.kind == NodeKind::Text
        && (node.sizing.width.mode != SizeMode::Fixed
            || node.sizing.height.mode != SizeMode::Fixed);
    let text = if needs_text {
        let (w, h) = measurer.measure(&node.text, node.font_size);
        Some((sanitize_measured(w), sanitize_measured(h)))
    } else {
        None
    };
    let intrinsic = (
        axis_intrinsic(
            node,
            node.sizing.width.mode,
            node.sizing.width.basis,
            node.w,
            content.map(|c| c.0),
            text.map(|t| t.0),
        ),
        axis_intrinsic(
            node,
            node.sizing.height.mode,
            node.sizing.height.basis,
            node.h,
            content.map(|c| c.1),
            text.map(|t| t.1),
        ),
    );
    Measured {
        intrinsic,
        children,
    }
}

/// Intrinsic contribution of a node (measure phase only), for
/// component hug-extent materialization (RFC 0002 §8.2).
pub(crate) fn intrinsic_size(node: &Node, measurer: &dyn TextMeasurer) -> (f64, f64) {
    measure(node, measurer).intrinsic
}

/// Effective resolved size when no parent allocation applies (top-level
/// or freeform child): dormant Fill and unsupported Hug are Fixed at
/// stored size; active Hug (auto frame/text) is intrinsic (§5.2).
fn effective_size(node: &Node, measured: &Measured) -> (f64, f64) {
    let axis = |mode: SizeMode, stored: f32, intrinsic: f64| match mode {
        SizeMode::Hug if is_auto_frame(node) || node.kind == NodeKind::Text => intrinsic,
        _ => sanitize_size(stored),
    };
    (
        axis(node.sizing.width.mode, node.w, measured.intrinsic.0),
        axis(node.sizing.height.mode, node.h, measured.intrinsic.1),
    )
}

/// Phase B: write resolved cache for `node` at unrounded working
/// `origin` with working `size`, then arrange/recurse children.
fn arrange(node: &mut Node, measured: &Measured, origin: (f64, f64), size: (f64, f64)) {
    node.x = materialize_origin(origin.0);
    node.y = materialize_origin(origin.1);
    node.w = materialize_size(size.0);
    node.h = materialize_size(size.1);

    if is_auto_frame(node) {
        arrange_auto(node, measured, origin, size);
    } else {
        // Freeform (or leaf with stray children): child origin is
        // parent working origin + offset intent (§5.4).
        for (child, cm) in node.children.iter_mut().zip(measured.children.iter()) {
            let offset = child.offset.unwrap_or_default();
            let child_origin = (
                origin.0 + finite_or_zero(offset.x),
                origin.1 + finite_or_zero(offset.y),
            );
            let child_size = effective_size(child, cm);
            arrange(child, cm, child_origin, child_size);
        }
    }
}

fn arrange_auto(node: &mut Node, measured: &Measured, origin: (f64, f64), size: (f64, f64)) {
    let layout = node.layout.expect("auto frame");
    let horizontal = layout.axis == Axis::Horizontal;
    let pad = layout.padding;
    let (pad_main_start, pad_main_end, pad_cross_start, pad_cross_end) = if horizontal {
        (
            sanitize_nonneg(pad.left),
            sanitize_nonneg(pad.right),
            sanitize_nonneg(pad.top),
            sanitize_nonneg(pad.bottom),
        )
    } else {
        (
            sanitize_nonneg(pad.top),
            sanitize_nonneg(pad.bottom),
            sanitize_nonneg(pad.left),
            sanitize_nonneg(pad.right),
        )
    };
    let (main_size, cross_size) = if horizontal {
        (size.0, size.1)
    } else {
        (size.1, size.0)
    };
    let inner_main = (main_size - pad_main_start - pad_main_end).max(0.0);
    let inner_cross = (cross_size - pad_cross_start - pad_cross_end).max(0.0);
    let gap = sanitize_nonneg(layout.gap);
    let n = node.children.len();
    let gaps = if n > 1 { gap * (n - 1) as f64 } else { 0.0 };

    let main_mode = |c: &Node| {
        if horizontal {
            c.sizing.width.mode
        } else {
            c.sizing.height.mode
        }
    };
    let cross_mode = |c: &Node| {
        if horizontal {
            c.sizing.height.mode
        } else {
            c.sizing.width.mode
        }
    };
    let intrinsic_main = |m: &Measured| {
        if horizontal {
            m.intrinsic.0
        } else {
            m.intrinsic.1
        }
    };
    let intrinsic_cross = |m: &Measured| {
        if horizontal {
            m.intrinsic.1
        } else {
            m.intrinsic.0
        }
    };

    // Main-axis allocation (§6 Phase B, §6.2 precedence).
    let parent_main_hug = main_mode(node) == SizeMode::Hug;
    let fill_count = node
        .children
        .iter()
        .filter(|c| main_mode(c) == SizeMode::Fill)
        .count();
    let non_fill_main: f64 = node
        .children
        .iter()
        .zip(measured.children.iter())
        .filter(|(c, _)| main_mode(c) != SizeMode::Fill)
        .map(|(_, m)| intrinsic_main(m))
        .sum();
    let fill_main = if fill_count == 0 || parent_main_hug {
        0.0 // Hug parent: each Fill keeps its own intrinsic (below).
    } else {
        let remaining = inner_main - non_fill_main - gaps;
        (remaining / fill_count as f64).max(1.0)
    };

    let mut main_sizes: Vec<f64> = Vec::with_capacity(n);
    let mut cross_sizes: Vec<f64> = Vec::with_capacity(n);
    for (child, cm) in node.children.iter().zip(measured.children.iter()) {
        main_sizes.push(match main_mode(child) {
            SizeMode::Fill if !parent_main_hug => fill_main,
            // Fixed, Hug, and Fill-under-Hug all take intrinsic.
            _ => intrinsic_main(cm),
        });
        cross_sizes.push(match cross_mode(child) {
            // Cross Fill stretches to inner cross (also under Hug-cross,
            // matching the largest sibling intrinsic, §6.2).
            SizeMode::Fill => inner_cross.max(1.0),
            _ => intrinsic_cross(cm),
        });
    }

    let total_main: f64 = main_sizes.iter().sum::<f64>() + gaps;
    let remaining = inner_main - total_main;
    let (start_offset, extra) = match layout.main_align {
        MainAlign::Start => (0.0, 0.0),
        // Formula applies even on overflow (§6.1).
        MainAlign::Center => (remaining / 2.0, 0.0),
        MainAlign::End => (remaining, 0.0),
        MainAlign::SpaceBetween => {
            if n > 1 && remaining > 0.0 {
                (0.0, remaining / (n - 1) as f64)
            } else {
                (0.0, 0.0)
            }
        }
    };

    let (origin_main, origin_cross) = if horizontal {
        (origin.0, origin.1)
    } else {
        (origin.1, origin.0)
    };
    let mut cursor = origin_main + pad_main_start + start_offset;
    for (i, (child, cm)) in node
        .children
        .iter_mut()
        .zip(measured.children.iter())
        .enumerate()
    {
        let cross_offset = match layout.cross_align {
            CrossAlign::Start => 0.0,
            CrossAlign::Center => (inner_cross - cross_sizes[i]) / 2.0,
            CrossAlign::End => inner_cross - cross_sizes[i],
        };
        let child_main_pos = cursor;
        let child_cross_pos = origin_cross + pad_cross_start + cross_offset;
        cursor += main_sizes[i] + gap + extra;
        let (child_origin, child_size) = if horizontal {
            (
                (child_main_pos, child_cross_pos),
                (main_sizes[i], cross_sizes[i]),
            )
        } else {
            (
                (child_cross_pos, child_main_pos),
                (cross_sizes[i], main_sizes[i]),
            )
        };
        arrange(child, cm, child_origin, child_size);
    }
}

impl Document {
    /// True when any node carries layout/sizing intent, so the app
    /// must relayout before paint/hit-test/export (RFC §4.2). Freeform
    /// documents skip relayout entirely (zero behavior change).
    pub fn has_layout(&self) -> bool {
        fn walk(n: &Node) -> bool {
            n.layout.is_some() || !n.sizing.is_default() || n.children.iter().any(walk)
        }
        self.nodes.iter().any(walk)
    }

    /// True when the node's parent frame owns its position via
    /// auto-layout (RFC §5.1: managed-ness is derived, never stored).
    pub fn is_managed(&self, id: u64) -> bool {
        self.parent_id(id)
            .and_then(|parent| self.find(parent))
            .map(|parent| parent.layout.is_some())
            .unwrap_or(false)
    }

    /// Enable auto-layout on a frame with RFC §9 defaults (Horizontal,
    /// gap/padding 0, Start/Start). Child order and sizing intent are
    /// preserved (dormant Hug/Fill activates); child offsets clear.
    /// Returns false for non-frames / already-auto frames.
    pub fn enable_auto_layout(&mut self, id: u64) -> bool {
        // RFC 0002 §9: instance layout is master intent (root
        // projection); cache nodes are never edited directly.
        if self.is_instance(id) || self.is_cache_descendant(id) {
            return false;
        }
        let Some(node) = self.find_mut(id) else {
            return false;
        };
        if node.kind != NodeKind::Frame || node.layout.is_some() {
            return false;
        }
        node.layout = Some(AutoLayout::default());
        for child in &mut node.children {
            child.offset = None;
        }
        true
    }

    /// Disable auto-layout, preserving resolved geometry (RFC §9).
    /// Assumes `x/y/w/h` cache is current (call `relayout` first).
    /// Direct children gain offset intent; Fill axes and Hug leaves
    /// convert to Fixed at resolved size, active Hug on nested auto
    /// frames/text is preserved, the frame's own Hug resets to Fixed
    /// and a preserved outer Fill axis gets `basis` = intrinsic
    /// contribution. Rejected atomically (false, no mutation) when
    /// derived intent would leave the §8.2 domain.
    pub fn disable_auto_layout(&mut self, id: u64) -> bool {
        self.disable_auto_layout_with(id, &ApproxTextMeasurer)
    }

    pub fn disable_auto_layout_with(&mut self, id: u64, measurer: &dyn TextMeasurer) -> bool {
        if self.is_instance(id) || self.is_cache_descendant(id) {
            return false;
        }
        let Some(frame) = self.find(id) else {
            return false;
        };
        if !is_auto_frame(frame) {
            return false;
        }
        // Preflight before any mutation (§9 destination-domain rule).
        let intrinsic = measure(frame, measurer).intrinsic;
        for (axis, contribution) in [
            (&frame.sizing.width, intrinsic.0),
            (&frame.sizing.height, intrinsic.1),
        ] {
            if axis.mode == SizeMode::Fill && contribution > MAX_SIZE {
                return false;
            }
        }
        let (fx, fy) = (f64::from(frame.x), f64::from(frame.y));
        for child in &frame.children {
            let (ox, oy) = (f64::from(child.x) - fx, f64::from(child.y) - fy);
            if ox.abs() > MAX_ORIGIN || oy.abs() > MAX_ORIGIN {
                return false;
            }
        }
        let frame = self.find_mut(id).expect("checked above");
        for (axis, contribution) in [
            (&mut frame.sizing.width, intrinsic.0),
            (&mut frame.sizing.height, intrinsic.1),
        ] {
            match axis.mode {
                SizeMode::Hug => *axis = AxisSizing::fixed(),
                SizeMode::Fill => axis.basis = contribution as f32,
                SizeMode::Fixed => axis.basis = 0.0,
            }
        }
        for child in &mut frame.children {
            child.offset = Some(Point {
                x: (f64::from(child.x) - fx) as f32,
                y: (f64::from(child.y) - fy) as f32,
            });
            let hug_supported =
                is_auto_frame(child) || child.kind == NodeKind::Text || child.instance.is_some();
            for axis in [&mut child.sizing.width, &mut child.sizing.height] {
                match axis.mode {
                    SizeMode::Fill => *axis = AxisSizing::fixed(),
                    SizeMode::Hug if !hug_supported => *axis = AxisSizing::fixed(),
                    _ => axis.basis = 0.0,
                }
            }
        }
        frame.layout = None;
        true
    }

    /// Replace a frame's auto-layout intent (axis/gap/padding/align).
    /// Gap/padding must be finite within `0..=1e6` (§8.2); invalid or
    /// unchanged intent returns false with no mutation.
    pub fn set_auto_layout(&mut self, id: u64, layout: AutoLayout) -> bool {
        let values = [
            layout.gap,
            layout.padding.left,
            layout.padding.right,
            layout.padding.top,
            layout.padding.bottom,
        ];
        if values
            .iter()
            .any(|v| !v.is_finite() || !(0.0..=1e6).contains(v))
        {
            return false;
        }
        if self.is_instance(id) || self.is_cache_descendant(id) {
            return false;
        }
        let Some(node) = self.find_mut(id) else {
            return false;
        };
        if !is_auto_frame(node) || node.layout == Some(layout) {
            return false;
        }
        node.layout = Some(layout);
        true
    }

    /// Explicit sizing-selector transition (RFC §9): entering Fill
    /// captures `basis` = current resolved size; Fill/Hug -> Fixed
    /// makes the resolved size the Fixed intent; -> Hug clears basis.
    /// Hug is only offered for auto frames and text (§5.2). Assumes
    /// resolved cache is current. Same-mode returns false.
    pub fn set_sizing_mode(&mut self, id: u64, width_axis: bool, mode: SizeMode) -> bool {
        if self.is_cache_descendant(id) {
            return false;
        }
        let Some(node) = self.find_mut(id) else {
            return false;
        };
        // Instance sizing is instance intent (RFC 0002 §8.2): Hug is
        // offered even when the master root is non-auto (extent hug).
        if mode == SizeMode::Hug
            && !is_auto_frame(node)
            && node.kind != NodeKind::Text
            && node.instance.is_none()
        {
            return false;
        }
        let resolved = if width_axis { node.w } else { node.h };
        let axis = if width_axis {
            &mut node.sizing.width
        } else {
            &mut node.sizing.height
        };
        if axis.mode == mode {
            return false;
        }
        *axis = match mode {
            SizeMode::Fixed => AxisSizing::fixed(),
            SizeMode::Hug => AxisSizing::hug(),
            SizeMode::Fill => AxisSizing::fill(resolved.clamp(1.0, 1e6)),
        };
        true
    }

    /// Recompute resolved geometry from layout intent with the
    /// approximate default measurer (RFC §6/§7). Prefer
    /// [`Document::relayout_with`] with a real measurer in the app.
    pub fn relayout(&mut self) {
        self.relayout_with(&ApproxTextMeasurer);
    }

    /// Recompute resolved geometry (materialized cache in `x/y/w/h`)
    /// from intent. Pure, deterministic, total, idempotent: running it
    /// again changes nothing. Intent fields are never modified.
    pub fn relayout_with(&mut self, measurer: &dyn TextMeasurer) {
        // Phase A for the whole forest, then Phase B. Measuring first
        // keeps arrange from re-measuring subtrees (linear, §11).
        let measured: Vec<Measured> = self.nodes.iter().map(|n| measure(n, measurer)).collect();
        for (node, m) in self.nodes.iter_mut().zip(measured.iter()) {
            // Clamp top-level working origin to materialization domain
            // so relayout is idempotent even for out-of-range intent
            // (valid intent is within ±1e6; Gemini PR21 P3). Descendant
            // working origins remain unsaturated per RFC §6.
            let origin = (
                finite_or_zero(node.x).clamp(-MAX_ORIGIN, MAX_ORIGIN),
                finite_or_zero(node.y).clamp(-MAX_ORIGIN, MAX_ORIGIN),
            );
            let size = effective_size(node, m);
            arrange(node, m, origin, size);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{AutoLayout, AxisSizing, Insets, LayoutSizing};
    use crate::{Point, RectAxis, RectEdit};

    fn rect(id: u64, w: f32, h: f32) -> Node {
        Node::new(id, NodeKind::Rectangle, format!("R{id}"), 0.0, 0.0, w, h)
    }
    fn text(id: u64, content: &str, font_size: f32) -> Node {
        let mut n = Node::new(id, NodeKind::Text, format!("T{id}"), 0.0, 0.0, 10.0, 10.0);
        n.text = content.into();
        n.font_size = font_size;
        n
    }
    fn auto_frame(id: u64, axis: Axis, w: f32, h: f32, children: Vec<Node>) -> Node {
        let mut n = Node::new(id, NodeKind::Frame, format!("F{id}"), 0.0, 0.0, w, h);
        n.layout = Some(AutoLayout {
            axis,
            ..Default::default()
        });
        n.children = children;
        n
    }
    fn doc(nodes: Vec<Node>) -> Document {
        let mut d = Document::new();
        d.next_id = 1000;
        d.nodes = nodes;
        d
    }
    fn geom(d: &Document, id: u64) -> (f32, f32, f32, f32) {
        let n = d.find(id).unwrap();
        (n.x, n.y, n.w, n.h)
    }
    fn set_sizing(n: &mut Node, width: AxisSizing, height: AxisSizing) {
        n.sizing = LayoutSizing { width, height };
    }

    #[test]
    fn horizontal_flow_gap_padding_align() {
        let mut frame = auto_frame(
            1,
            Axis::Horizontal,
            300.0,
            100.0,
            vec![rect(2, 50.0, 20.0), rect(3, 30.0, 40.0)],
        );
        frame.x = 10.0;
        frame.y = 20.0;
        let layout = frame.layout.as_mut().unwrap();
        layout.gap = 10.0;
        layout.padding = Insets {
            left: 5.0,
            right: 5.0,
            top: 7.0,
            bottom: 7.0,
        };
        layout.cross_align = CrossAlign::Center;
        let mut d = doc(vec![frame]);
        d.relayout_with(&FakeTextMeasurer);
        // inner cross = 86; child1 y = 20+7+(86-20)/2 = 60; child2 y=50.
        assert_eq!(geom(&d, 2), (15.0, 60.0, 50.0, 20.0));
        assert_eq!(geom(&d, 3), (75.0, 50.0, 30.0, 40.0));
    }

    #[test]
    fn vertical_flow_main_center_end_space_between() {
        for (align, expected_y) in [
            (MainAlign::Start, [0.0, 60.0]),
            (MainAlign::Center, [70.0, 130.0]),
            (MainAlign::End, [140.0, 200.0]),
            (MainAlign::SpaceBetween, [0.0, 200.0]),
        ] {
            let mut frame = auto_frame(
                1,
                Axis::Vertical,
                100.0,
                250.0,
                vec![rect(2, 20.0, 50.0), rect(3, 20.0, 50.0)],
            );
            let layout = frame.layout.as_mut().unwrap();
            layout.gap = 10.0;
            layout.main_align = align;
            let mut d = doc(vec![frame]);
            d.relayout_with(&FakeTextMeasurer);
            assert_eq!(geom(&d, 2).1, expected_y[0], "{align:?}");
            assert_eq!(geom(&d, 3).1, expected_y[1], "{align:?}");
        }
    }

    #[test]
    fn fill_equal_split_and_cross_stretch() {
        let mut a = rect(2, 10.0, 10.0);
        set_sizing(&mut a, AxisSizing::fill(10.0), AxisSizing::fill(10.0));
        let mut b = rect(3, 10.0, 10.0);
        set_sizing(&mut b, AxisSizing::fill(99.0), AxisSizing::fixed());
        let mut frame = auto_frame(
            1,
            Axis::Horizontal,
            310.0,
            80.0,
            vec![rect(4, 100.0, 30.0), a, b],
        );
        frame.layout.as_mut().unwrap().gap = 10.0;
        let mut d = doc(vec![frame]);
        d.relayout_with(&FakeTextMeasurer);
        // remaining = 310-100-20 = 190 -> 95 each; a cross stretches 80.
        assert_eq!(geom(&d, 4), (0.0, 0.0, 100.0, 30.0));
        assert_eq!(geom(&d, 2), (110.0, 0.0, 95.0, 80.0));
        assert_eq!(geom(&d, 3), (215.0, 0.0, 95.0, 10.0));
    }

    #[test]
    fn hug_parent_fill_children_keep_unequal_intrinsics() {
        // RFC §6.2 fixture: mixed text/rectangle/nested auto Fill
        // siblings under Hug keep individual intrinsic contributions.
        let mut t = text(2, "abcd", 20.0); // fake: 40x20
        set_sizing(&mut t, AxisSizing::fill(1.0), AxisSizing::fixed());
        t.h = 20.0;
        let mut r = rect(3, 10.0, 20.0);
        set_sizing(&mut r, AxisSizing::fill(70.0), AxisSizing::fixed());
        let mut nested = auto_frame(4, Axis::Horizontal, 10.0, 20.0, vec![rect(5, 25.0, 20.0)]);
        set_sizing(&mut nested, AxisSizing::fill(1.0), AxisSizing::fixed());
        let mut frame = auto_frame(1, Axis::Horizontal, 10.0, 20.0, vec![t, r, nested]);
        set_sizing(&mut frame, AxisSizing::hug(), AxisSizing::fixed());
        frame.layout.as_mut().unwrap().gap = 10.0;
        let mut d = doc(vec![frame]);
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!(geom(&d, 1).2, 40.0 + 70.0 + 25.0 + 20.0);
        assert_eq!(geom(&d, 2), (0.0, 0.0, 40.0, 20.0));
        assert_eq!(geom(&d, 3), (50.0, 0.0, 70.0, 20.0));
        assert_eq!(geom(&d, 4), (130.0, 0.0, 25.0, 20.0));
        assert_eq!(geom(&d, 5), (130.0, 0.0, 25.0, 20.0));
        // Idempotent, identical after repeated relayout.
        let before = d.clone();
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!(d, before);
    }

    #[test]
    fn hug_cross_fill_stretches_to_tallest_sibling() {
        let mut a = rect(2, 50.0, 10.0);
        set_sizing(&mut a, AxisSizing::fixed(), AxisSizing::fill(10.0));
        let mut frame = auto_frame(
            1,
            Axis::Horizontal,
            200.0,
            10.0,
            vec![a, rect(3, 50.0, 60.0)],
        );
        set_sizing(&mut frame, AxisSizing::fixed(), AxisSizing::hug());
        let mut d = doc(vec![frame]);
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!(geom(&d, 1).3, 60.0);
        assert_eq!(geom(&d, 2), (0.0, 0.0, 50.0, 60.0));
    }

    #[test]
    fn empty_and_single_child_cases() {
        // Empty Hug = padding sum, min 1.
        let mut frame = auto_frame(1, Axis::Horizontal, 99.0, 99.0, vec![]);
        set_sizing(&mut frame, AxisSizing::hug(), AxisSizing::hug());
        frame.layout.as_mut().unwrap().padding = Insets::uniform(8.0);
        let mut d = doc(vec![frame]);
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!(geom(&d, 1), (0.0, 0.0, 16.0, 16.0));

        // Empty Hug no padding -> 1pt min. Empty Fixed keeps size.
        let mut frame = auto_frame(1, Axis::Vertical, 99.0, 88.0, vec![]);
        set_sizing(&mut frame, AxisSizing::hug(), AxisSizing::fixed());
        let mut d = doc(vec![frame]);
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!(geom(&d, 1), (0.0, 0.0, 1.0, 88.0));

        // Single child: no gap, SpaceBetween = Start.
        let mut frame = auto_frame(1, Axis::Horizontal, 200.0, 50.0, vec![rect(2, 40.0, 20.0)]);
        let layout = frame.layout.as_mut().unwrap();
        layout.gap = 30.0;
        layout.main_align = MainAlign::SpaceBetween;
        let mut d = doc(vec![frame]);
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!(geom(&d, 2), (0.0, 0.0, 40.0, 20.0));
    }

    #[test]
    fn space_between_with_fill_adds_nothing_beyond_gap() {
        let mut a = rect(2, 10.0, 20.0);
        set_sizing(&mut a, AxisSizing::fill(10.0), AxisSizing::fixed());
        let mut frame = auto_frame(
            1,
            Axis::Horizontal,
            300.0,
            50.0,
            vec![rect(3, 100.0, 20.0), a, rect(4, 50.0, 20.0)],
        );
        let layout = frame.layout.as_mut().unwrap();
        layout.gap = 10.0;
        layout.main_align = MainAlign::SpaceBetween;
        let mut d = doc(vec![frame]);
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!(geom(&d, 3).0, 0.0);
        assert_eq!(geom(&d, 2), (110.0, 0.0, 130.0, 20.0));
        assert_eq!(geom(&d, 4).0, 250.0);
    }

    #[test]
    fn overflow_center_end_and_fill_minimum() {
        // Remaining <= 0: Fill gets 1pt, fixed children do not shrink.
        let mut a = rect(2, 10.0, 20.0);
        set_sizing(&mut a, AxisSizing::fill(10.0), AxisSizing::fixed());
        let frame = auto_frame(
            1,
            Axis::Horizontal,
            100.0,
            50.0,
            vec![rect(3, 150.0, 20.0), a],
        );
        let mut d = doc(vec![frame]);
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!(geom(&d, 3), (0.0, 0.0, 150.0, 20.0));
        assert_eq!(geom(&d, 2), (150.0, 0.0, 1.0, 20.0));

        // Center overflow: formula applied, starts before padding edge.
        let mut frame = auto_frame(1, Axis::Horizontal, 100.0, 50.0, vec![rect(2, 200.0, 20.0)]);
        frame.layout.as_mut().unwrap().main_align = MainAlign::Center;
        let mut d = doc(vec![frame]);
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!(geom(&d, 2).0, -50.0);
    }

    #[test]
    fn padding_exceeds_container_alignment_precedence() {
        // Inner clamps to 0 at x+padding.left; End formula in that box.
        let mut frame = auto_frame(1, Axis::Horizontal, 50.0, 40.0, vec![rect(2, 30.0, 10.0)]);
        let layout = frame.layout.as_mut().unwrap();
        layout.padding = Insets {
            left: 40.0,
            right: 40.0,
            top: 0.0,
            bottom: 0.0,
        };
        layout.main_align = MainAlign::End;
        let mut d = doc(vec![frame]);
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!(geom(&d, 2).0, 40.0 - 30.0);
    }

    #[test]
    fn nested_mixed_axes_and_freeform_descendants() {
        // auto (V) -> freeform frame (offset child) -> auto (H) -> rects
        let inner_auto = auto_frame(
            4,
            Axis::Horizontal,
            10.0,
            10.0,
            vec![rect(5, 20.0, 10.0), rect(6, 20.0, 10.0)],
        );
        let mut inner_auto = inner_auto;
        set_sizing(&mut inner_auto, AxisSizing::hug(), AxisSizing::hug());
        inner_auto.offset = Some(Point { x: 15.0, y: 25.0 });
        let mut free = Node::new(3, NodeKind::Frame, "Free".into(), 0.0, 0.0, 200.0, 100.0);
        free.children = vec![inner_auto];
        let mut outer = auto_frame(
            1,
            Axis::Vertical,
            300.0,
            400.0,
            vec![rect(2, 50.0, 30.0), free],
        );
        outer.layout.as_mut().unwrap().gap = 10.0;
        let mut d = doc(vec![outer]);
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!(geom(&d, 2), (0.0, 0.0, 50.0, 30.0));
        assert_eq!(geom(&d, 3), (0.0, 40.0, 200.0, 100.0));
        // Freeform child via offset from resolved free origin (0,40).
        assert_eq!(geom(&d, 4), (15.0, 65.0, 40.0, 10.0));
        assert_eq!(geom(&d, 5), (15.0, 65.0, 20.0, 10.0));
        assert_eq!(geom(&d, 6), (35.0, 65.0, 20.0, 10.0));
    }

    #[test]
    fn freeform_top_level_unchanged_and_dormant_fill() {
        // Dormant Fill top-level behaves Fixed at stored size; freeform
        // children resolve from offset, not tampered cache.
        let mut child = rect(2, 30.0, 20.0);
        child.x = 9999.0;
        child.y = 9999.0;
        child.offset = Some(Point { x: 12.0, y: 8.0 });
        let mut frame = Node::new(1, NodeKind::Frame, "F".into(), 100.0, 50.0, 200.0, 100.0);
        frame.children = vec![child];
        let mut dormant = rect(3, 44.0, 22.0);
        dormant.x = 500.0;
        set_sizing(&mut dormant, AxisSizing::fill(7.0), AxisSizing::fill(7.0));
        let mut d = doc(vec![frame, dormant]);
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!(geom(&d, 2), (112.0, 58.0, 30.0, 20.0));
        assert_eq!(geom(&d, 3), (500.0, 0.0, 44.0, 22.0));
    }

    #[test]
    fn tampered_cache_never_changes_geometry() {
        let mut a = rect(2, 10.0, 20.0);
        set_sizing(&mut a, AxisSizing::fill(33.0), AxisSizing::fixed());
        a.x = -777.0;
        a.w = 777.0; // cache-classified: active managed Fill
        let mut frame = auto_frame(1, Axis::Horizontal, 10.0, 20.0, vec![a]);
        set_sizing(&mut frame, AxisSizing::hug(), AxisSizing::fixed());
        frame.w = 555.0; // cache: active Hug
        let mut d = doc(vec![frame]);
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!(geom(&d, 1).2, 33.0);
        assert_eq!(geom(&d, 2), (0.0, 0.0, 33.0, 20.0));
    }

    #[test]
    fn hug_text_and_empty_text_and_nan_measurer() {
        let mut t = text(2, "hello", 20.0); // fake 50x20
        set_sizing(&mut t, AxisSizing::hug(), AxisSizing::hug());
        let frame = auto_frame(1, Axis::Horizontal, 200.0, 50.0, vec![t]);
        let mut d = doc(vec![frame]);
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!(geom(&d, 2), (0.0, 0.0, 50.0, 20.0));

        let mut empty = text(2, "", 20.0);
        set_sizing(&mut empty, AxisSizing::hug(), AxisSizing::hug());
        let mut d = doc(vec![empty]);
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!((geom(&d, 2).2, geom(&d, 2).3), (1.0, 20.0));

        // Non-finite measurer output -> 1 (RFC §6.1), never non-finite.
        let mut t = text(2, "x", 20.0);
        set_sizing(&mut t, AxisSizing::hug(), AxisSizing::hug());
        let mut d = doc(vec![t]);
        d.relayout_with(&|_: &str, _: f32| (f32::NAN, f32::INFINITY));
        assert_eq!((geom(&d, 2).2, geom(&d, 2).3), (1.0, 1.0));
    }

    #[test]
    fn extreme_overflow_alignment_saturation() {
        // RFC §6 fixture: Fixed parent 1e6, three Fixed children 1e6,
        // gap 0, End, parent x=0 => -2e6, -1e6, 0 exactly.
        let mut frame = auto_frame(
            1,
            Axis::Horizontal,
            1e6,
            10.0,
            vec![rect(2, 1e6, 10.0), rect(3, 1e6, 10.0), rect(4, 1e6, 10.0)],
        );
        frame.layout.as_mut().unwrap().main_align = MainAlign::End;
        let mut d = doc(vec![frame]);
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!(geom(&d, 2).0, -2e6);
        assert_eq!(geom(&d, 3).0, -1e6);
        assert_eq!(geom(&d, 4).0, 0.0);
    }

    #[test]
    fn deep_nesting_32() {
        let mut node = rect(100, 10.0, 10.0);
        for i in 0..32u64 {
            let mut frame = auto_frame(99 - i, Axis::Horizontal, 10.0, 10.0, vec![node]);
            set_sizing(&mut frame, AxisSizing::hug(), AxisSizing::hug());
            frame.layout.as_mut().unwrap().padding = Insets::uniform(1.0);
            node = frame;
        }
        let mut d = doc(vec![node]);
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!(geom(&d, 68), (0.0, 0.0, 74.0, 74.0));
        assert_eq!(geom(&d, 100), (32.0, 32.0, 10.0, 10.0));
    }

    #[test]
    fn out_of_range_top_origin_idempotent() {
        let mut child = rect(2, 30.0, 20.0);
        child.offset = Some(Point { x: 12.0, y: 8.0 });
        let mut frame = Node::new(1, NodeKind::Frame, "F".into(), 5e6, -5e6, 200.0, 100.0);
        frame.children = vec![child];
        let mut d = doc(vec![frame]);
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!(geom(&d, 1).0, 2e6);
        assert_eq!(geom(&d, 2), (2e6, -2e6 + 8.0, 30.0, 20.0)); // x saturates
        let once = d.clone();
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!(d, once);
    }

    #[test]
    fn solver_geometry_round_trip() {
        // Save -> load -> relayout reproduces identical geometry (§8.4).
        let mut a = rect(2, 10.0, 20.0);
        set_sizing(&mut a, AxisSizing::fill(33.0), AxisSizing::fixed());
        let mut frame = auto_frame(
            1,
            Axis::Horizontal,
            200.0,
            60.0,
            vec![rect(3, 50.0, 20.0), a],
        );
        frame.layout.as_mut().unwrap().gap = 10.0;
        let mut d = doc(vec![frame]);
        d.relayout_with(&FakeTextMeasurer);
        d.canonicalize(); // derived schema_version = 2 (layout payload)
        let json = d.to_json().unwrap();
        let mut back = Document::from_json(&json).unwrap();
        back.relayout_with(&FakeTextMeasurer);
        assert_eq!(back, d);
    }

    #[test]
    fn legacy_nested_geometry_through_solver() {
        // Alternating-magnitude legacy fixture (PR20 derivation) must
        // resolve through the solver within 0.125pt (§5.4).
        let json = r#"{"nodes":[{"id":1,"kind":"Frame","name":"F","x":1000000.0,"y":-1000000.0,"w":500.0,"h":500.0,"fill":{"r":0,"g":0,"b":0,"a":255},"text":"","font_size":16.0,"children":[{"id":2,"kind":"Frame","name":"G","x":999999.9,"y":-999999.9,"w":100.0,"h":100.0,"fill":{"r":0,"g":0,"b":0,"a":255},"text":"","font_size":16.0,"children":[{"id":3,"kind":"Rectangle","name":"R","x":1000000.05,"y":-1000000.05,"w":10.0,"h":10.0,"fill":{"r":0,"g":0,"b":0,"a":255},"text":"","font_size":16.0,"children":[]}]}]}],"next_id":4}"#;
        let mut d = Document::from_json(json).unwrap();
        d.relayout_with(&FakeTextMeasurer);
        let (x, y, _, _) = geom(&d, 3);
        assert!((x - 1000000.05).abs() <= 0.125, "x={x}");
        assert!((y + 1000000.05).abs() <= 0.125, "y={y}");
    }

    /// Deterministic xorshift for property-style tests (no new dep).
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        fn f32_range(&mut self, lo: f32, hi: f32) -> f32 {
            lo + (self.next() % 10000) as f32 / 10000.0 * (hi - lo)
        }
        fn pick(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    fn random_node(rng: &mut Rng, id: &mut u64, depth: u32) -> Node {
        *id += 1;
        let my_id = *id;
        let kind = match rng.pick(if depth < 4 { 4 } else { 3 }) {
            0 => NodeKind::Frame,
            1 => NodeKind::Rectangle,
            2 => NodeKind::Ellipse,
            _ => NodeKind::Text,
        };
        let mut n = Node::new(
            my_id,
            kind,
            format!("N{my_id}"),
            rng.f32_range(-500.0, 500.0),
            rng.f32_range(-500.0, 500.0),
            rng.f32_range(1.0, 300.0),
            rng.f32_range(1.0, 300.0),
        );
        if kind == NodeKind::Text {
            n.text = "x".repeat(rng.pick(12) as usize);
            n.font_size = rng.f32_range(8.0, 32.0);
        }
        let mode = |rng: &mut Rng| match rng.pick(3) {
            0 => AxisSizing::fixed(),
            1 => AxisSizing::hug(),
            _ => AxisSizing::fill(rng.f32_range(1.0, 200.0)),
        };
        n.sizing = LayoutSizing {
            width: mode(rng),
            height: mode(rng),
        };
        if kind == NodeKind::Frame {
            if rng.pick(2) == 0 {
                n.layout = Some(AutoLayout {
                    axis: if rng.pick(2) == 0 {
                        Axis::Horizontal
                    } else {
                        Axis::Vertical
                    },
                    gap: rng.f32_range(0.0, 40.0),
                    padding: Insets {
                        left: rng.f32_range(0.0, 30.0),
                        right: rng.f32_range(0.0, 30.0),
                        top: rng.f32_range(0.0, 30.0),
                        bottom: rng.f32_range(0.0, 30.0),
                    },
                    main_align: match rng.pick(4) {
                        0 => MainAlign::Start,
                        1 => MainAlign::Center,
                        2 => MainAlign::End,
                        _ => MainAlign::SpaceBetween,
                    },
                    cross_align: match rng.pick(3) {
                        0 => CrossAlign::Start,
                        1 => CrossAlign::Center,
                        _ => CrossAlign::End,
                    },
                });
            }
            let kids = rng.pick(4);
            for _ in 0..kids {
                let mut child = random_node(rng, id, depth + 1);
                if n.layout.is_none() {
                    child.offset = Some(Point {
                        x: rng.f32_range(-100.0, 200.0),
                        y: rng.f32_range(-100.0, 200.0),
                    });
                }
                n.children.push(child);
            }
        }
        n
    }

    #[test]
    fn property_random_trees_finite_idempotent_bounded() {
        for seed in 1..=200u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
            let mut id = 0;
            let roots: Vec<Node> = (0..3).map(|_| random_node(&mut rng, &mut id, 0)).collect();
            let mut d = doc(roots);
            d.relayout_with(&FakeTextMeasurer);
            for n in d.flatten() {
                assert!(
                    n.x.is_finite() && n.y.is_finite(),
                    "seed {seed} id {}",
                    n.id
                );
                assert!(n.x.abs() <= 2e6 && n.y.abs() <= 2e6, "seed {seed}");
                assert!((1.0..=1e6).contains(&n.w), "seed {seed} w {}", n.w);
                assert!((1.0..=1e6).contains(&n.h), "seed {seed} h {}", n.h);
            }
            let once = d.clone();
            d.relayout_with(&FakeTextMeasurer);
            assert_eq!(d, once, "idempotent seed {seed}");
        }
    }

    #[test]
    fn property_hug_parent_contains_children_main_extent() {
        // Hug main size = padding + children + gaps exactly (no overflow
        // on main axis) for random fixed children.
        for seed in 1..=100u64 {
            let mut rng = Rng(seed.wrapping_mul(0x2545F4914F6CDD1D) | 1);
            let kids = 1 + rng.pick(6);
            let mut children = Vec::new();
            let mut total = 0.0f32;
            for i in 0..kids {
                let w = rng.f32_range(1.0, 100.0);
                total += w;
                children.push(rect(10 + i, w, 20.0));
            }
            let gap = rng.f32_range(0.0, 20.0);
            let pad = rng.f32_range(0.0, 20.0);
            let mut frame = auto_frame(1, Axis::Horizontal, 10.0, 20.0, children);
            set_sizing(&mut frame, AxisSizing::hug(), AxisSizing::fixed());
            let layout = frame.layout.as_mut().unwrap();
            layout.gap = gap;
            layout.padding = Insets::uniform(pad);
            let mut d = doc(vec![frame]);
            d.relayout_with(&FakeTextMeasurer);
            let expected = total + gap * (kids - 1) as f32 + 2.0 * pad;
            assert!(
                (geom(&d, 1).2 - expected).abs() < 0.01,
                "seed {seed}: {} vs {expected}",
                geom(&d, 1).2
            );
        }
    }
    #[test]
    fn fixed_fixed_text_is_not_measured() {
        use std::cell::Cell;
        let calls = Cell::new(0);
        let counting = |t: &str, fs: f32| {
            calls.set(calls.get() + 1);
            FakeTextMeasurer.measure(t, fs)
        };
        let mut hug = text(3, "hug", 16.0);
        set_sizing(&mut hug, AxisSizing::hug(), AxisSizing::fixed());
        let frame = auto_frame(
            1,
            Axis::Horizontal,
            300.0,
            100.0,
            vec![text(2, "fixed", 16.0), hug],
        );
        let mut d = doc(vec![frame]);
        assert!(d.has_layout());
        d.relayout_with(&counting);
        assert_eq!(calls.get(), 1, "only Hug text shaped");
        assert!(!doc(vec![rect(9, 10.0, 10.0)]).has_layout());
    }

    #[test]
    fn nested_resolved_geometry_agrees_hit_test_and_svg() {
        // Stale cache (all zero origins) -> relayout -> hit-test and
        // SVG export read the same resolved rects (RFC §4/§7).
        let inner = auto_frame(2, Axis::Vertical, 80.0, 60.0, vec![rect(4, 40.0, 20.0)]);
        let mut outer = auto_frame(
            1,
            Axis::Horizontal,
            300.0,
            120.0,
            vec![rect(3, 50.0, 50.0), inner],
        );
        outer.x = 100.0;
        outer.y = 50.0;
        outer.layout.as_mut().unwrap().gap = 10.0;
        outer.layout.as_mut().unwrap().padding = Insets::uniform(10.0);
        let mut d = doc(vec![outer]);
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!(geom(&d, 2), (170.0, 60.0, 80.0, 60.0));
        assert_eq!(geom(&d, 4), (170.0, 60.0, 40.0, 20.0));
        assert_eq!(d.hit_test(175.0, 65.0), Some(4));
        let svg = d.to_svg();
        assert!(svg.contains("x=\"170.0\""), "svg uses resolved x: {svg}");
    }

    #[test]
    fn enable_disable_preserves_geometry_and_converts_sizing() {
        // Freeform frame with offset children -> enable (defaults,
        // offsets cleared, dormant Fill activates) -> disable
        // (geometry preserved, Fill/Hug-leaf -> Fixed, Hug text kept).
        let mut a = rect(2, 50.0, 20.0);
        a.x = 130.0;
        a.y = 110.0;
        a.offset = Some(Point { x: 30.0, y: 10.0 });
        set_sizing(&mut a, AxisSizing::fill(50.0), AxisSizing::hug());
        let mut t = text(3, "abcd", 20.0);
        t.x = 200.0;
        t.y = 110.0;
        t.offset = Some(Point { x: 100.0, y: 10.0 });
        set_sizing(&mut t, AxisSizing::hug(), AxisSizing::hug());
        let mut frame = Node::new(1, NodeKind::Frame, "F".into(), 100.0, 100.0, 300.0, 80.0);
        frame.children = vec![a, t];
        let mut d = doc(vec![frame]);
        assert!(!d.is_managed(2));
        assert!(d.enable_auto_layout(1));
        assert!(!d.enable_auto_layout(1), "already auto");
        assert!(d.is_managed(2));
        assert_eq!(d.find(2).unwrap().offset, None);
        d.relayout_with(&FakeTextMeasurer);
        // Fill a: remaining 300-40(hug text) = 260; hug text 40x20.
        assert_eq!(geom(&d, 2), (100.0, 100.0, 260.0, 20.0));
        assert_eq!(geom(&d, 3), (360.0, 100.0, 40.0, 20.0));
        assert!(d.disable_auto_layout_with(1, &FakeTextMeasurer));
        assert!(!d.is_managed(2));
        assert_eq!(d.find(1).unwrap().layout, None);
        assert_eq!(d.find(2).unwrap().offset, Some(Point { x: 0.0, y: 0.0 }));
        assert_eq!(d.find(3).unwrap().offset, Some(Point { x: 260.0, y: 0.0 }));
        assert_eq!(d.find(2).unwrap().sizing.width.mode, SizeMode::Fixed);
        assert_eq!(d.find(2).unwrap().sizing.height.mode, SizeMode::Fixed);
        assert_eq!(d.find(3).unwrap().sizing.width.mode, SizeMode::Hug);
        // Geometry identical after relayout + save/load round-trip.
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!(geom(&d, 2), (100.0, 100.0, 260.0, 20.0));
        assert_eq!(geom(&d, 3), (360.0, 100.0, 40.0, 20.0));
        let back = Document::from_json(&d.to_json().unwrap()).unwrap();
        assert_eq!(
            back.find(3).unwrap().offset,
            Some(Point { x: 260.0, y: 0.0 })
        );
    }

    #[test]
    fn disable_fill_frame_basis_is_intrinsic_not_allocated() {
        // Managed Fill auto frame allocated 500 by outer, intrinsic
        // content 120: disable keeps Fill with basis 120 (§9).
        let mut inner = auto_frame(2, Axis::Horizontal, 500.0, 40.0, vec![rect(4, 120.0, 40.0)]);
        set_sizing(&mut inner, AxisSizing::fill(10.0), AxisSizing::fixed());
        let outer = auto_frame(1, Axis::Horizontal, 500.0, 40.0, vec![inner]);
        let mut d = doc(vec![outer]);
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!(geom(&d, 2).2, 500.0);
        assert!(d.disable_auto_layout_with(2, &FakeTextMeasurer));
        let inner = d.find(2).unwrap();
        assert_eq!(inner.layout, None);
        assert_eq!(inner.sizing.width.mode, SizeMode::Fill);
        assert_eq!(inner.sizing.width.basis, 120.0);
        assert_eq!(d.find(4).unwrap().offset, Some(Point { x: 0.0, y: 0.0 }));
    }

    #[test]
    fn disable_rejects_intrinsic_beyond_basis_domain() {
        // Two Fixed 750k children: intrinsic 1.5M > 1e6 basis domain,
        // disable rejected atomically (§9 named case).
        let mut frame = auto_frame(
            1,
            Axis::Horizontal,
            500.0,
            40.0,
            vec![rect(2, 750_000.0, 40.0), rect(3, 750_000.0, 40.0)],
        );
        set_sizing(&mut frame, AxisSizing::fill(10.0), AxisSizing::fixed());
        let mut d = doc(vec![frame]);
        d.relayout_with(&FakeTextMeasurer);
        let before = d.clone();
        assert!(!d.disable_auto_layout_with(1, &FakeTextMeasurer));
        assert_eq!(d, before, "no mutation on rejection");
    }

    #[test]
    fn sizing_selector_transitions_and_layout_validation() {
        let mut frame = auto_frame(1, Axis::Horizontal, 300.0, 80.0, vec![rect(2, 50.0, 20.0)]);
        frame.children[0].w = 50.0;
        let mut d = doc(vec![frame]);
        d.relayout_with(&FakeTextMeasurer);
        // Hug not offered for rectangle; Fill captures resolved basis.
        assert!(!d.set_sizing_mode(2, true, SizeMode::Hug));
        assert!(d.set_sizing_mode(2, true, SizeMode::Fill));
        assert_eq!(d.find(2).unwrap().sizing.width.basis, 50.0);
        assert!(!d.set_sizing_mode(2, true, SizeMode::Fill), "same mode");
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!(geom(&d, 2).2, 300.0);
        // Fill -> Fixed keeps resolved size as intent.
        assert!(d.set_sizing_mode(2, true, SizeMode::Fixed));
        assert_eq!(d.find(2).unwrap().w, 300.0);
        // Frame Hug allowed (auto frame); layout validation domain.
        assert!(d.set_sizing_mode(1, true, SizeMode::Hug));
        let mut layout = d.find(1).unwrap().layout.unwrap();
        layout.gap = -1.0;
        assert!(!d.set_auto_layout(1, layout));
        layout.gap = f32::NAN;
        assert!(!d.set_auto_layout(1, layout));
        layout.gap = 12.0;
        assert!(d.set_auto_layout(1, layout));
        assert!(!d.set_auto_layout(1, layout), "unchanged");
        assert!(!d.set_auto_layout(2, layout), "not an auto frame");
    }

    #[test]
    fn set_rect_intent_respects_ownership() {
        // Managed x/y kept, Fill w kept, Fixed h edited; freeform
        // child offset follows x/y edit.
        let mut a = rect(2, 50.0, 20.0);
        set_sizing(&mut a, AxisSizing::fill(50.0), AxisSizing::fixed());
        let frame = auto_frame(1, Axis::Horizontal, 300.0, 80.0, vec![a]);
        let mut free_child = rect(4, 30.0, 30.0);
        free_child.x = 130.0;
        free_child.y = 120.0;
        free_child.offset = Some(Point { x: 30.0, y: 20.0 });
        let mut free = Node::new(
            3,
            NodeKind::Frame,
            "Free".into(),
            100.0,
            100.0,
            200.0,
            100.0,
        );
        free.children = vec![free_child];
        let mut d = doc(vec![frame, free]);
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!(
            d.set_rect_axis_intent(2, RectAxis::X, 999.0),
            RectEdit::Rejected
        );
        assert_eq!(
            d.set_rect_axis_intent(2, RectAxis::W, 999.0),
            RectEdit::Rejected
        );
        assert_eq!(
            d.set_rect_axis_intent(2, RectAxis::H, 33.0),
            RectEdit::Changed
        );
        assert_eq!(geom(&d, 2), (0.0, 0.0, 300.0, 33.0));
        // Axis-specific: X edit preserves offset.y exactly and vice versa.
        assert_eq!(
            d.set_rect_axis_intent(4, RectAxis::X, 150.0),
            RectEdit::Changed
        );
        assert_eq!(d.find(4).unwrap().offset, Some(Point { x: 50.0, y: 20.0 }));
        assert_eq!(
            d.set_rect_axis_intent(4, RectAxis::Y, 140.0),
            RectEdit::Changed
        );
        assert_eq!(d.find(4).unwrap().offset, Some(Point { x: 50.0, y: 40.0 }));
        d.relayout_with(&FakeTextMeasurer);
        assert_eq!(geom(&d, 4), (150.0, 140.0, 30.0, 30.0));
        // Saturated cache: H-only edit must not reconstruct offset.x.
        let mut sat_child = rect(6, 30.0, 30.0);
        sat_child.x = 2e6; // saturated resolved cache
        sat_child.offset = Some(Point { x: 500.0, y: 20.0 });
        let mut sat = Node::new(5, NodeKind::Frame, "Sat".into(), 2e6, 0.0, 200.0, 100.0);
        sat.children = vec![sat_child];
        let mut d2 = doc(vec![sat]);
        assert_eq!(
            d2.set_rect_axis_intent(6, RectAxis::H, 44.0),
            RectEdit::Changed
        );
        assert_eq!(
            d2.find(6).unwrap().offset,
            Some(Point { x: 500.0, y: 20.0 })
        );
        // Out-of-domain derived offset rejected atomically.
        let before = d2.clone();
        assert_eq!(
            d2.set_rect_axis_intent(6, RectAxis::X, -100_000.0),
            RectEdit::Rejected
        );
        assert_eq!(d2, before);
    }
}
