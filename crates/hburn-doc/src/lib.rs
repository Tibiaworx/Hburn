//! Document model for Hburn.
//!
//! Planned for milestone M1. Will own:
//!
//! - `Document` — shapes in a `SlotMap` keyed by generational `ShapeId`, plus
//!   30 cut layers (00-29) and two tool layers (T1/T2, previewed but never cut)
//! - `Shape` — transform, geometry, layer assignment, lock/visibility
//! - `Geometry` — path, image, text or group. Text and images stay live and
//!   re-editable; they lower to paths and scanlines only at toolpath time
//! - `CutSettings` — speed, min/max power, passes, interval, overscan,
//!   bidirectional, cross-hatch, kerf, tabs, z-step, air assist, priority
//! - Undo/redo via an `Edit` command trait with drag coalescing
//! - `.hburn` project serialization, versioned from the first commit
//!
//! Generational keys rather than `usize` indices are load-bearing: undo/redo
//! resurrects deleted shapes, and plain indices would silently alias.
