//! The look of the application, in one place.
//!
//! Colours used to be written where they were used, so the same warning came in
//! four slightly different oranges and none of them had been checked against the
//! light theme. Everything that means something — a state, a warning, a
//! dangerous button — takes its colour from [`Palette`] here instead.
//!
//! Blue is the accent because it is the one hue with no other job: green, amber
//! and red already mean run, hold and stop.

use crate::icons::Icon;
use egui::{Color32, CornerRadius, Margin, Stroke, Theme};

/// Fills for the three transport controls.
///
/// Colour-coded rather than three identical grey buttons: these are the
/// controls reached for in a hurry, sometimes while watching the machine rather
/// than the screen, and green/amber/red is the vocabulary everyone already has.
/// Dark enough that white text reads on them in either theme.
pub const RUN_FILL: Color32 = Color32::from_rgb(38, 122, 58);
pub const HOLD_FILL: Color32 = Color32::from_rgb(160, 108, 20);
pub const STOP_FILL: Color32 = Color32::from_rgb(178, 44, 44);
/// Fill for the one button in a group that is the expected next step.
pub const PRIMARY_FILL: Color32 = Color32::from_rgb(43, 98, 184);

/// Colours that carry meaning.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    /// Idle, ready, succeeded.
    pub ok: Color32,
    /// Moving, on purpose.
    pub busy: Color32,
    /// Worth reading before carrying on.
    pub caution: Color32,
    /// Failed, or in alarm.
    pub danger: Color32,
    /// Check mode: accepted but not cutting.
    pub special: Color32,
    /// Nothing to report.
    pub muted: Color32,
    /// Behind the canvas, around the bed.
    pub canvas: Color32,
    /// The bed itself.
    pub bed: Color32,
    /// Recessed areas: the tab strip, readouts, text boxes.
    pub well: Color32,
    /// Outline of cards and controls.
    pub outline: Color32,
}

const DARK: Palette = Palette {
    ok: Color32::from_rgb(110, 205, 125),
    busy: Color32::from_rgb(112, 176, 245),
    caution: Color32::from_rgb(242, 184, 88),
    danger: Color32::from_rgb(245, 116, 112),
    special: Color32::from_rgb(190, 168, 232),
    muted: Color32::from_rgb(142, 149, 160),
    canvas: Color32::from_rgb(17, 19, 22),
    bed: Color32::from_rgb(30, 33, 38),
    well: Color32::from_rgb(22, 24, 28),
    outline: Color32::from_rgb(60, 66, 76),
};

const LIGHT: Palette = Palette {
    ok: Color32::from_rgb(24, 122, 52),
    busy: Color32::from_rgb(24, 96, 184),
    caution: Color32::from_rgb(150, 92, 0),
    danger: Color32::from_rgb(188, 34, 34),
    special: Color32::from_rgb(108, 72, 170),
    muted: Color32::from_rgb(98, 105, 116),
    canvas: Color32::from_rgb(214, 218, 224),
    bed: Color32::from_rgb(252, 252, 253),
    well: Color32::from_rgb(226, 229, 234),
    outline: Color32::from_rgb(190, 196, 205),
};

impl Palette {
    /// The palette matching how `ui` is being drawn.
    #[must_use]
    pub fn of(ui: &egui::Ui) -> &'static Self {
        Self::for_mode(ui.visuals().dark_mode)
    }

    #[must_use]
    pub const fn for_mode(dark: bool) -> &'static Self {
        if dark { &DARK } else { &LIGHT }
    }
}

/// Apply the theme to both of egui's styles.
///
/// Both, not just the current one: egui follows the desktop's light/dark
/// setting, which can change while the program is running.
pub fn install(ctx: &egui::Context) {
    ctx.style_mut_of(Theme::Dark, |style| restyle(style, true));
    ctx.style_mut_of(Theme::Light, |style| restyle(style, false));
}

fn restyle(style: &mut egui::Style, dark: bool) {
    let p = Palette::for_mode(dark);
    // Background, control, control under the pointer, control being pressed,
    // body text, text under the pointer.
    let [panel, control, hovered, pressed, text, strong] = if dark {
        [
            Color32::from_rgb(33, 36, 42),
            Color32::from_rgb(47, 52, 61),
            Color32::from_rgb(60, 67, 79),
            Color32::from_rgb(72, 82, 99),
            Color32::from_rgb(208, 213, 221),
            Color32::from_rgb(246, 248, 251),
        ]
    } else {
        [
            Color32::from_rgb(244, 245, 247),
            Color32::from_rgb(255, 255, 255),
            Color32::from_rgb(232, 239, 250),
            Color32::from_rgb(208, 222, 244),
            Color32::from_rgb(46, 51, 59),
            Color32::from_rgb(12, 14, 18),
        ]
    };

    let v = &mut style.visuals;
    v.panel_fill = panel;
    v.window_fill = panel;
    v.window_stroke = Stroke::new(1.0, p.outline);
    v.window_corner_radius = CornerRadius::same(8);
    v.menu_corner_radius = CornerRadius::same(6);
    v.extreme_bg_color = p.well;
    if !dark {
        // A grey text box on a pale panel reads as disabled.
        v.text_edit_bg_color = Some(Color32::WHITE);
    }
    v.faint_bg_color = if dark {
        Color32::from_rgb(38, 42, 49)
    } else {
        Color32::from_rgb(250, 250, 252)
    };
    v.weak_text_color = Some(p.muted);
    v.warn_fg_color = p.caution;
    v.error_fg_color = p.danger;
    v.selection.bg_fill = PRIMARY_FILL;
    v.selection.stroke = Stroke::new(1.0, Color32::WHITE);

    let radius = CornerRadius::same(5);
    for (widget, fill, outline, ink) in [
        (&mut v.widgets.noninteractive, panel, p.outline, text),
        (&mut v.widgets.inactive, control, p.outline, text),
        (&mut v.widgets.hovered, hovered, p.muted, strong),
        (&mut v.widgets.active, pressed, p.muted, strong),
        (&mut v.widgets.open, hovered, p.outline, strong),
    ] {
        widget.bg_fill = fill;
        widget.weak_bg_fill = fill;
        widget.bg_stroke = Stroke::new(1.0, outline);
        widget.fg_stroke = Stroke::new(1.0, ink);
        widget.corner_radius = radius;
        // Controls that swell under the pointer make a dense panel shimmer.
        widget.expansion = 0.0;
    }

    let s = &mut style.spacing;
    s.item_spacing = egui::vec2(7.0, 6.0);
    s.button_padding = egui::vec2(8.0, 3.0);
    s.interact_size.y = 24.0;
    s.icon_width = 16.0;
    s.icon_width_inner = 9.0;
    s.slider_width = 160.0;
    s.menu_margin = Margin::same(6);

    for (kind, size) in [
        (egui::TextStyle::Body, 13.5),
        (egui::TextStyle::Button, 13.5),
        (egui::TextStyle::Monospace, 12.5),
        (egui::TextStyle::Small, 11.0),
        (egui::TextStyle::Heading, 17.0),
    ] {
        if let Some(font) = style.text_styles.get_mut(&kind) {
            font.size = size;
        }
    }
}

/// Tabs and splitters, derived from the current egui style.
#[must_use]
pub fn dock_style(style: &egui::Style) -> egui_dock::Style {
    let p = Palette::for_mode(style.visuals.dark_mode);
    let panel = style.visuals.panel_fill;
    let ink = style.visuals.widgets.hovered.fg_stroke.color;

    let mut dock = egui_dock::Style::from_egui(style);
    dock.main_surface_border_stroke = Stroke::NONE;
    dock.separator.width = 4.0;
    // How small a neighbour may be squeezed. The default is taller than the
    // whole console strip on a small window.
    dock.separator.extra = 90.0;
    dock.separator.color_idle = p.well;
    dock.separator.color_hovered = PRIMARY_FILL;
    dock.separator.color_dragged = PRIMARY_FILL;

    dock.tab_bar.bg_fill = p.well;
    dock.tab_bar.height = 30.0;
    dock.tab_bar.corner_radius = CornerRadius::ZERO;
    dock.tab_bar.hline_color = Color32::TRANSPARENT;

    let top = CornerRadius {
        nw: 6,
        ne: 6,
        sw: 0,
        se: 0,
    };
    for (tab, fill, text) in [
        (&mut dock.tab.active, panel, ink),
        (&mut dock.tab.focused, panel, ink),
        (&mut dock.tab.active_with_kb_focus, panel, ink),
        (&mut dock.tab.focused_with_kb_focus, panel, ink),
        (&mut dock.tab.inactive, p.well, p.muted),
        (&mut dock.tab.inactive_with_kb_focus, p.well, p.muted),
        (
            &mut dock.tab.hovered,
            style.visuals.widgets.inactive.weak_bg_fill,
            ink,
        ),
    ] {
        tab.bg_fill = fill;
        tab.text_color = text;
        tab.outline_color = Color32::TRANSPARENT;
        tab.corner_radius = top;
    }
    dock.tab.tab_body.bg_fill = panel;
    dock.tab.tab_body.stroke = Stroke::NONE;
    dock.tab.tab_body.corner_radius = CornerRadius::ZERO;
    dock.tab.tab_body.inner_margin = Margin::symmetric(10, 8);
    dock
}

/// A small heading with a rule running to the edge of the panel.
///
/// Replaces bare separators, which divide a panel up without saying what any of
/// the pieces are for.
pub fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(title)
                .small()
                .strong()
                .color(Palette::of(ui).muted),
        );
        let (rect, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width().max(0.0), 1.0),
            egui::Sense::hover(),
        );
        ui.painter().hline(
            rect.x_range(),
            rect.center().y,
            ui.visuals().widgets.noninteractive.bg_stroke,
        );
    });
}

/// A coloured pill carrying a short state word.
pub fn chip(ui: &mut egui::Ui, text: &str, color: Color32) -> egui::Response {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.18))
        .corner_radius(4)
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(egui::RichText::new(text).strong().color(color)).selectable(false),
            )
        })
        .response
}

/// A message that should be noticed, with a warning sign beside it.
pub fn notice(ui: &mut egui::Ui, color: Color32, text: &str) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.12))
        .corner_radius(5)
        .inner_margin(Margin::symmetric(8, 5))
        .show(ui, |ui| {
            ui.horizontal_top(|ui| {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::hover());
                crate::icons::paint(ui.painter(), rect, Icon::Warning, color);
                ui.add(egui::Label::new(egui::RichText::new(text).color(color)).wrap());
            });
        });
}

/// The word and colour for a machine state.
///
/// Shared by the toolbar and the console, so the two can never disagree about
/// what the machine is doing.
#[must_use]
pub fn machine_state(
    state: hburn_device::MachineState,
    palette: &Palette,
) -> (&'static str, Color32) {
    use hburn_device::MachineState as S;
    match state {
        S::Idle => ("IDLE", palette.ok),
        S::Run => ("RUN", palette.busy),
        S::Jog => ("JOG", palette.busy),
        S::Home => ("HOMING", palette.busy),
        S::Hold => ("HOLD", palette.caution),
        S::Door => ("DOOR", palette.caution),
        S::Alarm => ("ALARM", palette.danger),
        S::Check => ("CHECK", palette.special),
        S::Sleep => ("SLEEP", palette.muted),
        S::Connecting => ("CONNECTING", palette.muted),
        S::Disconnected => ("OFFLINE", palette.muted),
        S::Unknown => ("UNKNOWN", palette.muted),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG relative luminance contrast.
    fn contrast(a: Color32, b: Color32) -> f32 {
        let l = |c: Color32| {
            let c = egui::Rgba::from(c);
            0.2126f32.mul_add(c.r(), 0.7152f32.mul_add(c.g(), 0.0722 * c.b()))
        };
        let (a, b) = (l(a), l(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    fn styled(dark: bool) -> egui::Style {
        let mut style = egui::Style {
            visuals: if dark {
                egui::Visuals::dark()
            } else {
                egui::Visuals::light()
            },
            ..Default::default()
        };
        restyle(&mut style, dark);
        style
    }

    #[test]
    fn status_colours_are_readable_in_both_themes() {
        // Pastel oranges tuned on a dark panel vanish on a white one, which is
        // how a warning ends up unread.
        for dark in [true, false] {
            let p = Palette::for_mode(dark);
            let panel = styled(dark).visuals.panel_fill;
            for (name, color) in [
                ("ok", p.ok),
                ("busy", p.busy),
                ("caution", p.caution),
                ("danger", p.danger),
                ("special", p.special),
                ("muted", p.muted),
            ] {
                let ratio = contrast(color, panel);
                assert!(ratio >= 4.5, "{name} (dark={dark}) is only {ratio:.1}:1");
            }
        }
    }

    #[test]
    fn white_reads_on_every_filled_button() {
        for fill in [RUN_FILL, HOLD_FILL, STOP_FILL, PRIMARY_FILL] {
            let ratio = contrast(Color32::WHITE, fill);
            assert!(ratio >= 4.0, "{fill:?} is only {ratio:.1}:1");
        }
    }
}
