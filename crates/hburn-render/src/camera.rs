//! View transform for the 2D canvas.

use hburn_geom::{Point, Rect, Vec2};

/// Maps between millimetres on the bed and pixels on screen.
///
/// There is no rotation: a laser bed is viewed square-on, always. That keeps
/// the transform to a scale plus a translation, which the vertex shader can
/// apply with a multiply-add instead of a matrix.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    /// World point currently at the centre of the viewport, in millimetres.
    pub center: Point,
    /// Zoom level, in device pixels per millimetre.
    pub px_per_mm: f64,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            center: Point::new(200.0, 150.0),
            px_per_mm: 2.0,
        }
    }
}

/// Zoom limits. Below the minimum the bed is a speck; above the maximum `f32`
/// precision in the vertex buffer starts to show as jitter.
pub const MIN_PX_PER_MM: f64 = 0.05;
pub const MAX_PX_PER_MM: f64 = 400.0;

impl Camera {
    /// World position corresponding to a screen offset from the viewport centre.
    ///
    /// Screen Y grows downward, world Y grows upward, hence the negation.
    #[must_use]
    pub fn screen_to_world(&self, offset_from_center_px: Vec2) -> Point {
        Point::new(
            self.center.x + offset_from_center_px.x / self.px_per_mm,
            self.center.y - offset_from_center_px.y / self.px_per_mm,
        )
    }

    /// Screen offset from the viewport centre for a world position.
    #[must_use]
    pub fn world_to_screen(&self, world: Point) -> Vec2 {
        Vec2::new(
            (world.x - self.center.x) * self.px_per_mm,
            (self.center.y - world.y) * self.px_per_mm,
        )
    }

    /// Pan by a screen-space drag delta.
    pub fn pan_by_screen(&mut self, delta_px: Vec2) {
        self.center.x -= delta_px.x / self.px_per_mm;
        self.center.y += delta_px.y / self.px_per_mm;
    }

    /// Zoom by `factor`, holding the world point under `anchor` fixed.
    ///
    /// Anchoring is what makes scroll-wheel zoom feel right: the geometry under
    /// the pointer stays put instead of sliding away.
    pub fn zoom_at(&mut self, factor: f64, anchor_from_center_px: Vec2) {
        let before = self.screen_to_world(anchor_from_center_px);
        self.px_per_mm = (self.px_per_mm * factor).clamp(MIN_PX_PER_MM, MAX_PX_PER_MM);
        let after = self.screen_to_world(anchor_from_center_px);
        self.center.x += before.x - after.x;
        self.center.y += before.y - after.y;
    }

    /// Frame `bounds` within a viewport of the given pixel size, with margin.
    pub fn fit(&mut self, bounds: Rect, viewport_px: Vec2, margin: f64) {
        self.center = Point::new((bounds.x0 + bounds.x1) / 2.0, (bounds.y0 + bounds.y1) / 2.0);
        let w = (bounds.x1 - bounds.x0).max(f64::EPSILON);
        let h = (bounds.y1 - bounds.y0).max(f64::EPSILON);
        if viewport_px.x > 0.0 && viewport_px.y > 0.0 {
            let scale = (viewport_px.x / w).min(viewport_px.y / h) * margin;
            self.px_per_mm = scale.clamp(MIN_PX_PER_MM, MAX_PX_PER_MM);
        }
    }

    /// World-space rectangle currently visible in a viewport of this size.
    #[must_use]
    pub fn visible_rect(&self, viewport_px: Vec2) -> Rect {
        let half_w = viewport_px.x / 2.0 / self.px_per_mm;
        let half_h = viewport_px.y / 2.0 / self.px_per_mm;
        Rect::new(
            self.center.x - half_w,
            self.center.y - half_h,
            self.center.x + half_w,
            self.center.y + half_h,
        )
    }

    /// Pack into the shader uniform for a viewport of `viewport_px` device pixels.
    ///
    /// `clip = world * scale + offset`, with clip Y already up, matching world.
    #[must_use]
    pub fn uniform(&self, viewport_px: Vec2) -> CameraUniform {
        let sx = 2.0 * self.px_per_mm / viewport_px.x.max(1.0);
        let sy = 2.0 * self.px_per_mm / viewport_px.y.max(1.0);
        CameraUniform {
            scale: [sx as f32, sy as f32],
            offset: [(-self.center.x * sx) as f32, (-self.center.y * sy) as f32],
        }
    }
}

/// GPU-side camera, matching the `Camera` uniform block in `shader.wgsl`.
///
/// Two `vec2<f32>` is exactly 16 bytes, satisfying the uniform buffer alignment
/// rule without explicit padding.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct CameraUniform {
    pub scale: [f32; 2],
    pub offset: [f32; 2],
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn screen_world_round_trip() {
        let cam = Camera {
            center: Point::new(100.0, 50.0),
            px_per_mm: 3.5,
        };
        let offset = Vec2::new(120.0, -80.0);
        let world = cam.screen_to_world(offset);
        let back = cam.world_to_screen(world);
        assert!(approx(back.x, offset.x) && approx(back.y, offset.y));
    }

    #[test]
    fn screen_y_is_inverted_relative_to_world() {
        let cam = Camera {
            center: Point::new(0.0, 0.0),
            px_per_mm: 1.0,
        };
        // Moving down the screen must decrease world Y.
        assert!(cam.screen_to_world(Vec2::new(0.0, 10.0)).y < 0.0);
    }

    #[test]
    fn zoom_keeps_the_anchor_point_fixed() {
        let mut cam = Camera {
            center: Point::new(150.0, 100.0),
            px_per_mm: 2.0,
        };
        let anchor = Vec2::new(200.0, -140.0);
        let before = cam.screen_to_world(anchor);
        cam.zoom_at(1.8, anchor);
        let after = cam.screen_to_world(anchor);
        assert!(
            approx(before.x, after.x) && approx(before.y, after.y),
            "point under cursor drifted: {before:?} -> {after:?}"
        );
    }

    #[test]
    fn zoom_is_clamped_at_both_ends() {
        let mut cam = Camera::default();
        for _ in 0..200 {
            cam.zoom_at(2.0, Vec2::new(0.0, 0.0));
        }
        assert!(cam.px_per_mm <= MAX_PX_PER_MM);
        for _ in 0..400 {
            cam.zoom_at(0.5, Vec2::new(0.0, 0.0));
        }
        assert!(cam.px_per_mm >= MIN_PX_PER_MM);
    }

    #[test]
    fn pan_moves_world_opposite_to_drag() {
        let mut cam = Camera {
            center: Point::new(0.0, 0.0),
            px_per_mm: 2.0,
        };
        // Dragging the canvas right brings smaller X into view.
        cam.pan_by_screen(Vec2::new(20.0, 0.0));
        assert!(approx(cam.center.x, -10.0));
    }

    #[test]
    fn fit_centres_and_scales_to_bounds() {
        let mut cam = Camera::default();
        cam.fit(
            Rect::new(0.0, 0.0, 400.0, 300.0),
            Vec2::new(800.0, 600.0),
            0.9,
        );
        assert!(approx(cam.center.x, 200.0) && approx(cam.center.y, 150.0));
        assert!(approx(cam.px_per_mm, 1.8));
    }

    #[test]
    fn uniform_maps_viewport_corners_to_clip_space() {
        let cam = Camera {
            center: Point::new(100.0, 100.0),
            px_per_mm: 2.0,
        };
        let viewport = Vec2::new(800.0, 600.0);
        let u = cam.uniform(viewport);

        // The camera centre must land at clip-space origin.
        let cx = (100.0f32).mul_add(u.scale[0], u.offset[0]);
        let cy = (100.0f32).mul_add(u.scale[1], u.offset[1]);
        assert!(cx.abs() < 1e-5 && cy.abs() < 1e-5);

        // The right edge of the viewport is 200mm from centre at 2px/mm.
        let right = (300.0f32).mul_add(u.scale[0], u.offset[0]);
        assert!((right - 1.0).abs() < 1e-5);
    }

    #[test]
    fn visible_rect_matches_zoom() {
        let cam = Camera {
            center: Point::new(0.0, 0.0),
            px_per_mm: 2.0,
        };
        let r = cam.visible_rect(Vec2::new(800.0, 600.0));
        assert!(approx(r.x0, -200.0) && approx(r.x1, 200.0));
        assert!(approx(r.y0, -150.0) && approx(r.y1, 150.0));
    }
}
