//! The icon set, and the button that carries an icon.
//!
//! Every icon is drawn, not typeset. egui's bundled fonts have arbitrary
//! coverage — the first attempt at an icon row shipped as six blank squares —
//! and the ones that do exist come from several fonts at several weights.
//! Drawing them on one grid with one stroke is what makes them look like a set.
//!
//! Each is laid out on a 24×24 grid, y down, with roughly a 3-unit margin.

use egui::{Color32, Pos2, Rect, Stroke, Vec2};

/// Something an icon can depict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    /// Draws nothing. Keeps a menu's text column aligned.
    Blank,
    New,
    Open,
    Save,
    Import,
    Export,
    Undo,
    Redo,
    ZoomFit,
    Trash,
    Trace,
    Grid,
    MoveToOrigin,
    Group,
    Ungroup,

    Select,
    Rectangle,
    Ellipse,
    Polygon,
    Text,

    Generate,
    Play,
    Pause,
    Stop,
    Frame,

    Up,
    Down,
    Left,
    Right,
    Home,
    ZUp,
    ZDown,
    SetFocus,
    SetOrigin,
    GoToOrigin,
    ClearOrigin,
    Beam,

    Connect,
    Disconnect,
    Simulator,
    Refresh,
    Power,
    Unlock,

    ChevronDown,
    ChevronRight,
    Warning,
}

/// Draws in the 24×24 icon grid, scaled into a rectangle.
struct Pen<'a> {
    painter: &'a egui::Painter,
    origin: Pos2,
    scale: f32,
    stroke: Stroke,
}

impl Pen<'_> {
    fn at(&self, (x, y): (f32, f32)) -> Pos2 {
        self.origin + Vec2::new(x, y) * self.scale
    }

    fn line(&self, points: &[(f32, f32)]) {
        self.painter.add(egui::Shape::line(
            points.iter().map(|p| self.at(*p)).collect(),
            self.stroke,
        ));
    }

    fn outline(&self, points: &[(f32, f32)]) {
        self.painter.add(egui::Shape::closed_line(
            points.iter().map(|p| self.at(*p)).collect(),
            self.stroke,
        ));
    }

    /// A filled shape. Must be convex: egui's fill is not a real tessellator.
    fn solid(&self, points: &[(f32, f32)]) {
        self.painter.add(egui::Shape::convex_polygon(
            points.iter().map(|p| self.at(*p)).collect(),
            self.stroke.color,
            Stroke::NONE,
        ));
    }

    fn solid_box(&self, min: (f32, f32), max: (f32, f32), radius: f32) {
        self.painter.rect_filled(
            Rect::from_min_max(self.at(min), self.at(max)),
            radius * self.scale,
            self.stroke.color,
        );
    }

    fn circle(&self, centre: (f32, f32), radius: f32) {
        self.painter
            .circle_stroke(self.at(centre), radius * self.scale, self.stroke);
    }

    fn dot(&self, centre: (f32, f32), radius: f32) {
        self.painter
            .circle_filled(self.at(centre), radius * self.scale, self.stroke.color);
    }

    /// Part of a circle. Degrees clockwise from three o'clock.
    fn arc(&self, centre: (f32, f32), radius: f32, from: f32, to: f32) {
        const STEPS: u8 = 20;
        let points: Vec<_> = (0..=STEPS)
            .map(|i| {
                let t = f32::from(i) / f32::from(STEPS);
                let angle = (to - from).mul_add(t, from).to_radians();
                (
                    radius.mul_add(angle.cos(), centre.0),
                    radius.mul_add(angle.sin(), centre.1),
                )
            })
            .collect();
        self.line(&points);
    }
}

/// Draw `icon` centred in `area`, as large as fits.
pub fn paint(painter: &egui::Painter, area: Rect, icon: Icon, color: Color32) {
    let side = area.width().min(area.height());
    let square = Rect::from_center_size(area.center(), Vec2::splat(side));
    let scale = side / 24.0;
    let p = Pen {
        painter,
        origin: square.min,
        scale,
        // Not scaled in proportion: a hairline at 14 px and a slab at 28 px
        // would look like two different icon sets.
        stroke: Stroke::new(1.0f32.mul_add(scale, 0.75).clamp(1.3, 2.2), color),
    };

    match icon {
        Icon::Blank => {}

        Icon::New => {
            p.outline(&[
                (5.0, 3.0),
                (14.0, 3.0),
                (19.0, 8.0),
                (19.0, 21.0),
                (5.0, 21.0),
            ]);
            p.line(&[(14.0, 3.0), (14.0, 8.0), (19.0, 8.0)]);
        }
        Icon::Open => p.outline(&[
            (3.0, 5.0),
            (9.0, 5.0),
            (11.5, 8.0),
            (21.0, 8.0),
            (21.0, 19.5),
            (3.0, 19.5),
        ]),
        Icon::Save => {
            p.outline(&[
                (4.0, 4.0),
                (16.0, 4.0),
                (20.0, 8.0),
                (20.0, 20.0),
                (4.0, 20.0),
            ]);
            p.line(&[(8.0, 4.0), (8.0, 9.0), (15.0, 9.0), (15.0, 4.0)]);
            p.line(&[(7.5, 20.0), (7.5, 13.5), (16.5, 13.5), (16.5, 20.0)]);
        }
        Icon::Import => {
            p.line(&[(12.0, 3.0), (12.0, 15.0)]);
            p.line(&[(7.0, 10.0), (12.0, 15.0), (17.0, 10.0)]);
            p.line(&[(4.0, 15.0), (4.0, 20.5), (20.0, 20.5), (20.0, 15.0)]);
        }
        Icon::Export => {
            p.line(&[(12.0, 15.5), (12.0, 3.5)]);
            p.line(&[(7.0, 8.5), (12.0, 3.5), (17.0, 8.5)]);
            p.line(&[(4.0, 15.0), (4.0, 20.5), (20.0, 20.5), (20.0, 15.0)]);
        }
        Icon::Undo => {
            p.line(&[(9.0, 4.0), (4.0, 9.0), (9.0, 14.0)]);
            p.line(&[(4.0, 9.0), (14.5, 9.0)]);
            p.arc((14.5, 14.5), 5.5, -90.0, 90.0);
            p.line(&[(14.5, 20.0), (8.0, 20.0)]);
        }
        Icon::Redo => {
            p.line(&[(15.0, 4.0), (20.0, 9.0), (15.0, 14.0)]);
            p.line(&[(20.0, 9.0), (9.5, 9.0)]);
            p.arc((9.5, 14.5), 5.5, -90.0, -270.0);
            p.line(&[(9.5, 20.0), (16.0, 20.0)]);
        }
        Icon::ZoomFit => {
            p.line(&[(3.5, 8.5), (3.5, 3.5), (8.5, 3.5)]);
            p.line(&[(15.5, 3.5), (20.5, 3.5), (20.5, 8.5)]);
            p.line(&[(20.5, 15.5), (20.5, 20.5), (15.5, 20.5)]);
            p.line(&[(8.5, 20.5), (3.5, 20.5), (3.5, 15.5)]);
            p.outline(&[(8.5, 8.5), (15.5, 8.5), (15.5, 15.5), (8.5, 15.5)]);
        }
        Icon::Trash => {
            p.line(&[(4.0, 6.5), (20.0, 6.5)]);
            p.line(&[(9.0, 6.5), (9.0, 3.5), (15.0, 3.5), (15.0, 6.5)]);
            p.line(&[(6.0, 6.5), (7.0, 20.5), (17.0, 20.5), (18.0, 6.5)]);
            p.line(&[(10.2, 10.5), (10.2, 16.5)]);
            p.line(&[(13.8, 10.5), (13.8, 16.5)]);
        }
        Icon::Trace => {
            // A curve strung between two nodes: a picture turned into a path.
            p.arc((19.0, 19.0), 14.0, 187.0, 263.0);
            p.outline(&[(3.0, 17.0), (7.0, 17.0), (7.0, 21.0), (3.0, 21.0)]);
            p.outline(&[(17.0, 3.0), (21.0, 3.0), (21.0, 7.0), (17.0, 7.0)]);
        }
        Icon::Grid => {
            p.outline(&[(3.5, 3.5), (20.5, 3.5), (20.5, 20.5), (3.5, 20.5)]);
            for at in [9.2, 14.8] {
                p.line(&[(at, 3.5), (at, 20.5)]);
                p.line(&[(3.5, at), (20.5, at)]);
            }
        }
        Icon::MoveToOrigin => {
            p.line(&[(4.0, 3.5), (4.0, 20.0), (20.5, 20.0)]);
            p.line(&[(18.5, 5.5), (9.0, 15.0)]);
            p.line(&[(9.0, 8.5), (9.0, 15.0), (15.5, 15.0)]);
        }
        Icon::Group | Icon::Ungroup => {
            p.outline(&[(6.5, 6.5), (13.0, 6.5), (13.0, 13.0), (6.5, 13.0)]);
            p.outline(&[(11.0, 15.5), (17.5, 15.5), (17.5, 17.5), (11.0, 17.5)]);
            if icon == Icon::Group {
                p.outline(&[(3.0, 3.0), (21.0, 3.0), (21.0, 21.0), (3.0, 21.0)]);
            }
        }

        Icon::Select => {
            // Head and tail separately: together they are not convex.
            p.solid(&[(6.0, 3.0), (18.5, 13.2), (12.4, 13.8), (6.0, 19.2)]);
            p.solid(&[(9.8, 14.2), (12.6, 12.9), (16.2, 20.2), (13.4, 21.5)]);
        }
        Icon::Rectangle => p.outline(&[(4.0, 5.5), (20.0, 5.5), (20.0, 18.5), (4.0, 18.5)]),
        Icon::Ellipse => p.circle((12.0, 12.0), 8.5),
        Icon::Polygon => {
            // The same construction the tool uses: a vertex at the top, going
            // round. The icon is literally what the tool draws.
            let points: Vec<_> = (0..5u8)
                .map(|i| {
                    let angle = (72.0f32.mul_add(f32::from(i), -90.0)).to_radians();
                    (
                        9.0f32.mul_add(angle.cos(), 12.0),
                        9.0f32.mul_add(angle.sin(), 12.6),
                    )
                })
                .collect();
            p.outline(&points);
        }
        Icon::Text => {
            p.line(&[(4.5, 7.5), (4.5, 4.0), (19.5, 4.0), (19.5, 7.5)]);
            p.line(&[(12.0, 4.0), (12.0, 20.0)]);
            p.line(&[(8.5, 20.0), (15.5, 20.0)]);
        }

        Icon::Generate => {
            // Artwork's path, laid out as the head will walk it.
            p.line(&[
                (3.5, 5.0),
                (18.0, 5.0),
                (18.0, 11.0),
                (6.0, 11.0),
                (6.0, 18.0),
                (19.5, 18.0),
            ]);
            p.line(&[(15.5, 14.0), (19.8, 18.0), (15.5, 22.0)]);
            p.dot((3.8, 5.0), 1.9);
        }
        Icon::Play => p.solid(&[(6.5, 4.0), (20.0, 12.0), (6.5, 20.0)]),
        Icon::Pause => {
            p.solid_box((5.5, 4.5), (10.2, 19.5), 1.0);
            p.solid_box((13.8, 4.5), (18.5, 19.5), 1.0);
        }
        Icon::Stop => p.solid_box((5.0, 5.0), (19.0, 19.0), 1.5),
        Icon::Frame => {
            for (a, b) in [(3.5, 7.5), (10.0, 14.0), (16.5, 20.5)] {
                p.line(&[(a, 3.5), (b, 3.5)]);
                p.line(&[(a, 20.5), (b, 20.5)]);
                p.line(&[(3.5, a), (3.5, b)]);
                p.line(&[(20.5, a), (20.5, b)]);
            }
        }

        Icon::Up => {
            p.line(&[(12.0, 20.0), (12.0, 4.5)]);
            p.line(&[(5.5, 11.0), (12.0, 4.5), (18.5, 11.0)]);
        }
        Icon::Down => {
            p.line(&[(12.0, 4.0), (12.0, 19.5)]);
            p.line(&[(5.5, 13.0), (12.0, 19.5), (18.5, 13.0)]);
        }
        Icon::Left => {
            p.line(&[(20.0, 12.0), (4.5, 12.0)]);
            p.line(&[(11.0, 5.5), (4.5, 12.0), (11.0, 18.5)]);
        }
        Icon::Right => {
            p.line(&[(4.0, 12.0), (19.5, 12.0)]);
            p.line(&[(13.0, 5.5), (19.5, 12.0), (13.0, 18.5)]);
        }
        Icon::Home => {
            p.line(&[(2.5, 11.5), (12.0, 3.5), (21.5, 11.5)]);
            p.line(&[(5.5, 9.5), (5.5, 20.5), (18.5, 20.5), (18.5, 9.5)]);
            p.line(&[(10.0, 20.5), (10.0, 14.0), (14.0, 14.0), (14.0, 20.5)]);
        }
        // Z moves are drawn against the work surface, which is what tells them
        // apart from the Y arrows beside them.
        Icon::ZUp => {
            p.line(&[(12.0, 16.5), (12.0, 3.5)]);
            p.line(&[(6.5, 9.0), (12.0, 3.5), (17.5, 9.0)]);
            p.line(&[(3.5, 21.0), (20.5, 21.0)]);
        }
        Icon::ZDown => {
            p.line(&[(12.0, 3.0), (12.0, 16.5)]);
            p.line(&[(6.5, 11.0), (12.0, 16.5), (17.5, 11.0)]);
            p.line(&[(3.5, 21.0), (20.5, 21.0)]);
        }
        Icon::SetFocus => {
            // A beam converging on the surface.
            p.line(&[(5.5, 3.5), (12.0, 18.0), (18.5, 3.5)]);
            p.line(&[(3.5, 20.0), (20.5, 20.0)]);
            p.dot((12.0, 18.4), 2.2);
        }
        Icon::SetOrigin => {
            p.circle((12.0, 12.0), 6.0);
            p.dot((12.0, 12.0), 2.0);
            p.line(&[(12.0, 2.5), (12.0, 6.0)]);
            p.line(&[(12.0, 18.0), (12.0, 21.5)]);
            p.line(&[(2.5, 12.0), (6.0, 12.0)]);
            p.line(&[(18.0, 12.0), (21.5, 12.0)]);
        }
        Icon::GoToOrigin => {
            p.circle((6.5, 17.5), 3.2);
            p.line(&[(20.5, 3.5), (10.5, 13.5)]);
            p.line(&[(10.5, 7.5), (10.5, 13.5), (16.5, 13.5)]);
        }
        Icon::ClearOrigin => {
            p.circle((12.0, 12.0), 8.5);
            p.line(&[(8.8, 8.8), (15.2, 15.2)]);
            p.line(&[(15.2, 8.8), (8.8, 15.2)]);
        }
        Icon::Beam => {
            p.outline(&[
                (8.0, 2.5),
                (16.0, 2.5),
                (16.0, 7.0),
                (12.0, 10.5),
                (8.0, 7.0),
            ]);
            p.line(&[(12.0, 10.5), (12.0, 20.5)]);
            p.line(&[(6.0, 14.0), (8.5, 17.0)]);
            p.line(&[(18.0, 14.0), (15.5, 17.0)]);
            p.line(&[(3.5, 21.0), (20.5, 21.0)]);
        }

        Icon::Connect | Icon::Disconnect => {
            p.line(&[(9.0, 2.5), (9.0, 7.5)]);
            p.line(&[(15.0, 2.5), (15.0, 7.5)]);
            p.outline(&[
                (5.5, 7.5),
                (18.5, 7.5),
                (18.5, 11.5),
                (15.0, 15.5),
                (9.0, 15.5),
                (5.5, 11.5),
            ]);
            p.line(&[(12.0, 15.5), (12.0, 21.5)]);
            if icon == Icon::Disconnect {
                p.line(&[(3.0, 21.0), (21.0, 3.0)]);
            }
        }
        Icon::Simulator => {
            p.outline(&[(6.5, 6.5), (17.5, 6.5), (17.5, 17.5), (6.5, 17.5)]);
            for at in [9.5, 14.5] {
                p.line(&[(at, 3.0), (at, 6.5)]);
                p.line(&[(at, 17.5), (at, 21.0)]);
                p.line(&[(3.0, at), (6.5, at)]);
                p.line(&[(17.5, at), (21.0, at)]);
            }
        }
        Icon::Refresh => {
            p.arc((12.0, 12.0), 8.0, -40.0, 250.0);
            p.line(&[(19.0, 1.8), (18.4, 7.2), (13.0, 6.4)]);
        }
        Icon::Power => {
            p.arc((12.0, 13.0), 8.0, -52.0, 232.0);
            p.line(&[(12.0, 3.0), (12.0, 12.0)]);
        }
        Icon::Unlock => {
            p.outline(&[(4.5, 11.0), (19.5, 11.0), (19.5, 21.0), (4.5, 21.0)]);
            p.line(&[(7.5, 11.0), (7.5, 7.5)]);
            p.arc((12.0, 7.5), 4.5, 180.0, 340.0);
            p.dot((12.0, 16.0), 1.6);
        }

        Icon::ChevronDown => p.line(&[(6.0, 9.0), (12.0, 15.5), (18.0, 9.0)]),
        Icon::ChevronRight => p.line(&[(9.0, 6.0), (15.5, 12.0), (9.0, 18.0)]),
        Icon::Warning => {
            p.outline(&[(12.0, 3.0), (22.0, 20.5), (2.0, 20.5)]);
            p.line(&[(12.0, 9.5), (12.0, 14.5)]);
            p.dot((12.0, 17.4), 1.3);
        }
    }
}

/// Side of an icon sitting beside text.
const INLINE_PX: f32 = 15.0;

/// A button with an icon, and usually text.
///
/// With text it is an ordinary [`egui::Button`] and behaves like one in a menu
/// or a wrapped row. Without, it is a square, and [`Self::name`] says what it is
/// for to a screen reader; give it a hover text as well.
#[must_use = "add it with `ui.add`"]
pub struct IconButton<'a> {
    icon: Icon,
    text: Option<&'a str>,
    name: &'a str,
    shortcut: Option<&'a str>,
    size: Vec2,
    icon_px: Option<f32>,
    fill: Option<Color32>,
    ink: Option<Color32>,
    selected: bool,
    quiet: bool,
    holdable: bool,
}

impl<'a> IconButton<'a> {
    /// An icon and a label.
    pub fn new(icon: Icon, text: &'a str) -> Self {
        Self {
            icon,
            text: Some(text),
            name: text,
            shortcut: None,
            size: Vec2::ZERO,
            icon_px: None,
            fill: None,
            ink: None,
            selected: false,
            quiet: false,
            holdable: false,
        }
    }

    /// A square with only the icon. `name` is what a screen reader says.
    pub fn square(icon: Icon, name: &'a str, side: f32) -> Self {
        Self {
            text: None,
            size: Vec2::splat(side),
            ..Self::new(icon, name)
        }
    }

    /// Key combination shown at the right-hand edge. Display only.
    pub fn shortcut(mut self, keys: &'a str) -> Self {
        self.shortcut = Some(keys);
        self
    }

    pub fn min_size(mut self, size: Vec2) -> Self {
        self.size = size;
        self
    }

    pub fn icon_size(mut self, px: f32) -> Self {
        self.icon_px = Some(px);
        self
    }

    /// Solid background with white content, for a control that has to stand out.
    pub fn filled(mut self, fill: Color32) -> Self {
        self.fill = Some(fill);
        self.ink = Some(Color32::WHITE);
        self
    }

    /// Colour of the icon and text only.
    pub fn ink(mut self, color: Color32) -> Self {
        self.ink = Some(color);
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// No background until the pointer is over it. For rows of squares.
    pub fn quiet(mut self) -> Self {
        self.quiet = true;
        self
    }

    /// Keep reporting as pressed for as long as the button is down.
    ///
    /// An ordinary button stops after 0.8 s, or if the pointer wanders a few
    /// pixels, because from then on it can no longer turn out to be a click.
    pub fn holdable(mut self) -> Self {
        self.holdable = true;
        self
    }

    fn square_ui(self, ui: &mut egui::Ui) -> egui::Response {
        let (rect, response) = ui.allocate_exact_size(
            self.size,
            if self.holdable {
                egui::Sense::click_and_drag()
            } else {
                egui::Sense::click()
            },
        );
        if ui.is_rect_visible(rect) {
            let visuals = ui.style().interact_selectable(&response, self.selected);
            let painter = ui.painter();
            if !self.quiet || self.selected || response.hovered() || response.has_focus() {
                painter.rect(
                    rect,
                    visuals.corner_radius,
                    self.fill.unwrap_or(visuals.weak_bg_fill),
                    visuals.bg_stroke,
                    egui::StrokeKind::Inside,
                );
            }
            let px = self.icon_px.unwrap_or(rect.height() * 0.56);
            paint(
                painter,
                Rect::from_center_size(rect.center(), Vec2::splat(px)),
                self.icon,
                self.ink.unwrap_or(visuals.fg_stroke.color),
            );
        }
        response
    }

    fn labelled_ui(self, ui: &mut egui::Ui, text: &str) -> egui::Response {
        let slot = egui::Id::new("hburn-icon");
        let mut label = egui::RichText::new(text);
        if let Some(ink) = self.ink {
            label = label.color(ink);
        }
        if self.fill.is_some() {
            label = label.strong();
        }

        let px = self.icon_px.unwrap_or(INLINE_PX);
        let mut button = egui::Button::new((egui::Atom::custom(slot, Vec2::splat(px)), label))
            .gap(7.0)
            .min_size(self.size);
        // Only when true: calling it at all makes egui announce a plain button
        // as a toggle.
        if self.selected {
            button = button.selected(true);
        }
        if let Some(fill) = self.fill {
            button = button.fill(fill);
        }
        if self.holdable {
            button = button.sense(egui::Sense::click_and_drag());
        }
        if let Some(keys) = self.shortcut {
            button = button.shortcut_text(keys);
        }

        let laid_out = button.atom_ui(ui);
        if let Some(area) = laid_out.rect(slot) {
            let visuals = ui
                .style()
                .interact_selectable(&laid_out.response, self.selected);
            paint(
                ui.painter(),
                area,
                self.icon,
                self.ink.unwrap_or(visuals.fg_stroke.color),
            );
        }
        laid_out.response
    }
}

impl egui::Widget for IconButton<'_> {
    fn ui(self, ui: &mut egui::Ui) -> egui::Response {
        let name = self.name;
        if let Some(text) = self.text {
            self.labelled_ui(ui, text)
        } else {
            let response = self.square_ui(ui);
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), name)
            });
            response
        }
    }
}
