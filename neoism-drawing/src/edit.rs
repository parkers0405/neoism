//! Selection and direct-manipulation edits on a [`DrawPane`].
//!
//! These are pure, screen-agnostic operations (world coordinates in,
//! scene mutated). The interaction layer converts pointer events into
//! world coordinates via the [`Camera`](super::Camera) and drives a
//! gesture by snapshotting the scene at gesture-start and re-applying
//! an *absolute* transform on each move (so drags don't compound).

use super::geometry::Bounds;
use super::pane::{Camera, DrawPane};
use super::scene::{ShapeId, Vec2};

/// A selection-box manipulation handle. Eight for resize, one to rotate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
    Rotate,
}

impl Handle {
    /// The eight resize handles, in no particular order.
    pub const RESIZE: [Handle; 8] = [
        Handle::TopLeft,
        Handle::Top,
        Handle::TopRight,
        Handle::Right,
        Handle::BottomRight,
        Handle::Bottom,
        Handle::BottomLeft,
        Handle::Left,
    ];

    /// Default shape handles. Auto-height text uses Left/Right width handles.
    pub const CORNERS: [Handle; 4] = [
        Handle::TopLeft,
        Handle::TopRight,
        Handle::BottomRight,
        Handle::BottomLeft,
    ];

    /// World position of this handle on the given selection bounds.
    pub fn world_pos(self, b: Bounds) -> Vec2 {
        let c = b.center();
        match self {
            Handle::TopLeft => Vec2::new(b.min.x, b.min.y),
            Handle::Top => Vec2::new(c.x, b.min.y),
            Handle::TopRight => Vec2::new(b.max.x, b.min.y),
            Handle::Right => Vec2::new(b.max.x, c.y),
            Handle::BottomRight => Vec2::new(b.max.x, b.max.y),
            Handle::Bottom => Vec2::new(c.x, b.max.y),
            Handle::BottomLeft => Vec2::new(b.min.x, b.max.y),
            Handle::Left => Vec2::new(b.min.x, c.y),
            // The rotate handle floats above the top edge.
            Handle::Rotate => Vec2::new(c.x, b.min.y - ROTATE_OFFSET),
        }
    }

    /// The opposite point that stays fixed while this handle drags,
    /// plus which axes the drag scales.
    fn anchor(self, b: Bounds) -> (Vec2, bool, bool) {
        let c = b.center();
        match self {
            Handle::TopLeft => (Vec2::new(b.max.x, b.max.y), true, true),
            Handle::TopRight => (Vec2::new(b.min.x, b.max.y), true, true),
            Handle::BottomRight => (Vec2::new(b.min.x, b.min.y), true, true),
            Handle::BottomLeft => (Vec2::new(b.max.x, b.min.y), true, true),
            Handle::Top => (Vec2::new(c.x, b.max.y), false, true),
            Handle::Bottom => (Vec2::new(c.x, b.min.y), false, true),
            Handle::Left => (Vec2::new(b.max.x, c.y), true, false),
            Handle::Right => (Vec2::new(b.min.x, c.y), true, false),
            Handle::Rotate => (c, false, false),
        }
    }
}

/// World units the rotate handle sits above the selection's top edge.
const ROTATE_OFFSET: f32 = 28.0;

impl DrawPane {
    /// Topmost shape (last in z-order) hit by a world-space point.
    pub fn pick_top(&self, world: Vec2, tol: f32) -> Option<ShapeId> {
        self.scene
            .shapes
            .iter()
            .rev()
            .find(|s| {
                if matches!(s.kind, super::scene::ShapeKind::Text { .. }) {
                    self.shape_bounds(s).contains(world, tol)
                } else {
                    s.hit_select(world, tol)
                }
            })
            .map(|s| s.id)
    }

    /// Click selection. `additive` toggles membership (shift-click).
    /// Returns whether a shape was hit.
    pub fn select_at(&mut self, world: Vec2, tol: f32, additive: bool) -> bool {
        match self.pick_top(world, tol) {
            Some(id) => {
                if additive {
                    if let Some(pos) = self.selection.iter().position(|s| *s == id) {
                        self.selection.remove(pos);
                    } else {
                        self.selection.push(id);
                    }
                } else if !self.selection.contains(&id) {
                    self.selection = vec![id];
                }
                true
            }
            None => {
                if !additive {
                    self.selection.clear();
                }
                false
            }
        }
    }

    pub fn select_all(&mut self) {
        self.selection = self.scene.shapes.iter().map(|s| s.id).collect();
    }

    /// Select every shape whose bounds intersect the world-space rect
    /// `a`–`b` (the marquee). Replaces the current selection.
    pub fn select_in_rect(&mut self, a: Vec2, b: Vec2) {
        let (min_x, max_x) = (a.x.min(b.x), a.x.max(b.x));
        let (min_y, max_y) = (a.y.min(b.y), a.y.max(b.y));
        self.selection = self
            .scene
            .shapes
            .iter()
            .filter(|s| {
                let bd = self.shape_bounds(s);
                bd.min.x <= max_x
                    && bd.max.x >= min_x
                    && bd.min.y <= max_y
                    && bd.max.y >= min_y
            })
            .map(|s| s.id)
            .collect();
    }

    pub fn clear_selection(&mut self) {
        self.selection.clear();
    }

    pub fn has_selection(&self) -> bool {
        !self.selection.is_empty()
    }

    /// Copy the selected shapes into the pane clipboard.
    pub fn copy_selection(&mut self) -> bool {
        let copied: Vec<_> = self
            .scene
            .shapes
            .iter()
            .filter(|s| self.selection.contains(&s.id))
            .cloned()
            .collect();
        if copied.is_empty() {
            return false;
        }
        self.clipboard = copied;
        true
    }

    /// Paste clipboard shapes with fresh ids, offset so they don't sit
    /// exactly atop the originals, then select them.
    pub fn paste(&mut self) -> bool {
        if self.clipboard.is_empty() {
            return false;
        }
        self.checkpoint();
        const OFFSET: Vec2 = Vec2 { x: 16.0, y: 16.0 };
        let mut next = self.scene.next_id().0;
        let mut new_ids = Vec::new();
        let clones: Vec<_> = self.clipboard.clone();
        for mut shape in clones {
            shape.id = ShapeId(next);
            next += 1;
            shape.kind.translate(OFFSET);
            new_ids.push(shape.id);
            self.scene.shapes.push(shape);
        }
        self.selection = new_ids;
        self.dirty = true;
        true
    }

    /// Clone the selection in place (copy + paste in one step, Ctrl+D).
    pub fn duplicate_selection(&mut self) -> bool {
        self.copy_selection() && self.paste()
    }

    /// Combined world-space bounds of the current selection.
    pub fn selection_bounds(&self) -> Option<Bounds> {
        let mut acc: Option<Bounds> = None;
        for s in &self.scene.shapes {
            if self.selection.contains(&s.id) {
                let b = self.shape_bounds(s);
                acc = Some(match acc {
                    Some(a) => a.union(b),
                    None => b,
                });
            }
        }
        acc
    }

    /// Move every selected shape by `delta` (world space).
    pub fn translate_selection(&mut self, delta: Vec2) {
        if delta.x == 0.0 && delta.y == 0.0 {
            return;
        }
        for s in &mut self.scene.shapes {
            if self.selection.contains(&s.id) {
                s.kind.translate(delta);
            }
        }
        self.dirty = true;
    }

    /// Scale every selected shape about `anchor`.
    pub fn scale_selection(&mut self, anchor: Vec2, sx: f32, sy: f32) {
        if !sx.is_finite() || !sy.is_finite() {
            return;
        }
        for s in &mut self.scene.shapes {
            if self.selection.contains(&s.id) {
                if let super::scene::ShapeKind::Text { width, .. } = &mut s.kind {
                    if width.is_none() {
                        *width = self.text_dims.get(&s.id).map(|size| size.x);
                    }
                }
                s.kind.scale(anchor, sx, sy);
            }
        }
        self.dirty = true;
    }

    /// Resize the selection by dragging `handle`. `start_bounds` is the
    /// selection's bounds at gesture start; `pointer` is the current
    /// pointer in world space. Apply this to a gesture-start *snapshot*
    /// of the scene each move so it doesn't compound.
    pub fn resize_selection(
        &mut self,
        handle: Handle,
        start_bounds: Bounds,
        pointer: Vec2,
    ) {
        let (anchor, active_x, active_y) = handle.anchor(start_bounds);
        if self.selection.len() == 1 {
            let id = self.selection[0];
            if let Some(shape) = self.scene.shapes.iter_mut().find(|shape| shape.id == id)
            {
                if let super::scene::ShapeKind::Text { x, y, width, .. } = &mut shape.kind
                {
                    if active_x {
                        let left_handle = matches!(
                            handle,
                            Handle::Left | Handle::TopLeft | Handle::BottomLeft
                        );
                        let new_width = if left_handle {
                            start_bounds.max.x - pointer.x
                        } else {
                            pointer.x - start_bounds.min.x
                        }
                        .max(16.0);
                        *width = Some(new_width);
                        *x = if left_handle {
                            start_bounds.max.x - new_width
                        } else {
                            start_bounds.min.x
                        };
                    }
                    *y = start_bounds.min.y;
                    self.dirty = true;
                    return;
                }
            }
        }
        let start = handle.world_pos(start_bounds);
        let factor = |on: bool, p: f32, h: f32, a: f32| -> f32 {
            if !on {
                return 1.0;
            }
            let denom = h - a;
            if denom.abs() < f32::EPSILON {
                1.0
            } else {
                (p - a) / denom
            }
        };
        let sx = factor(active_x, pointer.x, start.x, anchor.x);
        let sy = factor(active_y, pointer.y, start.y, anchor.y);
        self.scale_selection(anchor, sx, sy);
    }

    pub fn selection_handle_positions(
        &self,
        camera: &Camera,
    ) -> Vec<(Handle, Vec2)> {
        let Some(bounds) = self.selection_bounds() else {
            return Vec::new();
        };
        let text_only = self.selection.len() == 1
            && self.scene.shapes.iter().any(|shape| {
                self.selection.contains(&shape.id)
                    && matches!(shape.kind, super::scene::ShapeKind::Text { .. })
            });
        let handles: &[Handle] = if text_only {
            &[Handle::Left, Handle::Right]
        } else {
            &Handle::CORNERS
        };
        handles
            .iter()
            .copied()
            .map(|handle| {
                let world = handle.world_pos(bounds);
                let mut point = camera.world_to_screen(world);
                point.x += if world.x == bounds.min.x {
                    -2.0
                } else if world.x == bounds.max.x {
                    2.0
                } else {
                    0.0
                };
                point.y += if world.y == bounds.min.y {
                    -2.0
                } else if world.y == bounds.max.y {
                    2.0
                } else {
                    0.0
                };
                (handle, point)
            })
            .collect()
    }

    /// Hit-test the selection handles in *screen* space. `half_px` is
    /// half the handle's clickable square size in screen pixels.
    pub fn hit_handle(
        &self,
        screen: Vec2,
        camera: &Camera,
        half_px: f32,
    ) -> Option<Handle> {
        self.selection_handle_positions(camera)
            .into_iter()
            .find_map(|(handle, point)| {
                ((screen.x - point.x).abs() <= half_px
                    && (screen.y - point.y).abs() <= half_px)
                    .then_some(handle)
            })
    }
}
