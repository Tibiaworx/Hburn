# Hburn

A native laser design and control suite for GRBL-class controllers, in Rust.

Targets feature parity with [LightBurn](https://lightburnsoftware.com/), scoped to
GRBL-family firmware: classic GRBL 1.1, grblHAL, and FluidNC. One application for the
whole job — design the artwork, assign per-layer cut settings, generate optimized
toolpaths, and stream them to the machine with live feedback.

> **Status: M0.** The foundations are in place and the app runs. It cannot cut anything
> yet — toolpath generation and G-code output land in M3. See the roadmap below.

## Building

Requires Rust 1.93+.

```bash
cargo run -p hburn-app
```

No hardware needed to try it: click **Simulator** in the console panel to attach an
in-process GRBL 1.1 emulator.

```bash
cargo test --workspace
```

## Architecture

A Cargo workspace. The organising principle is that **the entire pipeline from import to
G-code is headless and testable without a GUI**, and the device layer is testable without
hardware.

| Crate | Responsibility | Status |
|---|---|---|
| `hburn-geom` | 2D primitives, flattening, polylines, containment analysis | M0 ✅ |
| `hburn-doc` | Document model, layers, cut settings, undo/redo | M1 |
| `hburn-import` | SVG, DXF, raster, `.lbrn` import; bitmap tracing | M2 |
| `hburn-raster` | Image adjustment, dithering, scanline generation | M4 |
| `hburn-toolpath` | Cut settings + geometry → device-neutral toolpath IR | M3 |
| `hburn-post` | Toolpath IR → G-code, per dialect | M3 |
| `hburn-device` | Transports, firmware dialects, streaming state machine | M0 ✅ |
| `hburn-render` | wgpu scene renderer for the canvas | M0 ✅ |
| `hburn-ui` | egui panels, tools, viewport interaction | M0 ✅ |
| `hburn-app` | Binary entry point | M0 ✅ |

```
import ──▶ Document ──▶ Resolve ──▶ Toolpath IR ──▶ Post ──▶ G-code ──▶ Device
             │           (flatten,    (Move/Cut/       (dialect)         (stream)
             │            kerf,        Power/Dwell)         │                │
             ▼            tabs, fill)       │               ▼                ▼
          Renderer                          └──────────▶ Preview        live status
          (wgpu)                                         (simulate)      (5Hz poll)
```

The **toolpath IR** is the key seam: everything upstream of it is geometry, everything
downstream is machine-specific. The preview renders the same IR that gets posted, so what
you see is what will run.

## Conventions

Fixed on day one, because they are expensive to change later:

- **Units** — millimetres as `f64` internally. Inches are display-only.
- **Axes** — Y-up, origin at bed front-left. Machines configured otherwise are handled by
  the post-processor.
- **Angles** — radians, counter-clockwise positive.
- **Winding** — counter-clockwise is positive area and denotes an outer contour.
- **IDs** — generational arena keys, never bare indices (undo/redo resurrects shapes).

## Roadmap

| Milestone | Deliverable |
|---|---|
| **M0** ✅ | Workspace, geometry core, GRBL dialect + mock transport, wgpu canvas with bed grid, serial console with jogging |
| **M1** | Document model, undo/redo, selection, transform handles, shape creation, snapping |
| **M2** | SVG/DXF/raster import, `.hburn` project save/load |
| **M3** | Cut settings, Line mode, toolpath IR, GRBL post, streaming, preview — **first usable release** |
| **M4** | Fill / offset fill modes, image dithering, raster engraving, grblHAL + FluidNC |
| **M5** | Cut optimization, kerf, tabs, test generators, macros, job estimation |
| **M6** | Node editing, booleans, text, arrays, align, bitmap trace |
| **M7** | Art library, variable text, barcodes, rotary, print-and-cut, camera |

## Safety

This software drives a device that can start a fire. Two rules are enforced in
`hburn-device` rather than left to the UI:

- An `ALARM` state locks out G-code until the operator explicitly clears it. Nothing
  auto-unlocks.
- Real-time control bytes (feed hold, soft reset) bypass the send queue entirely, so a
  stop request is never stuck behind buffered motion.

Never leave a running laser unattended.

## Notes on provenance

Built clean-room from LightBurn's public documentation and observed behaviour. No
decompilation, and no reuse of its assets, icons, or strings. Reading the `.lbrn` file
format (plain XML) for import interop is planned in M2.

## Licence

MIT OR Apache-2.0.
