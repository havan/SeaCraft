# SeaCraft roadmap

Where SeaCraft is and what comes next. Update it when a milestone task lands. Results are not validated;
see [`DISCLAIMER.md`](DISCLAIMER.md).

## Works today

- Hull modelling on a subdivision control net: FREE!ship's hybrid Loop / Catmull-Clark scheme, layers,
  creases, `.fef` read and write, parametric generator, example hulls.
- Desktop modeller: four linked viewports, control-point dragging with undo, split face and insert edge,
  docks, autosave and crash recovery.
- Hydrostatics, cross curves, GZ with free trim, IMO A.749 and IS Code weather criteria.
- Heel under trial weights: the equilibrium heel (or loll, or capsize), free to trim, in the window's Heel and
  righting arm view with B, G and the righting lever drawn live, on the command line (`seacraft heel`) and over MCP.
- Loading conditions with tanks and free-surface correction; deterministic lost-buoyancy damage stability.
- Floodable length curves for spacing watertight bulkheads, upright and free to trim, with the permissible length
  and a bulkhead check, in the window's Floodable length view (bulkheads dragged along the plot), the design
  report, on the command line (`seacraft floodable`) and over MCP.
- Resistance by Holtrop-Mennen, Michell thin-ship theory and Savitsky; a hull optimiser.
- The far-field thin-ship wave pattern behind a hull or catamaran (PNG, SVG contours, VTK), with the speed
  regime, wash height and catamaran interference: command line, MCP, the window's Wave pattern view, and the
  design report.
- Strip-theory heave and pitch motions, irregular head seas, MSI.
- Lines plans (SVG, DXF, IGES), mesh exports (OBJ, STL, 3MF, PLY, HTML), an HTML design report.
- Full-size building patterns: station moulds with the skin deducted, profile and raked transom, as a PDF
  tiled over ordinary paper, one page a pattern, SVG or DXF; the table of offsets as a PDF.
- Plywood panels laid flat from a hard-chine hull, with measurements, nesting onto plywood sheets and cutting
  files; an estimate of materials and weight (shell, glass and resin, seams, plywood sheets) that goes into a
  loading condition.
- English and Turkish in the window, on the command line and in every document SeaCraft writes.
- A command line, a loopback control channel, and an MCP server for AI agents.

## Next

### M1: Validate the numbers

The most important milestone: most results have never been compared with reality.

- [x] Compare hydrostatics and GZ with a published or independently computed hull: the Wigley hull's published
  equation, by closed forms over drafts and an independent GZ integration to 80° (`docs/oracles.md` §44, §45).
- [x] Compare Holtrop-Mennen and Savitsky with published worked examples: Holtrop & Mennen (1982), Holtrop (1984),
  Molland et al. (2011) (`docs/oracles.md` §42, §43).
- [x] Compare Michell with published Wigley hull data: Kajitani et al. (1983) towing tests and an independent
  computation (`docs/oracles.md` §39).
- [x] Compare seakeeping RAOs with published experiments: strip theory on Wigley I and III in head waves at
  Fn 0.2 to 0.4, coefficients, wave loads and motions each against Journée (1992) towing tests
  (`docs/oracles.md` §46).
- Done when each area has at least one oracle in `docs/oracles.md` with a checkable published source,
  and `DISCLAIMER.md` and the README say exactly what is covered.

M1 is done (2026-11-20): every area above has an oracle with a checkable published source, and `DISCLAIMER.md`
and the README say what each covers. Most results are still not compared with real vessels; see the gap review.

### M2: Viewport performance

The viewport is smooth on small hulls at the default subdivision level, and slow on larger hulls and at higher
levels. Orbiting in a real window, release build, 1600 x 1000, vsync off, RTX 3070 Ti, on a machine also running
other work, median frame time and fps with the waterline cached:

| Hull | Level 3 | Level 4 |
|---|---|---|
| `demo-hull` | 5 ms, about 200 fps | 18 ms, about 55 fps |
| `wigley` | 22 ms, about 45 fps | 80 ms, about 12 fps |
| `container-230m` | 37 ms, about 27 fps | 125-165 ms, 6-8 fps |

`cargo run --release -p seacraft-gui --example orbit_bench -- HULL.fef LEVEL` takes these numbers, and
`crates/seacraft-gui/tests/perf.rs` splits the cost per frame. The CPU is the limit, not the GPU.

The hull is now drawn on the GPU, and each view keeps its waterline as one tessellated mesh. These numbers
describe one machine: Linux, RTX 3070 Ti on Vulkan, release build, 1600 x 1000, vsync off, load average 2 to 12
from other work. No integrated GPU was available. The GPU path has not been run on Windows or macOS, and
`--no-gpu-hull` draws the hull the old way. Before is `--no-gpu-hull` in the same build, alternated with the GPU
path; each cell is the range of the medians of separate runs, frame time then CPU time per frame:

| Hull | Level | Before: frame, CPU | After: frame, CPU |
|---|---|---|---|
| `demo-hull` | 3 | 4.1-5.3 ms, 3.9-5.0 ms | 2.0-2.3 ms, 1.7-2.0 ms |
| `wigley` | 4 | 85-91 ms, 85-91 ms | 3.5-4.0 ms, 3.1-3.4 ms |
| `container-230m` | 3 | 31-40 ms, 31-40 ms | 7.0-8.7 ms, 6.7-8.2 ms |
| `container-230m` | 4 | 127-160 ms, 127-160 ms | 7.5-8.4 ms, 7.1-8.1 ms |
| `container-230m` | 5 | the old path panics | 9.0-10.6 ms, 8.7-10.2 ms |

At level 5 the old path asks wgpu for a 403 MiB vertex buffer, over its 256 MiB limit, and panics, so
`--no-gpu-hull` is no way out there. A new level 5 mesh of `container-230m` (1.29 million triangles, 103 MiB)
takes about 140 ms to build and 12 ms to upload. Since 2026-11-26 a mesh over about 24 000 refined faces is built in
a background job while the window draws the highest level under that at once (level 3 for `container-230m`), so an
edit no longer waits for it; orbiting is unchanged (alternating runs against 0.7.0 on a loaded machine). A pause of
about half a second after an edit to `container-230m` remains, at level 3 as well as 5. A profile on 2026-12-03 found
three causes on the window thread, each 30 to 45 ms in the frame after the edit: the render mesh, built at once
because the hull is under the face budget; the tank volumes, clipped to the hull again on every edit and every drag
frame; and the index that hides the control net behind the hull, rebuilt from scratch.

- [x] Profile the cost per frame.
- [x] Cut the waterline once per mesh and plane instead of once per view per frame.
- [ ] Draw the hull on the GPU, so that moving the camera does not rebuild or resend its triangles. Done in
  code, and the frame target (16.7 ms at levels 4 and 5) is met above. The CPU target, 8 ms per orbit frame at
  levels 3, 4 and 5, is not: level 5 takes 8.7-10.2 ms, and levels 3 and 4 sit at the limit.
- [ ] Remove the pause after an edit: build the mesh, the clipped tank volumes and the control net's hiding index
  off the window thread, showing the previous ones as stale until the new ones land.
- Done when orbiting the largest example stays smooth at level 4, with the numbers recorded before and after.

### M3: Selection

- [ ] Edge picking. Multi-select (Shift+click, a Shift+drag rectangle, a whole station or lengthwise line) and
  moving several points together are done, with connected editing on top.
- Done when headless tests cover each, and topology tools use the selection rather than picked pairs.

### M4: More naval architecture

- [x] Floodable length curves: in the core, on the command line and over MCP (`seacraft floodable`,
  `floodable_length`), in the window's Floodable length view with bulkheads dragged along the plot, in the design
  report and over the control channel (`damage.floodable`), the layout saved in the project file. Checked against
  a box barge's closed form and the damage solver (`docs/oracles.md` §53 to §55), not against a published
  floodable length table.
- [ ] VRML import, and edge extrusion in the GUI.
- [ ] FREE!ship's binary `.fbm` import, read only, for the open FREE!ship versions: ported from GPL FREE!ship source
  and attributed in `ATTRIBUTION.md`, which names the version read from; a newer or closed version is refused by
  name. Checked against FREE!ship's own `.fef` export of the same model.
- [x] One speed shared across the Performance tab and the Wave pattern view (resistance, waves, seakeeping).
- [x] Grey out the resistance curve where the method does not apply: all of the Holtrop curve for a hull outside
  its Cp, L/B or B/T range, and DSYHS speeds outside Fn 0.15 to 0.75. Neither Holtrop paper prints a top Froude
  number, so no Holtrop speed is greyed on that account.
- [ ] A 3D wave surface in Perspective view.
- [ ] A wave pattern method for planing hulls; the Wave pattern view's title, "Thin-ship theory (Michell)",
  then becomes a drop-down that picks the method.

### M5: Binaries

- [x] Replace egui's default fonts, whose `Ubuntu-Light.ttf` is under the Ubuntu Font Licence, with DejaVu
  (`crates/seacraft-core/assets/fonts`, `NOTICE`).
- [x] Ship full licence texts with binaries: `cargo xtask dist` writes them from the crates that are compiled in.
- [x] Add release packaging: a version tag builds a Linux archive, AppImage and Flatpak bundle, a Windows zip
  and macOS disk images, then creates a draft release (`.github/workflows/release.yml`, `packaging/`).
- [x] Make the first release: 0.3.0-beta.1 (2026-11-07) was the first, 0.8.0 (2026-12-04) the latest.
- [ ] Have someone open the GUI on Windows and on a Mac; the builds there are tested only by CI.
- [x] Decide on publishing to crates.io: not now. The people a release is for download a program, and the
  library API is not meant to be stable yet. Flathub waits too, since it must build from source.

### M6: Builder's toolkit

- [x] Station moulds from the refined hull, with the skin deducted along the surface normal, mould face and
  bevel on each sheet, strongback legs, half moulds (`crates/seacraft-core/src/templates.rs`).
- [x] Profile (backbone) and raked transom patterns.
- [x] A dependency-free PDF writer with an embedded DejaVu subset, tiled over A4, A3 or Letter with join marks,
  a map page and 100 mm check rules, or one page a pattern; SVG and DXF in millimetres (`sheet.rs`, `pdf.rs`).
- [x] The table of offsets as a PDF, metric with feet-inches-eighths beside it.
- [x] The same in the CLI (`seacraft templates`, `offsets --pdf`), the GUI (File ▸ Builder templates…), the
  control channel (`build.templates`) and MCP (`export_templates`, `export_offsets_pdf`), with a boatbuilding
  skill.
- [ ] Print the calibration page and one station and measure them.
- [ ] Open the PDFs on Windows and macOS viewers.
- [x] Plywood panels in the core and CLI: panels found from layers and creases, laid flat by least stretch, seam
  drift and stretch against provisional limits, station marks and seam ticks, offsets from a baseline, plywood
  sheets end to end (`flatten.rs`, `panels.rs`, `seacraft panels`).
- [x] Plywood panels in the GUI, the control channel and MCP; the offsets tables inside the pattern PDF
  (File ▸ Builder panels…, `build.panels`, `export_panels`).
- [x] A plywood example whose every panel lies flat: `skiff-4m`, a 4.3 m flat-bottom skiff (bottom, sides,
  transom).
- [x] Measurements on every panel pattern (overall length and width, baseline offsets, and seam lengths as reference
  lines and text) and automatic plywood nesting onto joined blanks or split parts, with a full-size sheet view in
  Builder panels, per-sheet SVG/DXF cutting files, and scaled layout overview pages at the front of the PDF
  (`nest.rs`, `panel_layout.rs`, `panel_dims.rs`).
- [ ] Build a skiff from the panel patterns and recalibrate the 2 mm / 0.1 % limits on it (`skiff-4m` is the
  candidate).
- [x] Materials and weight: skin area, plywood sheets, glass and resin, and the weight they add
  (`materials.rs`; `seacraft materials`, `materials_estimate`, File ▸ Builder materials…).
- [ ] A build pack: patterns, offsets, panels and a cutting list in one document.

M7 to M12 come from a survey on 2026-12-03 of competing tools, published methods and what users ask for. Every
source that survey named is a lead, not an oracle, until someone has read it (`docs/oracles.md`).

### M7: Hull from plans

Starting a hull from a drawing or a printed table of offsets is what amateur builders ask for most. It also opens
the published hulls in Possible later work, which need an example fitted to printed lines.

- [x] Import a table of offsets (CSV: half-breadths at stations and waterlines, with the sheer and keel profile) and
  fit a control net to it. Offsets written by `seacraft offsets` and read back give the same numbers within a
  stated tolerance. Landed with buttocks, full-length hard chines, stem and stern profiles and printed units, in the
  window, the CLI, MCP and the control channel; the demo's offsets read back float within 0.155 % of its volume
  at 24 stations, 12 waterlines and 6 buttocks, and 0.471 % at the defaults (`docs/oracles.md` §56). Chines that end partway, raked transoms and appendages remain. Drafts are measured
  from the lowest control point, which a fitted net pulls below the drawn keel (87 mm on the kayık); measuring
  them from the refined keel instead would remove the correction the import now states. The window's import is a
  dialog with a preview, the problems the fit cannot read (left out when ticked) and the draft. Still to come:
  chines in SeaCraft's own CSV export (a hard-chine hull read back from it comes back round), and a smoother
  remedy for a bulb than leaving its tip out.
- [ ] Background images in the Profile, Plan and Body views, each calibrated by two points of known position, with
  opacity, saved in the project.
- [ ] The same on the command line, over the control channel and over MCP.
- [ ] An example fitted to published lines: DTMB 5415 or a textbook hull with printed offsets.
- Done when a hull imported from offsets or traced over an image gives back its source offsets within a stated
  tolerance, in tests.

### M8: Stability booklet

Closes the gap review's "other criteria sets" and "stability booklet output". It can ship in small pieces, each
reusing numbers that already have oracles.

- [ ] Tank sounding and ullage tables: volume, centres and free-surface moment by sounding, from the existing tank
  clipping.
- [ ] An inclining test: lightship displacement and KG from weight shifts and pendulum readings.
- [ ] Limiting KG, or minimum GM, against draft for the criteria in force.
- [ ] Criteria sets as data, so a user can enter their own, for example from a standard they hold. SeaCraft ships
  no paywalled text or coefficients.
- [ ] A stability booklet PDF: hydrostatics, cross curves, tank tables, loading conditions and their criteria,
  under a banner that says no authority has approved it.
- Done when each piece is in the window, on the command line and over MCP, and the inclining test and limiting KG
  each have an oracle.

### M9: Powering

Finishes the chain from effective power to brake power; `resistance.rs` already gives Holtrop's wake fraction and
thrust deduction.

- [ ] Wageningen B-series open-water curves (Oosterveld and van Oossanen, 1975).
- [ ] Propeller selection for a speed or a power: diameter, pitch ratio, efficiency, rpm.
- [ ] Cavitation checks: Keller and Burrill.
- [ ] Engine matching: brake power, gear ratio and the operating point on an engine curve.
- Done when the B-series polynomials reproduce a published KT and KQ table, and a published worked example selects
  the same propeller.

### M10: Sailing

Resistance already has upright DSYHS for sailing yachts, and `yacht-10m` is an example.

- [ ] Foils and appendages (keel, rudder, centreboard) from NACA sections, as layers.
- [ ] A sail plan, its centre of effort, the centre of lateral resistance and the lead between them.
- [ ] Heeled resistance and side force.
- [ ] A velocity prediction program: polars from an open sail-force model.
- Done when the balance and heeled resistance each have an oracle, and the polars are compared with a published
  polar for a yacht with known lines.

### M11: Solver bridges

Hands the hull to open solvers that do what SeaCraft does not, 3D panel seakeeping and viscous flow, instead of
writing them here.

- [ ] Capytaine: a watertight panel mesh of the wetted hull and a case script.
- [ ] OpenFOAM: a case folder with the hull geometry, mesh set-up and free surface.
- [ ] Michlet input, and GHS `.gf` geometry.
- Done when each export opens and runs in its solver for an example hull, and one result from each is compared
  with SeaCraft's own.

### M12: Browser build

SeaCraft without an install: for lab PCs and Chromebooks, and for those stopped by the unsigned Windows and macOS
programs.

- [ ] `seacraft-core` builds for `wasm32-unknown-unknown`.
- [ ] The window runs in a browser on WebGPU or WebGL2, opening and saving files on the user's machine.
- [ ] Each release publishes it with the website.
- Done when, in CI, the browser build opens an example hull, edits it, shows its hydrostatics and saves it.

## Possible later work

These have no milestone and no date; the roadmap is not worked in order, and they are here so they are not lost.

- DTMB 5415 against the SIMMAN 2008 particulars (∇ 8424.4 m³, S 2972.6 m², CB 0.507, CM 0.821, LCB −0.683 %
  Lpp). It needs a new example fitted to the published hull lines.
- A published GZ or KN table for a hull with printed offsets (for example a textbook worked example), once a
  source is in hand.
- The `wigley` example's fit below half draft (5.5 % thin at a quarter draft, `docs/oracles.md` §44), if a use
  for the example at light drafts turns up.
- More plywood examples beside `skiff-4m`: a two-chine skiff (bottom, a lower and an upper strake each side) and a
  multi-chine sea kayak, each with every panel lying flat.
- Interactive panel nesting: hand placement (dragging pieces on sheets), puzzle joints in place of straight split
  joints, and optional quarter-turn placement across the grain.
- A command to make one control point a corner by hand (GUI, CLI and MCP); today a point is a corner only where
  three creases meet, or when a `.fef` says so.
- Seakeeping on DTMB 5415 (a transom, a real warship) against Irvine, Longo & Stern (2008), *Journal of Ship
  Research* 52(2), heave and pitch in head waves.
- Seakeeping on Wigley II and IV (L/B 5) from the same Journée (1992) report, with the same test code: II was run
  at Fn 0.2 only and IV not at Fn 0.4.

From the 2026-12-03 survey, with the same caution about its sources:

- Longitudinal strength: still-water shear force and bending moment from a loading condition, then on a standard
  wave, with box-barge closed forms as oracles. The floodable length work already has the sectional buoyancy.
- Seakeeping beyond heave and pitch: roll with Ikeda damping, oblique seas, and added resistance in waves
  (Gerritsma and Beukelman) from the motions SeaCraft already computes.
- Builder: internal framing (bulkheads, frames, stringers) with egg-crate notches and nesting for CNC cutting,
  then metal plate expansion and strip planking.
- Design-space sweeps and Pareto tables on the command line and over MCP, taking `optimize.rs` past one objective.
- Python bindings, once the library API is meant to be stable (see M5).
- Rhino `.3dm` and STEP exchange; openNURBS's licence needs checking first.
- Constrained auto-fairing and fitting developable surfaces, never moving a point the user did not ask to move.
- More small-craft resistance methods: van Oortmerssen, Fung, Blount and Fox.
- Full multihull support (see Known limits: a catamaran's stations show one demihull).
- A teaching mode for classes and labs.
- Planing: porpoising and spray.
- IMO second-generation intact stability criteria.
- Probabilistic SOLAS damage stability.
- Grain heeling moments.
- Manoeuvring.
- A concept weight budget beyond the lightship items in `loading.rs`.
- Gross tonnage.

## Gap review

| Area | Today | Missing |
| --- | --- | --- |
| Validation | Closed-form cases and project scripts (`docs/oracles.md`) | Comparison with tank tests, trials and approved software |
| Intact stability | Free-trim GZ, IMO A.749, IS Code weather criterion | Other criteria sets, stability booklet output (M8) |
| Damage | Deterministic lost buoyancy; floodable length in the window, the report, the command line and over MCP | Probabilistic SOLAS |
| Resistance | Holtrop-Mennen, Michell, Savitsky, within each method's range | Propeller and engine (M9), appendage detail and sailing yacht performance (M10) |
| Wave pattern | Far-field thin-ship (Michell) waves, checked against Kelvin's asymptotics | A measured wave cut to compare with, the wave profile on the hull, heel and trim |
| Small craft | None | ISO 12217-2 STIX (the formula is in a paid standard) |
| Seakeeping | Strip theory, heave and pitch in head seas; compared with Wigley tank tests (`docs/oracles.md` §46) | 3D panel method (through Capytaine, M11), oblique seas, roll |
| Modelling | Point edits alone, in groups or with followers; split face, insert edge, crease, layers | Edge picking, edge extrusion, a hull from offsets or drawings (M7) |
| File formats | `.fef`, SVG, DXF, IGES, OBJ, STL, 3MF, PLY | FREE!ship's binary `.fbm` and VRML import (M4), offsets import (M7), solver cases (M11) |
| GUI | Dark theme, four viewports, docks | Light theme, command palette, smooth 3D on large models, a browser build (M12) |

## Known limits

- `project.set` over the control channel is not undoable.
- The materials schedule cannot be removed from the project in the window, only by undo or `project.set`.
- The design report names no tanks or windage items, though the weather criterion counts them.
- The crash recovery prompt shows its time in UTC, and undo history is not recovered.
- Clipped tank overlays are drawn at subdivision level 2.
- A one-sided model keeps whole stations; a catamaran's stations show one demihull a side.
- The Windows programs are unsigned and have no icon in Explorer, the macOS app is not notarised, and `.fef`
  files do not open on double-click on any system.
