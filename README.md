# Hburn

A native laser design and control suite for GRBL-class controllers, in Rust.

Targets feature parity with [LightBurn](https://lightburnsoftware.com/), scoped to
GRBL-family firmware: classic GRBL 1.1, grblHAL, and FluidNC. One application for the
whole job — design the artwork, assign per-layer cut settings, generate optimized
toolpaths, and stream them to the machine with live feedback.

![Artwork on the bed, with each layer's cut settings beside it](docs/images/design.png)

> **Status: usable from artwork to burn on GRBL 1.1.** Import or draw the artwork, set how
> each layer burns — cut lines, fill, or engrave a picture — preview the toolpath, frame it on
> the material, then run it with live progress and a working stop. Still ahead: DXF import,
> offset fill, kerf and tabs, node editing, and grblHAL/FluidNC-specific support.
>
> No laser required to try it: **Simulator** in the Control panel attaches a built-in GRBL 1.1
> emulator that runs the whole workflow.

Runs on Linux, Windows and macOS from one codebase. Linux ships as an
[AppImage](#installing-on-linux); the two things worth reading before plugging a
machine in are the [serial group](#talking-to-the-laser) and the desktop portal.

## A look around

**Preview before burning.** The canvas shows the generated toolpath, not the drawing: cuts in
their layer colour, travel moves in red, with the time and distance it will take. The machine's
state and a Stop button stay in the top corner whichever panel is open.

![The generated toolpath, ready to run on the simulator](docs/images/job-preview.png)

**Trace a picture into something to cut.** The proposed outlines are drawn over the image as
the settings change.

![Tracing a bitmap into outlines](docs/images/trace.png)

**Find the right settings for a material.** A test card burns a grid of squares, speed one way
and power the other, with the values engraved beside it.

![Setting up a material test card](docs/images/material-test.png)

### What it does

- **Design** — import SVG and bitmaps; draw rectangles, ellipses, polygons and text; move,
  scale, rotate, snap, align and group, with undo. Projects save as `.hburn`.
- **Cut settings** — per layer: line, fill, fill and line, or image engraving with a choice of
  dithering. Save a layer's settings as a material and reuse them.
- **Positioning** — start from machine zero, the head, or an origin set on the material, with
  any corner, edge or centre of the job landing there. *Frame* traces the outline first, with
  the laser off unless told otherwise.
- **Machine** — jogging, homing, a motorised Z with per-layer offsets, and a hold-to-fire test
  beam for checking focus. Curves are sent as G2/G3 arcs so the head does not hesitate.

The interface follows the desktop's light or dark setting.

## Installing on Linux

Grab `Hburn-<version>-x86_64.AppImage` from the releases page and run it:

```bash
chmod +x Hburn-0.2.0-x86_64.AppImage
./Hburn-0.2.0-x86_64.AppImage
```

No install step and no root. The AppImage bundles only the application itself —
graphics and the display server come from the host, so it follows whatever the
system already has rather than shipping a second copy that can disagree with the
kernel driver.

It needs, from the distribution:

- **A GPU driver.** The canvas is wgpu, which prefers Vulkan and falls back to
  OpenGL, so a stock Mesa install is enough. For the Vulkan path:
  `mesa-vulkan-drivers` (Debian/Ubuntu, Fedora) or `vulkan-radeon` /
  `vulkan-intel` / `nvidia-utils` (Arch). `vulkaninfo --summary` says whether it
  is there. Pin the choice with `WGPU_BACKEND=gl` or `=vulkan` if the driver
  picked automatically turns out to be the flaky one.
- **`xdg-desktop-portal`, plus a backend** (`xdg-desktop-portal-gtk`, `-kde` or
  `-gnome`). This is what draws the Open and Save dialogs; without it the file
  menu opens nothing. Every mainstream desktop installs it already.

### Talking to the laser

Serial devices belong to a group, and a fresh account is not in it. Without
that, Connect fails with a permission error:

```bash
sudo usermod -aG dialout $USER   # Debian, Ubuntu, Mint
sudo usermod -aG uucp $USER      # Arch, Fedora, openSUSE
```

Log out and back in — group membership is picked up at login, so a new terminal
is not enough. Confirm with `groups`.

**Do not run Hburn with `sudo` to get around this.** It works, and it means the
process driving a device that can start a fire is running as root, with its
settings written to root's home where the next normal launch will not find them.

**`sg dialout` and `newgrp` do not work either**, and they fail in a way that
does not look like a permissions problem: serial starts working and *file
dialogs stop*. Both are setuid binaries, and exec'ing one clears the kernel's
dumpable flag. The desktop portal identifies its caller by reading
`/proc/<pid>/root`, which then returns `EPERM`, so every Open and Save is
refused with `AccessDenied` — an error that says nothing about how the program
was launched. Log out and back in instead. If the machine is needed before
that, an ACL grants the port without touching how the process starts:

```bash
sudo setfacl -m u:$USER:rw /dev/ttyUSB0   # until the device is replugged
```

GRBL boards enumerate as `/dev/ttyUSB*` (CH340, FTDI) or `/dev/ttyACM*` (native
USB, e.g. an Arduino Uno clone). The Control panel lists USB adapters first, so the
machine is usually already selected when the panel opens. Legacy `/dev/ttyS*`
nodes that the kernel never probed are hidden — Linux registers 32 of them
whether the hardware exists or not, and an unfiltered list buries the real port.

### Where settings live

Both honour the XDG variables, so a machine that relocates them is followed
rather than overridden.

| What | Path |
|---|---|
| Material library | `${XDG_CONFIG_HOME:-~/.config}/Hburn/materials.json` |
| Machine settings and window state | `${XDG_DATA_HOME:-~/.local/share}/hburn/app.ron` |

The capitalisation really does differ between the two: eframe lowercases the
application name when it derives its own state directory, and the material
library does not go through eframe.

### Wayland and X11

One binary handles both. winit chooses at startup from the standard environment
variables, preferring Wayland when `WAYLAND_DISPLAY` is set. To fall back to
X11 — worth trying first if the window misbehaves under a compositor — clear it
for the one run, which sends it through XWayland:

```bash
WAYLAND_DISPLAY= ./Hburn-0.2.0-x86_64.AppImage
```

(There is no `WINIT_UNIX_BACKEND` any more; winit dropped it in 0.29 in favour
of the variables above.)

## Building

Requires Rust 1.93+.

On Linux, the serial layer enumerates ports through udev, so its headers have to
be present. Nothing else is needed — the file dialogs go through the desktop
portal over D-Bus rather than linking GTK:

```bash
sudo apt install build-essential pkg-config libudev-dev     # Debian, Ubuntu
sudo dnf install gcc pkgconf-pkg-config systemd-devel       # Fedora
sudo pacman -S base-devel pkgconf systemd-libs              # Arch
```

```bash
cargo run -p hburn-app
```

Or open a file directly:

```bash
cargo run -p hburn-app -- drawing.svg
```

**A first run, with no hardware:**

1. **File ▸ Import artwork…** — an SVG, where distinct stroke colours become distinct
   layers, or a bitmap: PNG, JPEG, WebP, BMP, GIF, TIFF, TGA, QOI, PNM. A file with the
   wrong extension or none at all is identified by its contents rather than refused.
2. **Cuts & Layers** — tick *Output* on the layers you want cut, and set speed and power.
   Nothing outputs until you opt it in, so an imported file can't reach the laser by accident.
3. **Job ▸ Generate** — builds the toolpath and posts it to G-code. The canvas switches to
   preview: cuts in layer colour, travel moves in red. Drag *Scrub* to step through it.
4. **Control ▸ Simulator** — attaches the built-in GRBL 1.1 emulator.
5. **Job ▸ Run** — streams the program with live progress.

**Save G-code…** writes the program out if you'd rather send it with something else.

### Two ways to burn a bitmap

They are different operations, not settings of one:

- **Engrave** — set the image's layer to *Image* mode in **Cuts & Layers**. The head sweeps
  the whole picture and modulates power per pixel, burning it into the surface.
- **Trace** — select the image and choose **Edit ▸ Trace image to outlines…**. This finds
  the boundary between ink and background and produces closed contours, which is what cuts
  a shape *out*. Threshold is the setting worth tuning; the dialog reports how many
  outlines each adjustment produces. The image is left in place, so you can retrace at a
  different threshold without re-importing, and the outlines land on their own layer
  because cutting and engraving want different speed and power.

```bash
cargo test --workspace
```

### Packaging the AppImage

Needs [appimagetool](https://github.com/AppImage/appimagetool/releases) on
`PATH`. Writes `dist/Hburn-<version>-x86_64.AppImage`:

```bash
packaging/linux/build-appimage.sh
```

Without appimagetool, `--runtime-from <AppImage>` reuses the runtime inside an
AppImage already on hand, such as the last release, and packs with `mksquashfs`.

Build on the oldest distribution the AppImage should run on: it needs a glibc at
least as new as the one it was built against.

Pass `--skip-build` to package a binary already in `target/release`. The
AppDir under `packaging/linux/` also holds the `.desktop` entry and the
`application/x-hburn` MIME type, so an integrated AppImage picks up `.hburn`
files by double-click.

Deliberately, nothing is bundled but the binary. Everything it links against —
libc, libudev, libcap — is on the AppImage excludelist and comes from the host,
and the graphics stack is `dlopen`ed at run time. Bundling a Vulkan loader or a
libudev is how an AppImage ends up newer than the kernel driver it has to talk
to.

## Architecture

A Cargo workspace. The organising principle is that **the entire pipeline from import to
G-code is headless and testable without a GUI**, and the device layer is testable without
hardware.

| Crate | Responsibility | Status |
|---|---|---|
| `hburn-geom` | 2D primitives, flattening, polylines, containment analysis | ✅ |
| `hburn-doc` | Document model, layers, cut settings, undo/redo | ✅ |
| `hburn-import` | SVG and bitmap import, bitmap tracing | ✅ · DXF ahead |
| `hburn-raster` | Image adjustment, dithering, scanline generation | ✅ |
| `hburn-text` | System fonts, text to outlines | ✅ |
| `hburn-toolpath` | Cut settings + geometry → device-neutral toolpath IR | ✅ · line, fill, image |
| `hburn-post` | Toolpath IR → G-code, per dialect | ✅ · GRBL |
| `hburn-device` | Transports, dialects, character-counting streamer | ✅ · grblHAL/FluidNC ahead |
| `hburn-render` | wgpu canvas and toolpath preview | ✅ |
| `hburn-ui` | egui panels, viewport, editing tools, job control | ✅ · node editing ahead |
| `hburn-app` | Binary entry point | ✅ |

The whole path from import to G-code is headless and covered by an end-to-end test that
runs with no window and no laser attached:

```bash
cargo test -p hburn-post --test end_to_end -- --nocapture
```

That prints the actual bytes a 20mm calibration square would send to a machine. The
streaming layer is likewise tested against the built-in emulator, including rejected lines
and alarms mid-job.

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
| **M1** ✅ | Document model, undo/redo, selection, transform handles, shape creation, snapping |
| **M2** | SVG/DXF/raster import, `.hburn` project save/load — all but DXF done |
| **M3** ✅ | Cut settings, Line mode, toolpath IR, GRBL post, streaming, preview — **first usable release** |
| **M4** | Fill / offset fill modes, image dithering, raster engraving, grblHAL + FluidNC — fill, dithering and engraving done |
| **M5** | Cut optimization, kerf, tabs, test generators, macros, job estimation — material test landed early |
| **M6** | Node editing, booleans, text, arrays, align — text, align and bitmap trace landed early |
| **M7** | Art library, variable text, barcodes, rotary, print-and-cut, camera |

## Safety

This software drives a device that can start a fire. These rules are enforced below the
UI, in `hburn-device` and the device thread, rather than left to which buttons are enabled:

- An `ALARM` state locks out G-code until the operator explicitly clears it. Nothing
  auto-unlocks.
- Real-time control bytes (feed hold, soft reset) bypass the send queue entirely, so a
  stop request is never stuck behind buffered motion.
- A job ends when its machine does. A reset, a pulled cable or a controller restart drops
  the job for good; it never resumes from the middle on the next connection.
- Nothing is spliced into a running job. Jogs, origin changes and typed commands are
  refused until it finishes.
- Laser mode (`$32=1`) is checked before every job and frame. Without it GRBL keeps the
  beam lit between cuts.

Never leave a running laser unattended.

## Notes on provenance

Built clean-room from LightBurn's public documentation and observed behaviour. No
decompilation, and no reuse of its assets, icons, or strings. Reading the `.lbrn` file
format (plain XML) for import interop is planned in M2.

## Licence

Licensed under either of

- MIT licence ([LICENSE-MIT](LICENSE-MIT))
- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))

at your option. Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in this work shall be dual licensed as above, without any
additional terms or conditions.
