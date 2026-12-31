//! Where a frame presents each growth row: its top offset, its height and its bottom feather
//! mask, per node index, from its stack's tracks.
use super::*;
use crate::runtime::types::AppendMotion;

impl<S: 'static> Runtime<S> {
    /// Fills `row_dy`, `row_h` and `row_mask` for this frame's nodes.
    pub(super) fn place_growth_rows(&mut self) {
        let (s, n_nodes) = (self.env.scale, self.nodes.len());
        self.row_dy.clear();
        self.row_dy.resize(n_nodes, 0.0);
        self.row_h.clear();
        self.row_h.resize(n_nodes, -1.0);
        self.row_mask.clear();
        self.row_mask.resize(n_nodes, -1.0);
        self.row_lifts.clear();
        for (cid, stack) in &mut self.stacks {
            let Some(&ci) = self.node_index.get(cid) else { continue };
            let Some(spec) = self.nodes[ci].growth.as_deref().copied() else { continue };
            let origin = self.virtuals.get(&self.nodes[ci].path).map_or(0.0, |v| v.before);
            self.row_dy[ci] = grid(origin, s);
            let mut y = stack.pad_top - origin;
            let mut append = None;
            let mut first_row = true;
            for id in &stack.order {
                let Some(g) = self.grows.get(id) else { continue };
                if !first_row { y += stack.gap; }
                first_row = false;
                let top_rel = stack.tops.get(id).copied().unwrap_or(0.0) - origin;
                let cur = y;
                if let Some(&ri) = self.node_index.get(id) {
                    self.row_dy[ri] = cur - top_rel;
                    self.row_h[ri] = g.h;
                    if self.nodes[ri].vis.append_duration > 0.0 { append = Some(ri); }
                    let withheld = if g.streaming { (self.nodes[ri].local.h - g.target).max(0.0) } else { 0.0 };
                    let rewrap = stack.pending_heights.contains_key(id) && self.nodes[ri].local.h > g.h + 0.01;
                    let overflows = spec.edge.overflow && (g.streaming || g.paced);
                    if spec.edge.clip && !overflows && (g.h < g.target - 0.01 || g.mask > 0.01 || withheld > 0.01 || rewrap || g.shutting_fold()) {
                        self.row_mask[ri] = g.mask.max(withheld.min(spec.edge.floor)).max(if rewrap { spec.edge.floor } else { 0.0 });
                    }
                    let lift = g.lift();
                    if lift > 0.0 {
                        self.row_lifts.push((ri, lift));
                    }
                }
                y = cur + g.h;
            }
            // The stack itself presents the rows' heights, which scrolling follows.
            self.row_h[ci] = y + stack.pad_bottom;
            for (id, dy) in stack.slides.shifts() {
                if let Some(&i) = self.node_index.get(&id) { self.row_dy[i] += dy; }
            }
            let Some(scroll) = self.nodes[ci].parent.and_then(|i| self.scrolls.get(&self.nodes[i].id))
                .filter(|s| matches!(s.mode, ScrollMode::Pinned)) else {
                    stack.append = None;
                    stack.previous_extent = None;
                    continue;
                };
            let previous = stack.previous_extent.replace((self.nodes[ci].local.w, scroll.max));
            let Some(ri) = append.filter(|_| !self.reduced_motion) else { stack.append = None; continue };
            let row = &self.nodes[ri];
            let height = self.row_h[ri];
            let track = stack.append.get_or_insert_with(|| AppendMotion {
                row: row.id, width: row.local.w, height, start: self.clock,
                // The first append can replace a status row. Ease only the net
                // growth, never the full row on mount, reflow or scroll return.
                lag: previous.filter(|&(width, _)| width == self.nodes[ci].local.w && !row.virtual_mount)
                    .map_or(0., |(_, old)| ((scroll.max - old) as f32).clamp(0., height.clamp(0., 80.))),
            });
            let duration = (row.vis.append_duration as f64).max((track.lag as f64 / 360.0).min(0.20));
            let mut lag = track.lag * (1.0 - ((self.clock - track.start) / duration).clamp(0.0, 1.0) as f32).powi(2);
            if track.row != row.id || track.width != row.local.w || track.height != height {
                let step = height - track.height;
                lag = if track.row == row.id && track.width == row.local.w && (0.0..=row.vis.append_limit).contains(&step) {
                    (lag + step).min(row.vis.append_limit)
                } else { 0.0 };
                *track = AppendMotion { row: row.id, width: row.local.w, height, start: self.clock, lag };
            }
            if lag < 0.25 { continue; }
            self.loops_active = true;
            // Take up free space first. Once pinned, undo just the portion
            // already scrolled, keeping the lower edge fixed at the composer.
            self.row_dy[ci] += lag.min(scroll.max as f32);
            self.row_h[ri] -= lag;
            for i in ri+1..n_nodes {
                let n = &self.nodes[i];
                // A trailing status row measures at the final height too. Carry
                // its subtree with this very same frame's reveal (not a second
                // spring), including while the scroll range first opens up.
                if n.parent == Some(ci) {
                    if n.vis.growth_bottom { self.row_dy[i] -= lag; }
                    break;
                }
                if n.parent.is_none_or(|p| p < ri) { break; }
                if n.vis.growth_bottom { self.row_dy[i] -= lag; }
                if n.vis.growth_fill { self.row_h[i] = (n.local.h - lag).max(0.0); }
            }
        }
        // A fold's lifted contents (`GrowTrack::hide_above`) draw that far up inside it, all but
        // the header it shuts under.
        for &(ri, lift) in &self.row_lifts {
            let mut k = ri + 1;
            while k < n_nodes && self.nodes[k].parent.is_some_and(|p| p >= ri) {
                if self.nodes[k].parent == Some(ri) { self.row_dy[k] -= lift; }
                k += 1;
            }
            let header = self.fold_headers.get(&self.nodes[ri].id).and_then(|p| self.path_ids.get(p)).and_then(|id| self.node_index.get(id));
            if let Some(&h) = header.filter(|&&h| h > ri && h < k) { self.row_dy[h] += lift; }
        }
        if !self.fold_headers.is_empty() {
            let lifted: Vec<NodeId> = self.row_lifts.iter().map(|&(ri, _)| self.nodes[ri].id).collect();
            self.fold_headers.retain(|id, _| lifted.contains(id));
        }
    }
}
