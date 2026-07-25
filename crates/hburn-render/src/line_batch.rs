//! CPU-side line geometry accumulation.
//!
//! Everything on the canvas that is not a filled region — the bed outline, the
//! grid, rulers, selection handles, and later the toolpath preview — is a line
//! list. Batching it all into one vertex buffer means one draw call regardless
//! of how much is on screen.

use hburn_geom::{Point, Polyline, Rect};

/// A single vertex: world position in millimetres, plus a linear RGBA colour.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub position: [f32; 2],
    pub color: [f32; 4],
}

impl Vertex {
    #[must_use]
    pub fn new(p: Point, color: [f32; 4]) -> Self {
        Self {
            position: [p.x as f32, p.y as f32],
            color,
        }
    }

    /// Vertex attributes, hoisted to an associated const so the slice in
    /// [`Vertex::layout`] borrows from `'static` rather than a temporary.
    const ATTRIBUTES: [wgpu::VertexAttribute; 2] =
        wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x4];

    /// Vertex buffer layout matching the inputs in `shader.wgsl`.
    #[must_use]
    pub const fn layout() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Self>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &Self::ATTRIBUTES,
        }
    }
}

/// An accumulating list of line segments, drawn as a `LineList`.
#[derive(Debug, Clone, Default)]
pub struct LineBatch {
    pub vertices: Vec<Vertex>,
}

impl LineBatch {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            vertices: Vec::new(),
        }
    }

    /// Drop all geometry, keeping the allocation for the next frame.
    pub fn clear(&mut self) {
        self.vertices.clear();
    }

    /// Whether nothing has been added.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.vertices.is_empty()
    }

    /// Number of vertices, i.e. twice the segment count.
    #[must_use]
    pub fn len(&self) -> usize {
        self.vertices.len()
    }

    /// Add one segment.
    pub fn line(&mut self, a: Point, b: Point, color: [f32; 4]) {
        self.vertices.push(Vertex::new(a, color));
        self.vertices.push(Vertex::new(b, color));
    }

    /// Add the four sides of an axis-aligned rectangle.
    pub fn rect(&mut self, r: Rect, color: [f32; 4]) {
        let (a, b, c, d) = (
            Point::new(r.x0, r.y0),
            Point::new(r.x1, r.y0),
            Point::new(r.x1, r.y1),
            Point::new(r.x0, r.y1),
        );
        self.line(a, b, color);
        self.line(b, c, color);
        self.line(c, d, color);
        self.line(d, a, color);
    }

    /// Add every segment of a polyline, including its closing segment.
    pub fn polyline(&mut self, poly: &Polyline, color: [f32; 4]) {
        for (a, b) in poly.segments() {
            self.line(a, b, color);
        }
    }

    /// Add a crosshair of the given world-space arm length.
    pub fn cross(&mut self, at: Point, arm: f64, color: [f32; 4]) {
        self.line(
            Point::new(at.x - arm, at.y),
            Point::new(at.x + arm, at.y),
            color,
        );
        self.line(
            Point::new(at.x, at.y - arm),
            Point::new(at.x, at.y + arm),
            color,
        );
    }

    /// Add a closed circle approximated by `segments` chords.
    ///
    /// The caller picks the segment count because the right number depends on
    /// how large the circle is on screen, which this layer does not know.
    pub fn circle(&mut self, center: Point, radius: f64, segments: usize, color: [f32; 4]) {
        if radius <= 0.0 || segments < 3 {
            return;
        }
        let step = std::f64::consts::TAU / segments as f64;
        let point_at = |i: usize| {
            let angle = step * i as f64;
            Point::new(
                radius.mul_add(angle.cos(), center.x),
                radius.mul_add(angle.sin(), center.y),
            )
        };
        for i in 0..segments {
            self.line(point_at(i), point_at((i + 1) % segments), color);
        }
    }

    /// Add an axis-aligned grid covering `area` at `spacing` millimetres.
    ///
    /// Lines are placed on absolute multiples of `spacing` rather than relative
    /// to the visible area, so the grid stays locked to the bed while panning
    /// instead of crawling. Returns without doing anything if the spacing would
    /// produce an unreasonable number of lines — that guards against a
    /// pathological zoom level trying to allocate millions of vertices.
    pub fn grid(&mut self, area: Rect, spacing: f64, color: [f32; 4]) {
        const MAX_LINES_PER_AXIS: f64 = 4096.0;

        if !(spacing.is_finite() && spacing > 0.0) {
            return;
        }
        let width = area.x1 - area.x0;
        let height = area.y1 - area.y0;
        if width / spacing > MAX_LINES_PER_AXIS || height / spacing > MAX_LINES_PER_AXIS {
            return;
        }

        let first_x = (area.x0 / spacing).ceil() * spacing;
        let mut x = first_x;
        while x <= area.x1 {
            self.line(Point::new(x, area.y0), Point::new(x, area.y1), color);
            x += spacing;
        }

        let first_y = (area.y0 / spacing).ceil() * spacing;
        let mut y = first_y;
        while y <= area.y1 {
            self.line(Point::new(area.x0, y), Point::new(area.x1, y), color);
            y += spacing;
        }
    }

    /// Raw bytes for upload to a vertex buffer.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        bytemuck::cast_slice(&self.vertices)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHITE: [f32; 4] = [1.0, 1.0, 1.0, 1.0];

    #[test]
    fn rect_emits_four_segments() {
        let mut b = LineBatch::new();
        b.rect(Rect::new(0.0, 0.0, 10.0, 10.0), WHITE);
        assert_eq!(b.len(), 8);
    }

    #[test]
    fn closed_polyline_includes_closing_segment() {
        let mut b = LineBatch::new();
        let poly = Polyline::from_points(
            [
                Point::new(0.0, 0.0),
                Point::new(10.0, 0.0),
                Point::new(10.0, 10.0),
            ],
            true,
        );
        b.polyline(&poly, WHITE);
        assert_eq!(b.len(), 6, "3 segments incl. closing");
    }

    #[test]
    fn grid_lines_land_on_absolute_multiples() {
        let mut b = LineBatch::new();
        // An area deliberately not aligned to the spacing.
        b.grid(Rect::new(3.0, 3.0, 27.0, 27.0), 10.0, WHITE);
        let xs: Vec<f32> = b
            .vertices
            .chunks_exact(2)
            .filter(|s| (s[0].position[0] - s[1].position[0]).abs() < 1e-6)
            .map(|s| s[0].position[0])
            .collect();
        assert_eq!(xs, vec![10.0, 20.0], "grid must snap to world multiples");
    }

    #[test]
    fn grid_does_not_crawl_when_panning() {
        // Grid lines must sit at absolute world multiples of the spacing, never
        // at an offset relative to the viewport. Otherwise the grid appears to
        // slide against the bed as the user pans, which reads as the *artwork*
        // moving and makes the canvas feel unanchored.
        //
        // Note this is not "both framings emit the same line count" — different
        // regions legitimately contain different numbers of lines. The
        // invariant is where the lines land.
        let spacing = 25.0;
        for offset in [0.0, 0.5, 7.3, -13.9, 24.99] {
            let mut batch = LineBatch::new();
            batch.grid(
                Rect::new(offset, offset, offset + 100.0, offset + 100.0),
                spacing,
                WHITE,
            );
            for seg in batch.vertices.chunks_exact(2) {
                let vertical = (seg[0].position[0] - seg[1].position[0]).abs() < 1e-6;
                let coord = f64::from(if vertical {
                    seg[0].position[0]
                } else {
                    seg[0].position[1]
                });
                let residue = (coord / spacing - (coord / spacing).round()).abs();
                assert!(
                    residue < 1e-5,
                    "grid line at {coord} is not a multiple of {spacing} (offset {offset})"
                );
            }
        }
    }

    #[test]
    fn grid_covers_the_requested_area() {
        let mut batch = LineBatch::new();
        batch.grid(Rect::new(0.0, 0.0, 100.0, 100.0), 25.0, WHITE);
        let xs: Vec<f32> = batch
            .vertices
            .chunks_exact(2)
            .filter(|s| (s[0].position[0] - s[1].position[0]).abs() < 1e-6)
            .map(|s| s[0].position[0])
            .collect();
        assert_eq!(xs, vec![0.0, 25.0, 50.0, 75.0, 100.0]);
    }

    #[test]
    fn grid_refuses_pathological_spacing() {
        let mut b = LineBatch::new();
        b.grid(Rect::new(0.0, 0.0, 1000.0, 1000.0), 0.0001, WHITE);
        assert!(b.is_empty(), "must not allocate millions of vertices");

        b.grid(Rect::new(0.0, 0.0, 100.0, 100.0), -5.0, WHITE);
        b.grid(Rect::new(0.0, 0.0, 100.0, 100.0), f64::NAN, WHITE);
        assert!(b.is_empty());
    }

    #[test]
    fn vertex_is_tightly_packed_for_the_gpu() {
        assert_eq!(std::mem::size_of::<Vertex>(), 24);
        let mut b = LineBatch::new();
        b.line(Point::new(0.0, 0.0), Point::new(1.0, 1.0), WHITE);
        assert_eq!(b.as_bytes().len(), 48);
    }

    #[test]
    fn clear_keeps_capacity() {
        let mut b = LineBatch::new();
        b.grid(Rect::new(0.0, 0.0, 100.0, 100.0), 1.0, WHITE);
        let cap = b.vertices.capacity();
        b.clear();
        assert!(b.is_empty());
        assert_eq!(b.vertices.capacity(), cap);
    }
}
