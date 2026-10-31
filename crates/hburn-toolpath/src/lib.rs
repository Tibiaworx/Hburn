//! Toolpath generation for Hburn.
//!
//! Planned for milestone M3 (Line mode) and M4/M5 (fills, optimizer).
//!
//! Pipeline, in order:
//!
//! 1. **Resolve** — walk the document, apply transforms, flatten to world-space
//!    geometry per layer, honouring `output`/`visible`/`locked`
//! 2. **Geometry ops** — kerf offset, tab/bridge insertion
//! 3. **Mode generation** — Line, Fill, OffsetFill, FillAndLine, Image
//! 4. **Optimize** — order by layer, group by, inner shapes first, travel
//!    minimization, best start point, overlap removal
//! 5. **Emit** — a `Vec<Op>` device-neutral IR
//!
//! The IR is the seam between geometry and machine specifics: everything
//! upstream is geometry, everything downstream is dialect-dependent. The
//! preview renderer consumes the same IR, so what the user sees is exactly
//! what will run.

pub mod fill;
pub mod generate;
pub mod ir;
pub mod material_test;

pub use fill::{FillOptions, Span, generate_fill};
pub use generate::{GenerateOptions, ToolpathError, generate};
pub use ir::{LaserMode, Op, Toolpath};
pub use material_test::{
    Card, Labels, MAX_STEPS, MaterialTest, MaterialTestError, Sweep, TestMode,
};
