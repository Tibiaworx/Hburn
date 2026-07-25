//! The vertical tool strip down the left edge.
//!
//! Icons rather than words: the strip is glanced at constantly and read almost
//! never, and a column of text buttons costs four times the width for the same
//! information.
//!
//! Every icon is drawn, not typeset. egui's bundled fonts have arbitrary
//! coverage — the first attempt at an icon row shipped as six blank squares —
//! and these shapes are geometry anyway, so drawing them is both more reliable
//! and more literal: the rectangle tool's icon *is* a rectangle.

use crate::app::ToolId;
use crate::shape_tool::ShapeKind;

/// Width of the strip, and the size of a button within it.
const BUTTON: f32 = 34.0;

/// Draw the strip and return the tool the user picked, if they picked one.
pub fn ui(ui: &mut egui::Ui, active: ToolId) -> Option<ToolId> {
    let mut picked = None;

    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        for (id, hint) in [
            (ToolId::Select, "Select and transform. Esc returns here."),
            (
                ToolId::Shape(ShapeKind::Rectangle),
                ShapeKind::Rectangle.hint(),
            ),
            (ToolId::Shape(ShapeKind::Ellipse), ShapeKind::Ellipse.hint()),
            (ToolId::Shape(ShapeKind::Polygon), ShapeKind::Polygon.hint()),
            (ToolId::Text, "Click the canvas to place text."),
        ] {
            if button(ui, id, active == id, hint) {
                picked = Some(id);
            }
        }
    });

    picked
}

/// One icon button. Returns whether it was clicked.
fn button(ui: &mut egui::Ui, id: ToolId, active: bool, hint: &str) -> bool {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(BUTTON, BUTTON), egui::Sense::click());

    if ui.is_rect_visible(rect) {
        let visuals = ui.style().interact_selectable(&response, active);
        let painter = ui.painter();
        painter.rect_filled(rect, visuals.corner_radius, visuals.weak_bg_fill);
        if active {
            // A selected tool has to be obvious from the corner of the eye —
            // drawing with the wrong tool is only ever noticed afterwards.
            painter.rect_stroke(
                rect,
                visuals.corner_radius,
                egui::Stroke::new(1.5, visuals.fg_stroke.color),
                egui::StrokeKind::Inside,
            );
        }
        draw_icon(painter, rect.shrink(9.0), id, visuals.fg_stroke.color);
    }

    response
        .on_hover_text(format!("{}\n{hint}", label(id)))
        .clicked()
}

fn label(id: ToolId) -> &'static str {
    match id {
        ToolId::Select => "Select",
        ToolId::Shape(kind) => kind.label(),
        ToolId::Text => "Text",
    }
}

/// Paint the glyph for `id` inside `area`.
fn draw_icon(painter: &egui::Painter, area: egui::Rect, id: ToolId, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.4, color);

    match id {
        ToolId::Select => {
            // A pointer arrow, filled so it reads as a cursor rather than as
            // another outlined shape.
            let (l, t, w, h) = (area.left(), area.top(), area.width(), area.height());
            painter.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(l + w * 0.18, t),
                    egui::pos2(l + w * 0.18, t + h * 0.86),
                    egui::pos2(l + w * 0.42, t + h * 0.62),
                    egui::pos2(l + w * 0.62, t + h * 1.0),
                    egui::pos2(l + w * 0.76, t + h * 0.9),
                    egui::pos2(l + w * 0.56, t + h * 0.54),
                    egui::pos2(l + w * 0.86, t + h * 0.5),
                ],
                color,
                egui::Stroke::NONE,
            ));
        }

        ToolId::Shape(ShapeKind::Rectangle) => {
            painter.rect_stroke(area, 0.0, stroke, egui::StrokeKind::Middle);
        }

        ToolId::Shape(ShapeKind::Ellipse) => {
            painter.circle_stroke(area.center(), area.width().min(area.height()) / 2.0, stroke);
        }

        ToolId::Shape(ShapeKind::Polygon) => {
            // The same construction the tool uses: a vertex at the top, going
            // round. The icon is literally what the tool draws.
            let radius = area.width().min(area.height()) / 2.0;
            let centre = area.center();
            let points: Vec<egui::Pos2> = (0..5)
                .map(|i| {
                    let angle =
                        std::f32::consts::TAU * (i as f32) / 5.0 - std::f32::consts::FRAC_PI_2;
                    egui::pos2(
                        radius.mul_add(angle.cos(), centre.x),
                        radius.mul_add(angle.sin(), centre.y),
                    )
                })
                .collect();
            painter.add(egui::Shape::closed_line(points, stroke));
        }

        ToolId::Text => {
            // A capital A in three strokes. Drawn rather than typeset for the
            // same reason as the rest, and it stays crisp at any DPI.
            let (l, t, w, h) = (area.left(), area.top(), area.width(), area.height());
            let apex = egui::pos2(l + w * 0.5, t);
            painter.line_segment([apex, egui::pos2(l + w * 0.1, t + h)], stroke);
            painter.line_segment([apex, egui::pos2(l + w * 0.9, t + h)], stroke);
            painter.line_segment(
                [
                    egui::pos2(l + w * 0.26, t + h * 0.62),
                    egui::pos2(l + w * 0.74, t + h * 0.62),
                ],
                stroke,
            );
        }
    }
}
