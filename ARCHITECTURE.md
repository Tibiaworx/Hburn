# Hburn — what this code does

A technical walkthrough of the codebase. For build instructions and the roadmap, see
[README.md](README.md).

---

## The problem it solves

Driving a laser cutter takes three separate jobs:

1. **Design** the artwork — draw it, or import vector/raster files and arrange them on the bed.
2. **Decide how to burn it** — per-layer speed, power, number of passes, cut order, whether a
   shape is an outline to follow or a region to fill with scan lines.
3. **Send it to the machine** — turn the above into G-code and stream it over serial while
   monitoring position, catching errors, and being able to stop.

The usual open-source answer is to chain three tools: Inkscape for the design, a G-code
plugin for the toolpaths, and a separate sender for the machine. Each hand-off loses
information — the sender has no idea what a shape *was*, only what coordinates it became.
LightBurn does all three in one application, which is why people pay for it, but it is
closed-source, per-seat licensed, and Windows/macOS only.

Hburn does all three in one Rust application, scoped to GRBL-family controllers.

**Current state: milestone M0.** The foundations work and the app runs, but it cannot cut
anything yet — toolpath generation and G-code output arrive in M3. Concretely, what exists
today is the geometry core, the machine-communication layer, and a working GPU canvas and
console.

---

## Shape of the codebase

A Cargo workspace of ten crates. The split is not cosmetic — it enforces two properties
that matter for a project this size:

- **The whole pipeline from import to G-code is headless.** No crate between
  `hburn-import` and `hburn-post` knows a GUI exists. You can load a file, generate
  toolpaths, and produce G-code in a test with no window and no GPU.
- **The device layer is testable without hardware.** Everything talks to a `Transport`
  trait, and there is an in-process GRBL emulator behind it.

```
crates/
  hburn-geom       2D primitives, flattening, polylines, containment    ← done
  hburn-doc        document model, layers, cut settings, undo/redo      ← M1
  hburn-import     SVG and bitmap import, bitmap tracing               ← done; DXF/.lbrn ahead
  hburn-raster     image adjustment, dithering, scanline generation     ← done
  hburn-toolpath   cut settings + geometry → toolpath IR                ← M3
  hburn-post       toolpath IR → G-code, per firmware dialect           ← M3
  hburn-device     transports, dialects, streaming state machine        ← done
  hburn-render     wgpu scene renderer for the canvas                   ← done
  hburn-ui         egui panels, tools, viewport interaction             ← done
  hburn-app        binary entry point                                   ← done
```

Crates marked M1–M4 currently contain only module documentation describing what will live
there. They are placeholders on purpose: the dependency graph and the seams are settled
now, so later work slots in rather than forcing a reorganisation.

---

## How data flows

```
import ──▶ Document ──▶ Resolve ──▶ Toolpath IR ──▶ Post ──▶ G-code ──▶ Device
             │           (flatten,    (Move/Cut/       (dialect)         (stream)
             │            kerf,        Power/Dwell)         │                │
             ▼            tabs, fill)       │               ▼                ▼
          Renderer                          └──────────▶ Preview        live status
          (wgpu)                                         (simulate)      (5Hz poll)
```

The **toolpath IR** is the pivot of the whole design. Upstream of it, everything is
geometry and intent — shapes, layers, "this layer is a 300mm/min cut at 60% power".
Downstream, everything is machine-specific — `G1 X10.5 Y3 F300 S600`, whether this
firmware wants `M3` or `M4`, what its maximum S value is.

Putting a hard boundary there buys two things:

- **Adding a firmware dialect touches one crate.** grblHAL and FluidNC differ from classic
  GRBL in status-report fields and a handful of M-codes. Those differences live in
  `hburn-post` and `hburn-device` and nowhere else.
- **The preview is trustworthy.** The preview window renders the *same IR* that the
  post-processor consumes. It is not a separate approximation that can drift out of sync
  with reality — a class of bug that is expensive when the feedback loop is a scorched
  workpiece.

---

## Conventions fixed on day one

These are cheap to establish now and brutal to change later, so they are stated once and
enforced everywhere:

| Convention | Value | Why |
|---|---|---|
| Units | `f64` millimetres | Inches are a display-layer conversion only, never stored |
| Axes | Y-up, origin at bed front-left | Machines configured otherwise are handled by the post-processor |
| Angles | Radians, CCW positive | — |
| Winding | CCW = positive area = outer contour | CW denotes a hole |
| IDs | Generational arena keys | Undo/redo resurrects deleted shapes; bare indices would silently alias |

---

## The crates that exist today

### `hburn-geom` — the geometry foundation

Deliberately **re-exports [kurbo](https://docs.rs/kurbo)'s primitives** rather than
defining parallel `Point`/`Affine`/`Rect` types. Kurbo's curve maths is mature and well
tested; duplicating it would only add conversion noise at every crate boundary. What this
crate adds is the laser-specific layer on top.

**`Polyline`** is the workhorse. Once curves are flattened, everything downstream —
offsetting, boolean ops, fill scan lines, travel optimisation, G-code emission — operates
on polylines. A closed polyline does *not* repeat its start point, and construction
normalises away duplicate vertices, because zero-length segments break winding
calculation and offsetting.

**Two separate flattening tolerances**, and the distinction is load-bearing:

- `render_tolerance(px_per_mm)` scales with zoom. A circle at 10% zoom needs far fewer
  segments than the same circle filling the screen.
- `MACHINE_TOLERANCE_MM` is fixed at 0.01mm regardless of what the user is looking at.

Conflating them either wastes GPU time when zoomed out or — much worse — emits inaccurate
G-code when zoomed in.

**`ContainmentTree`** answers "which contour is inside which", which the optimizer needs
for the *inner shapes first* rule. This has a physical cost when wrong: cut a part's
outline before its interior holes and the part drops through the honeycomb mid-job, so the
remaining hole cuts land on nothing.

Getting containment right required not using the obvious approach. The centroid of a
concave shape — a crescent, a `U` — can fall outside the shape entirely, which would make
the nesting tree wrong. Instead `representative_interior_point()` casts a horizontal ray
through the vertical midpoint and takes the middle of the first genuinely interior span.
There is a test that builds a `U`, asserts the computed point is inside, and then asserts
the centroid is *not* — documenting why the simple version was rejected.

### `hburn-device` — talking to the machine

Three independently testable layers:

**`Transport`** — deliberately tiny: read bytes, write bytes. Serial today via the
`serialport` crate; telnet and WebSocket for FluidNC later. Small enough that all three
fit behind it without contortion.

**`Dialect`** — firmware-specific parsing. `Grbl11` decodes status reports
(`<Run|MPos:23.0,1.0,0.0|Bf:14,120|FS:500,1000>`), classifies responses, and — importantly
— maps `error:N` and `ALARM:N` to human-readable text. A bare code number is useless to
someone standing at a machine wondering why their job stopped, so `error:9` surfaces as
*"G-code locked out during alarm or jog state"*.

One subtlety handled here: GRBL reports **either** `MPos` **or** `WPos`, never both, and
converting between them needs the `WCO` offset — which can appear *later in the same
report*. A naive single-pass parse applies a zero offset and silently reports the wrong
position. Parsing defers the conversion until every field is read, and there is a test
with `WCO` after `WPos` specifically to pin that down.

**`MockTransport`** — an in-process GRBL 1.1 emulator, and the most valuable testing asset
in the repo. It handles line-buffered commands with `ok` responses, real-time control
characters, status reports, and models the 128-byte receive buffer so character-counting
accounting bugs surface in a unit test rather than as a ruined workpiece. Faults are
injectable: reply `error:N` to the *n*-th command, or raise an alarm after *n* commands.

It also reproduces GRBL's alarm lockout: once alarmed, G-code is refused with `error:9`
until `$X` unlocks it. That is tested, because auto-unlocking would be a genuine safety
bug.

*Known limitation:* the mock ignores modal `G90`/`G91` and applies motion words
absolutely, so two relative `X10` jogs both report X=10. It is documented as "not a motion
simulator". This needs fixing in M3, when the streamer depends on accurate simulation.

### `hburn-render` — the canvas

A wgpu line-rendering pipeline, split so that the interesting logic stays testable without
a GPU:

- **`LineBatch`** accumulates world-space geometry. Pure data, fully unit-tested.
- **`Camera`** maps millimetres to pixels. No rotation — a laser bed is viewed square-on,
  always — so the world-to-clip transform collapses to a per-axis multiply-add rather than
  a matrix.
- **`SceneRenderer`** owns the wgpu pipeline and does nothing but upload and draw.

The grid spacing adapts to zoom, walking the 1-2-5-10 sequence so intervals stay mentally
divisible (1, 2, 5, 10, 20, 50mm) instead of landing on 3.7mm. Grid lines are placed at
**absolute world multiples**, not relative to the viewport — otherwise the grid slides
against the bed while panning, which reads as the *artwork* moving and makes the canvas
feel unanchored. There is a test for exactly that.

The grid is also clipped to the visible region rather than drawn across the whole bed. At
high zoom on a large bed the difference is millions of vertices versus a few thousand.

### `hburn-ui` — the front end

egui with `egui_dock` for the docked layout, and a wgpu paint callback that draws the
canvas inside egui's own render pass.

**The device thread is the important part.** The transport is owned by a dedicated thread
and never touched from the UI, communicating over `crossbeam-channel`. This is not
tidiness: egui redraws on demand and can stall for tens of milliseconds behind a font
atlas rebuild or a file dialog, and a laser mid-cut cannot wait for that. Status polling
runs at 5 Hz — the documented ceiling for classic GRBL, since polling harder floods the
serial link and starves the motion planner.

Real-time control bytes (`!` hold, `~` resume, `0x18` reset, `0x85` jog cancel) bypass the
send queue entirely. A feed hold that waits its turn behind buffered motion is not a feed
hold.

Jogging uses `$J=` rather than `G91 G0`, because `$J=` runs outside the modal G-code state.
Jogging with raw `G91` would leave the parser in relative mode and corrupt the next job's
coordinates.

---

## A bug worth documenting

The first time the app ran, clicking **Simulator** did nothing. The button took focus and
no connection happened.

The cause was structural rather than a typo. egui is *reactive* — it only runs a frame when
something asks it to. The sequence deadlocked:

1. User clicks Connect. A frame runs, the command is sent to the device thread.
2. egui goes idle. Nothing has requested another frame.
3. The device thread connects and emits `Connected` into the channel.
4. Nothing ever reads it. The UI cannot start polling because it does not know it is
   connected, and it cannot learn it is connected because it is not polling.

The fix is a wake callback: the device thread calls `ctx.request_repaint()` after every
event it emits. To make it impossible to forget at an individual call site, all emissions
go through an `EventSink` that pairs the channel with the waker — the type exists
specifically to prevent the bug from returning, and there is a regression test asserting
at least one wake per event.

This is the kind of failure that unit tests do not catch and that only appears when you
actually run the thing.

---

## Testing strategy

| Layer | Approach |
|---|---|
| Geometry | Property tests; a corpus of pathological inputs (self-intersecting, near-tangent, tiny segments) in CI |
| Post-processor | Golden-file snapshots — a fixture document plus a fixed device profile must produce byte-identical G-code |
| Device | `MockTransport` unit tests, then `grbl-sim`, then real hardware at each milestone |
| Import | Round-trip corpus of SVG/DXF with rendered-output comparison |
| End-to-end | Headless: load fixture → toolpath → post → stream to mock → assert completion. No GUI, no hardware |
| Manual | Cut a calibration square on real hardware and measure it. Kerf, scaling and origin bugs only show up in material |

Currently 84 tests, clippy clean.

---

## Safety

This software drives a device that can start a fire. Two rules are enforced in
`hburn-device` rather than left to the UI, where a future refactor could quietly drop
them:

- An `ALARM` state locks out G-code until the operator explicitly clears it. Nothing
  auto-unlocks.
- Real-time control bytes bypass the send queue, so a stop request is never stuck behind
  buffered motion.

Never leave a running laser unattended.

---

## Provenance

Built clean-room from LightBurn's public documentation and observed behaviour. No
decompilation, and no reuse of its assets, icons, or strings. Reading the `.lbrn` file
format — which is plain XML — for import interop is planned in M2.

Licensed MIT OR Apache-2.0.
