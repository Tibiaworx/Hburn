//! Artwork import for Hburn.
//!
//! Planned for milestone M2. Each format lowers into [`hburn_doc`] shapes:
//!
//! | Format          | Backing crate | Notes                                          |
//! |-----------------|---------------|------------------------------------------------|
//! | SVG             | `usvg`        | Refs/styles/transforms pre-resolved for us     |
//! | DXF             | `dxf`         | LINE, LWPOLYLINE, CIRCLE, ARC, SPLINE, INSERT  |
//! | PNG/JPG/BMP/GIF | `image`       | Stays live; lowered to scanlines at cut time   |
//! | `.lbrn`/`.lbrn2`| `quick-xml`   | LightBurn interop                              |
//!
//! Bitmap tracing (M6) goes through `vtracer`.
