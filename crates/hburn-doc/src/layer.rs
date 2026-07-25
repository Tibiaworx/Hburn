//! Layers and their cut settings.

use serde::{Deserialize, Serialize};

/// Number of cut layers, matching LightBurn's 00–29 so the mental model
/// transfers for anyone coming across.
pub const CUT_LAYER_COUNT: usize = 30;

/// Tool layers T1/T2: drawn on the canvas and in preview, never output.
///
/// Used for registration marks, jigs and construction geometry that must exist
/// in the document but must never reach the laser.
pub const TOOL_LAYER_COUNT: usize = 2;

/// Total addressable layers.
pub const TOTAL_LAYERS: usize = CUT_LAYER_COUNT + TOOL_LAYER_COUNT;

/// How a layer's geometry is burned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LayerMode {
    /// Follow the vector outlines.
    #[default]
    Line,
    /// Scan back and forth to clear the interior. (M4)
    Fill,
    /// Clear the interior by spiralling inward from the outline. (M4)
    OffsetFill,
    /// Fill the interior, then trace the outline. (M4)
    FillAndLine,
    /// Raster engrave an image with per-pixel power. (M4)
    Image,
}

impl LayerMode {
    /// Whether this mode is implemented yet.
    ///
    /// The UI greys out the rest rather than hiding them, so the roadmap is
    /// visible instead of looking like missing functionality.
    #[must_use]
    pub fn is_implemented(self) -> bool {
        matches!(
            self,
            Self::Line | Self::Fill | Self::FillAndLine | Self::Image
        )
    }

    /// Whether this mode sweeps scan lines, and so uses the interval, overscan
    /// and bidirectional settings.
    #[must_use]
    pub fn is_scanned(self) -> bool {
        matches!(self, Self::Fill | Self::FillAndLine | Self::Image)
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Line => "Line",
            Self::Fill => "Fill",
            Self::OffsetFill => "Offset Fill",
            Self::FillAndLine => "Fill + Line",
            Self::Image => "Image",
        }
    }
}

/// Everything about how one layer is cut.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CutSettings {
    pub mode: LayerMode,
    /// Cutting speed, mm/min.
    pub speed: f64,
    /// Power at full speed, `0.0..=1.0`.
    pub max_power: f64,
    /// Power floor used by dynamic-power mode during accel/decel, `0.0..=1.0`.
    pub min_power: f64,
    /// How many times to repeat the whole layer.
    pub passes: u32,
    /// Emit `M3` instead of `M4`.
    ///
    /// Mirrors LightBurn's "Constant Power Mode" checkbox. Off by default:
    /// `M4` lets the firmware scale power with actual speed, which is what
    /// keeps corners and line ends from over-burning on a moving-gantry
    /// machine. Turn it on for galvo work or firmware without `$32` laser mode.
    pub constant_power: bool,
    pub air_assist: bool,
    /// Z height offset for this layer, in millimetres.
    pub z_offset: f64,
    /// Additional Z step applied per pass, for cutting thick stock.
    pub z_step: f64,
    /// Kerf compensation in millimetres; positive offsets outward. (M5)
    pub kerf: f64,
    /// Lower numbers cut first when ordering by priority.
    pub priority: u32,

    // --- fill and image settings ---
    /// Distance between scan lines, in millimetres.
    ///
    /// The ideal value produces lines that just touch without overlapping.
    /// See also [`CutSettings::lines_per_inch`].
    pub interval: f64,
    /// Fill direction in radians, counter-clockwise from the X axis.
    pub fill_angle: f64,
    /// Extra travel at each end of a scan line, in millimetres, run with the
    /// laser off so the head is already at speed when it reaches the material.
    pub overscan: f64,
    /// Burn on both the forward and return sweep.
    pub bidirectional: bool,
    /// Run a second fill pass rotated 90 degrees.
    pub cross_hatch: bool,
    /// How image pixels are reduced to laser power.
    pub dither: DitherMode,
}

/// How a greyscale image is turned into laser output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DitherMode {
    /// Modulate power continuously with pixel brightness.
    ///
    /// The right choice for materials with real tonal range — anodised
    /// aluminium, painted steel, slate. On wood, where the response is sharply
    /// non-linear, it tends to look muddy and a dither reads better.
    #[default]
    Grayscale,
    /// Hard cut at 50%: on or off.
    Threshold,
    /// Ordered 8x8 Bayer matrix. Fast and regular; the crosshatch texture is
    /// visible but predictable.
    Ordered,
    /// Floyd-Steinberg error diffusion. The usual default for photographs.
    FloydSteinberg,
    /// Jarvis-Judice-Ninke. Diffuses over a wider area than Floyd-Steinberg —
    /// smoother gradients, slightly softer detail.
    Jarvis,
    /// Stucki. Similar reach to Jarvis with more contrast.
    Stucki,
    /// Atkinson. Diffuses only part of the error, giving higher contrast and
    /// cleaner whites. Suits engraving where faint dots would not fire anyway.
    Atkinson,
}

impl DitherMode {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Grayscale => "Grayscale",
            Self::Threshold => "Threshold",
            Self::Ordered => "Ordered",
            Self::FloydSteinberg => "Floyd-Steinberg",
            Self::Jarvis => "Jarvis",
            Self::Stucki => "Stucki",
            Self::Atkinson => "Atkinson",
        }
    }

    /// Every mode, for UI dropdowns.
    #[must_use]
    pub fn all() -> [Self; 7] {
        [
            Self::Grayscale,
            Self::Threshold,
            Self::Ordered,
            Self::FloydSteinberg,
            Self::Jarvis,
            Self::Stucki,
            Self::Atkinson,
        ]
    }
}

impl Default for CutSettings {
    fn default() -> Self {
        Self {
            mode: LayerMode::Line,
            // Deliberately timid defaults. A user who forgets to set speed and
            // power should get a faint under-burn they can correct, not a
            // full-power slow pass that starts a fire.
            speed: 600.0,
            max_power: 0.2,
            min_power: 0.0,
            passes: 1,
            constant_power: false,
            air_assist: false,
            z_offset: 0.0,
            z_step: 0.0,
            kerf: 0.0,
            priority: 0,
            // 0.1mm ≈ 254 lines per inch: a sane starting density for a diode
            // laser's spot, fine enough to look continuous without doubling the
            // job time for no visible gain.
            interval: 0.1,
            fill_angle: 0.0,
            overscan: 2.0,
            bidirectional: true,
            cross_hatch: false,
            dither: DitherMode::default(),
        }
    }
}

impl CutSettings {
    /// Clamp every field into a range the machine will accept.
    ///
    /// Called before toolpath generation. Invalid settings must fail here,
    /// where the UI can show them, rather than becoming G-code the firmware
    /// rejects halfway through a cut.
    pub fn sanitize(&mut self) {
        if !self.speed.is_finite() || self.speed <= 0.0 {
            self.speed = 600.0;
        }
        self.max_power = clamp01(self.max_power);
        self.min_power = clamp01(self.min_power);
        // A floor above the ceiling would make dynamic-power mode ramp the
        // wrong way.
        if self.min_power > self.max_power {
            self.min_power = self.max_power;
        }
        self.passes = self.passes.clamp(1, 1000);
        for v in [&mut self.z_offset, &mut self.z_step, &mut self.kerf] {
            if !v.is_finite() {
                *v = 0.0;
            }
        }

        // Below ~5 microns the scan line count explodes with no physical
        // benefit — no laser this targets has a spot that fine.
        if !self.interval.is_finite() || self.interval <= 0.0 {
            self.interval = 0.1;
        }
        self.interval = self.interval.max(0.005);
        if !self.fill_angle.is_finite() {
            self.fill_angle = 0.0;
        }
        if !self.overscan.is_finite() || self.overscan < 0.0 {
            self.overscan = 0.0;
        }
    }

    /// Scan density expressed as lines per inch, which is how engraving
    /// resolution is usually quoted.
    #[must_use]
    pub fn lines_per_inch(&self) -> f64 {
        if self.interval > 0.0 {
            MM_PER_INCH / self.interval
        } else {
            0.0
        }
    }

    /// Set the scan density from a lines-per-inch figure.
    pub fn set_lines_per_inch(&mut self, lpi: f64) {
        if lpi.is_finite() && lpi > 0.0 {
            self.interval = (MM_PER_INCH / lpi).max(0.005);
        }
    }
}

/// Millimetres per inch, for the LPI conversion.
const MM_PER_INCH: f64 = 25.4;

fn clamp01(v: f64) -> f64 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// One layer: a colour, a set of cut settings, and visibility flags.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Layer {
    pub index: u8,
    /// Display colour as linear RGBA.
    pub color: [f32; 4],
    pub settings: CutSettings,
    /// Send this layer to the machine. A layer can be visible but not output.
    pub output: bool,
    /// Draw this layer on the canvas.
    pub visible: bool,
}

impl Layer {
    /// Whether this is a T1/T2 tool layer, which is never output.
    #[must_use]
    pub fn is_tool_layer(&self) -> bool {
        usize::from(self.index) >= CUT_LAYER_COUNT
    }

    /// Layer name as shown in the UI: `00`–`29`, or `T1`/`T2`.
    #[must_use]
    pub fn name(&self) -> String {
        if self.is_tool_layer() {
            format!("T{}", usize::from(self.index) - CUT_LAYER_COUNT + 1)
        } else {
            format!("{:02}", self.index)
        }
    }

    /// Whether this layer should produce toolpath output.
    ///
    /// Tool layers are excluded unconditionally — that is their entire purpose,
    /// and honouring it here rather than at each call site means a future code
    /// path cannot accidentally burn a registration mark.
    #[must_use]
    pub fn should_output(&self) -> bool {
        self.output && !self.is_tool_layer()
    }
}

/// The default palette, cycling distinguishable hues across the cut layers.
///
/// Matches the spirit of LightBurn's ordering (black, blue, red, green…) so the
/// first few layers look familiar.
#[must_use]
pub fn default_layer_color(index: u8) -> [f32; 4] {
    const PALETTE: [[f32; 3]; 10] = [
        [0.00, 0.00, 0.00],
        [0.00, 0.35, 0.90],
        [0.90, 0.10, 0.10],
        [0.00, 0.65, 0.20],
        [0.95, 0.60, 0.00],
        [0.60, 0.20, 0.80],
        [0.00, 0.70, 0.70],
        [0.85, 0.35, 0.60],
        [0.45, 0.45, 0.10],
        [0.35, 0.35, 0.35],
    ];
    let rgb = PALETTE[usize::from(index) % PALETTE.len()];
    [rgb[0], rgb[1], rgb[2], 1.0]
}

/// Build the full default layer set: 30 cut layers plus T1/T2.
#[must_use]
pub fn default_layers() -> Vec<Layer> {
    (0..TOTAL_LAYERS)
        .map(|i| {
            let index = u8::try_from(i).expect("TOTAL_LAYERS fits in u8");
            Layer {
                index,
                color: default_layer_color(index),
                settings: CutSettings::default(),
                // Nothing is output until the user opts a layer in, so an
                // imported file cannot be sent to the laser by accident.
                output: false,
                visible: true,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_layers_are_never_output() {
        let layers = default_layers();
        let t1 = &layers[CUT_LAYER_COUNT];
        assert!(t1.is_tool_layer());
        assert_eq!(t1.name(), "T1");
        assert_eq!(layers[CUT_LAYER_COUNT + 1].name(), "T2");

        // Even if something flips the output flag, a tool layer must not burn.
        let mut forced = t1.clone();
        forced.output = true;
        assert!(!forced.should_output());
    }

    #[test]
    fn cut_layers_are_named_with_two_digits() {
        let layers = default_layers();
        assert_eq!(layers[0].name(), "00");
        assert_eq!(layers[7].name(), "07");
        assert_eq!(layers[29].name(), "29");
    }

    #[test]
    fn nothing_outputs_until_opted_in() {
        // An imported file must not be sendable to the laser by accident.
        assert!(default_layers().iter().all(|l| !l.should_output()));
    }

    #[test]
    fn sanitize_clamps_power_and_speed() {
        let mut s = CutSettings {
            speed: -5.0,
            max_power: 3.0,
            min_power: -1.0,
            passes: 0,
            ..Default::default()
        };
        s.sanitize();
        assert!(s.speed > 0.0);
        assert_eq!(s.max_power, 1.0);
        assert_eq!(s.min_power, 0.0);
        assert_eq!(s.passes, 1);
    }

    #[test]
    fn sanitize_stops_min_power_exceeding_max() {
        // A floor above the ceiling makes dynamic power ramp the wrong way.
        let mut s = CutSettings {
            max_power: 0.4,
            min_power: 0.9,
            ..Default::default()
        };
        s.sanitize();
        assert!(s.min_power <= s.max_power);
    }

    #[test]
    fn sanitize_rejects_non_finite_values() {
        let mut s = CutSettings {
            speed: f64::NAN,
            max_power: f64::INFINITY,
            z_offset: f64::NAN,
            kerf: f64::NEG_INFINITY,
            ..Default::default()
        };
        s.sanitize();
        assert!(s.speed.is_finite() && s.speed > 0.0);
        assert!(s.max_power.is_finite());
        assert_eq!(s.z_offset, 0.0);
        assert_eq!(s.kerf, 0.0);
    }

    #[test]
    fn defaults_are_timid() {
        // Forgetting to set power should under-burn, not start a fire.
        let s = CutSettings::default();
        assert!(
            s.max_power <= 0.25,
            "default power {} is too hot",
            s.max_power
        );
        assert_eq!(s.passes, 1);
        assert!(!s.constant_power, "M4 dynamic power is the safer default");
    }

    #[test]
    fn offset_fill_is_the_only_mode_still_unimplemented() {
        for mode in [
            LayerMode::Line,
            LayerMode::Fill,
            LayerMode::FillAndLine,
            LayerMode::Image,
        ] {
            assert!(
                mode.is_implemented(),
                "{} should be implemented",
                mode.label()
            );
        }
        assert!(!LayerMode::OffsetFill.is_implemented());
    }

    #[test]
    fn scanned_modes_are_the_ones_that_use_interval() {
        assert!(!LayerMode::Line.is_scanned());
        assert!(LayerMode::Fill.is_scanned());
        assert!(LayerMode::FillAndLine.is_scanned());
        assert!(LayerMode::Image.is_scanned());
    }

    #[test]
    fn lines_per_inch_round_trips_with_interval() {
        let mut s = CutSettings::default();
        s.set_lines_per_inch(254.0);
        assert!((s.interval - 0.1).abs() < 1e-9, "interval {}", s.interval);
        assert!((s.lines_per_inch() - 254.0).abs() < 1e-6);

        // A nonsense LPI must not produce an interval that hangs the filler.
        s.set_lines_per_inch(0.0);
        assert!((s.interval - 0.1).abs() < 1e-9, "unchanged by bad input");
        s.set_lines_per_inch(f64::INFINITY);
        assert!(s.interval >= 0.005);
    }

    #[test]
    fn sanitize_floors_the_scan_interval() {
        // A one-nanometre interval would try to allocate millions of scan lines
        // for no physical benefit.
        let mut s = CutSettings {
            interval: 1e-9,
            overscan: -4.0,
            fill_angle: f64::NAN,
            ..Default::default()
        };
        s.sanitize();
        assert!(s.interval >= 0.005, "interval {}", s.interval);
        assert_eq!(s.overscan, 0.0);
        assert_eq!(s.fill_angle, 0.0);
    }
}
