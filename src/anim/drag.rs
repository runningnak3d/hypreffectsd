// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! `drag` — the cloth that follows a dragged window (`dragcloth`): the
//! capture on a solved sheet, lit like hyprimate's. The chain in
//! `wayland.rs` tells the sheet where the window is each frame and
//! hides the real one; this module only draws.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use super::dragcloth::{project_into, DragCloth, Sheet, WinBox};
use super::Animation;
use crate::gpu::{ClothUniforms, DrawOp};

/// Every drag effect, by the name the config and the socket use.
pub const DRAG_EFFECTS: &[&str] = &["cloth"];

/// A cloth shared between the animation (which draws it) and the chain
/// (which feeds it the window's place).
pub type Shared = Rc<RefCell<DragCloth>>;

/// The picture on the cloth, shared too: the daemon keeps the window's
/// live frames coming into it (`live.rs`), and can give the cloth one
/// of a new size when the window changes size under it.
pub type Picture = Rc<RefCell<wgpu::Texture>>;

/// The drag cloth over one window.
pub struct DragAnim {
    picture: Picture,
    /// The picture this frame shows — a handle taken out of `picture`
    /// at the top of the frame, for the `DrawOp` to borrow.
    shown: Option<wgpu::Texture>,
    cloth: Shared,
    shading: f32,
    shine: f32,
    /// Logical to buffer pixels.
    scale: f32,
    /// The overlay, in buffer pixels.
    buffer: [f32; 2],
    sheet: Sheet,
    last: Option<Duration>,
    /// `preview drag-cloth`: the window is not moving, so the sheet
    /// follows a scripted path around its resting place instead.
    script: Option<Box<dyn Fn(Duration) -> WinBox>>,
    /// The bars the sheet stays under, in buffer pixels (x, y, w, h).
    bars: [[f32; 4]; 2],
    /// When the loop ends it: the backstop for a drag, the requested
    /// length for a scripted preview.
    deadline: Duration,
}

impl DragAnim {
    pub fn new(
        picture: Picture,
        cloth: Shared,
        shading: f64,
        shine: f64,
        scale: f32,
        buffer: [f32; 2],
        bars: [[f32; 4]; 2],
    ) -> Self {
        DragAnim {
            picture,
            shown: None,
            cloth,
            shading: shading as f32,
            shine: shine as f32,
            scale,
            buffer,
            sheet: Sheet { vertices: Vec::new(), indices: Vec::new() },
            last: None,
            script: None,
            bars,
            deadline: Duration::from_secs(600),
        }
    }

    /// Follow a scripted box (the window's place at `elapsed`) instead
    /// of a real window, for exactly `duration`.
    pub fn scripted(mut self, path: Box<dyn Fn(Duration) -> WinBox>, duration: Duration) -> Self {
        self.script = Some(path);
        self.deadline = duration;
        self
    }
}

impl Animation for DragAnim {
    /// For a drag, a backstop: the chain ends it when the drag ends —
    /// this only bounds a runaway. For a scripted preview, its length.
    /// (The preview's first version ran to the backstop: ten minutes of
    /// a flat sheet over the focused window, and the drag watch stood
    /// down the whole time.)
    fn duration(&self) -> Duration {
        self.deadline
    }

    fn animated(&self) -> bool {
        true
    }

    fn frame<'a>(&'a mut self, ops: &mut Vec<DrawOp<'a>>, elapsed: Duration) -> bool {
        let dt = match self.last {
            Some(t) => elapsed.saturating_sub(t),
            None => Duration::ZERO,
        };
        self.last = Some(elapsed);
        if let Some(path) = &self.script {
            let box_ = path(elapsed);
            self.cloth.borrow_mut().update_movement(box_);
        }
        if !elapsed.is_zero() {
            // `false` = the sheet went flat and settled. That is not the
            // drag's end (a hand can hold still): the chain decides, and
            // until then the flat sheet stands in for the window.
            let _ = self.cloth.borrow_mut().advance(dt.as_secs_f64());
        }
        let world = self.cloth.borrow().sample_vertices().0;
        project_into(&world, &mut self.sheet);
        let window = self.cloth.borrow().window();
        let s = self.scale;
        // A handle, not a borrow: the `DrawOp` must outlive the guard.
        self.shown = Some(self.picture.borrow().clone());
        let Some(texture) = self.shown.as_ref() else { return true };
        ops.push(DrawOp::Clear([0.0; 4]));
        ops.push(DrawOp::Cloth {
            texture,
            uniforms: ClothUniforms {
                window: [
                    window.x as f32 * s,
                    window.y as f32 * s,
                    window.w as f32 * s,
                    window.h as f32 * s,
                ],
                buffer: [self.buffer[0], self.buffer[1], self.shading, self.shine],
                bar_a: self.bars[0],
                bar_b: self.bars[1],
            },
            vertices: &self.sheet.vertices,
            indices: &self.sheet.indices,
        });
        true
    }
}
