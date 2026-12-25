//! The vertical tool strip down the left edge.
//!
//! Icons rather than words: the strip is glanced at constantly and read almost
//! never, and a column of text buttons costs four times the width for the same
//! information.

use crate::app::ToolId;
use crate::icons::{Icon, IconButton};
use crate::shape_tool::ShapeKind;

/// Side of a button in the strip.
const BUTTON: f32 = 36.0;

/// Draw the strip and return the tool the user picked, if they picked one.
pub fn ui(ui: &mut egui::Ui, active: ToolId) -> Option<ToolId> {
    let mut picked = None;

    ui.vertical_centered(|ui| {
        ui.add_space(4.0);
        ui.spacing_mut().item_spacing.y = 4.0;
        for (id, icon, hint) in [
            (
                ToolId::Select,
                Icon::Select,
                "Select and transform. Esc returns here.",
            ),
            (
                ToolId::Shape(ShapeKind::Rectangle),
                Icon::Rectangle,
                ShapeKind::Rectangle.hint(),
            ),
            (
                ToolId::Shape(ShapeKind::Ellipse),
                Icon::Ellipse,
                ShapeKind::Ellipse.hint(),
            ),
            (
                ToolId::Shape(ShapeKind::Polygon),
                Icon::Polygon,
                ShapeKind::Polygon.hint(),
            ),
            (ToolId::Text, Icon::Text, "Click the canvas to place text."),
        ] {
            let name = label(id);
            // A selected tool has to be obvious from the corner of the eye —
            // drawing with the wrong tool is only ever noticed afterwards.
            if ui
                .add(
                    IconButton::square(icon, name, BUTTON)
                        .selected(active == id)
                        .quiet(),
                )
                .on_hover_text(format!("{name}\n{hint}"))
                .clicked()
            {
                picked = Some(id);
            }
            // Picking is not drawing: set the pointer apart from the tools.
            if id == ToolId::Select {
                ui.separator();
            }
        }
    });

    picked
}

fn label(id: ToolId) -> &'static str {
    match id {
        ToolId::Select => "Select",
        ToolId::Shape(kind) => kind.label(),
        ToolId::Text => "Text",
    }
}
