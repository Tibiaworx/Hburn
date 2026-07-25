//! G-code post-processors for Hburn.
//!
//! Planned for milestone M3. Turns the `hburn-toolpath` IR into text for a
//! specific firmware dialect.
//!
//! Owns, and is the *only* place that owns:
//!
//! - G20/G21 units and G90/G91 distance mode
//! - M3 constant vs M4 dynamic laser power
//! - Scaling normalized `0.0..=1.0` power to the machine's `$30` max-S value
//! - Arc emission (G2/G3) versus flattening to line segments
//! - M8/M9 air assist and per-device custom start/end G-code
//! - Number formatting precision and optional line numbering
//!
//! Verified by golden-file snapshot tests: a fixture document plus a fixed
//! device profile must produce byte-identical output across refactors.
