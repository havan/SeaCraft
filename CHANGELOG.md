# Changelog

Versions follow [semantic versioning](https://semver.org/), with `0.x` meaning that anything may change.

## Unreleased

- A hull from a table of offsets. You can now start a hull from a printed table of offsets in the desktop app
  (File ▸ New ▸ From a table of offsets…, also on the start screen), on the command line (`seacraft import-offsets
  table.csv -o hull.fef [--draft T] [--leave-out-problems]`), over MCP (`import_offsets`) and over the control
  channel (`model.import_offsets`). An import is a starting point to fair from, not a finished hull: SeaCraft fits a
  smooth symmetric half-model through the readings and reports how far it passes from each, station by station,
  and that distance is the only claim it makes.
  - The table is a CSV: a wide layout typed from a drawing (in a spreadsheet if you like), with waterlines,
    buttocks, the sheer, full-length hard chines, stem and stern profiles, and units in metres, millimetres, feet or
    feet-inches-eighths (`+` for a sixteenth); or the long layout `seacraft offsets --csv` writes, which now carries
    the keel, the sheer at the deck edge and the two end stations. The Offsets view's *Copy CSV* and the new File ▸
    Export ▸ Offsets table CSV… write the wide layout, ends included, so either imports as it is.
  - The window's import is a dialog: what the fit cannot read, each ticked to leave out; the control points per
    station and the drawing's draft; the fit's report and warnings; and a preview of the fitted hull, its sections
    drawn over the table's readings, refitted in the background as you change them. *Import* installs what the
    preview shows. The command line, MCP and the control channel leave out the same problems when asked
    (`--leave-out-problems`, `leave_out_problems`) and list what they left out.
  - What the fit cannot read: a reading that disagrees with the others by more than 2 % of the beam (10 mm at
    least) or juts out of its section (a typing slip), a station with blank cells, a section in two pieces (a bulbous bow), chines that
    meet. Each can be left out: the reading, or the station, with the hull drawn across it. Disagreements over
    1 mm are warned about; a reading a little past the sheer (a waterline at the sheer height, rounded) is taken as
    the sheer; tumblehome is fitted; an overhang station above every waterline is fitted from its keel and sheer.
  - The draft. SeaCraft measures drafts from the lowest control point, and the fit pulls control points below the
    table's keel where the keel line bends (87 mm on the kayık, 3.6 m under the container ship's smoothed-over
    bulb). A draft given with the import is converted so the waterline lands where the drawing puts it; the
    report gives the offset (`keel_below_table_m`), and the window's status says what to add to a draft set later
    in the Hydrostatics tab.
  - What reads back, from SeaCraft's own tables (`docs/oracles.md` §56, frozen output): the demo's half model
    within 0.155 % of its volume at 24 stations, 12 waterlines and 6 buttocks, and 0.471 % at the defaults (21, 6,
    4); the kayık within 0.743 % at the converted draft; the container ship within 0.893 % with its bulb tip left
    out (worst reading 103 mm). Of the other examples, the yacht's fin keel comes back within 179 mm and the
    skiff, whose exported table has no chines, comes back round-bilged.
  - Not supported yet: chines that end partway, chines in SeaCraft's CSV export, a raked transom (a transom is one
    station), a keel, skeg or bulb below the canoe body (smoothed over or left out).

## 0.8.0 (2026-12-03)

Floodable length and builder materials. SeaCraft now draws floodable length curves for spacing watertight
bulkheads, in the window, the design report, on the command line, over MCP and over the control channel, and
judges each compartment against the permissible length; the bulkheads drag along the plot. It also estimates what
the hull is made of and what it weighs, and puts that weight into a loading condition. Neither is checked against
a built hull or a published floodable length table yet. The Performance tab now shares one speed between
resistance, waves and seakeeping and greys out the resistance curve where the method does not apply, and a large
hull no longer freezes the window while it is refined.

- Builder materials and weight. You can now estimate what the hull is made of and what it weighs from the desktop
  app (File ▸ Builder materials…), the command line (`seacraft materials`), MCP (`materials_estimate`), the control
  channel (`build.materials`, `loading.put_item`) and a new Materials section in the design report: the shell of
  each layer, glass and resin, seam tape and fillets, and plywood sheets "if cut from plywood", counted end to end
  and naming any panel the count leaves out, with the centre of the total. The total goes into a loading condition
  as one named weight item; in the app that is an undoable edit, refused when the model or the schedule changed
  since the estimate. The schedule (plies per layer, tape, fillet, resin per glass, plywood sheet) is saved in the
  project file. Every glass and resin figure is the builder's own, with no built-in default, and nothing here is
  validated against a built hull. Known limit: the centreline edges of a solid foil, such as a fin keel or a rudder,
  are counted as seams.
- A large hull at a high subdivision level no longer freezes the window while it is refined: the window draws a
  coarser level at once (level 3 for `container-230m`) and the full level replaces it when a background job has
  built it, with "refining to level N…" in the status bar meanwhile. Smaller hulls (the demo hull up to level 4)
  refine at once as before.
- One speed for resistance, waves and seakeeping. The Performance tab's speed slider now sits above all three
  sections: it is marked on the resistance curve (click the curve to move it), the Wave pattern view computes at it,
  and seakeeping runs at it. Changing the speed in the Wave pattern view moves the same speed; its kn / Fn switch
  only changes how the speed reads. The Wave pattern view now opens at the Performance tab's speed (6 kn, or the
  design speed) instead of Fn 0.30, and the design report's wave section uses it too.
- The Performance tab greys out the resistance curve and table rows where the method is outside the range it was
  fitted to, instead of drawing them like the rest: the whole Holtrop & Mennen curve for a hull outside its Cp, L/B
  or B/T range (the demo hull is, at L/B 3.02 and B/T 5.71), and the DSYHS speeds outside Fn 0.15 to 0.75. The
  numbers stay; the plot's legend says which part is outside.
- The MCP `batch` tool now says what its rollback covers: on an error the session's model goes back to where it was
  before the batch, but files written by earlier steps (a design report, an unfolded plate, a wave image) stay on disk.
  It used to call the batch all-or-nothing (#8). Connected to the GUI, `load_hull`, `generate_hull` or `example`
  inside a batch start a fresh history there, so the model is not rolled back past them. A rollback the GUI refuses,
  or whose reply is lost, now shows as `restore_error` (unconfirmed) instead of passing in silence.
- With write roots set (`seacraft-gui --control-write-root`), control-channel writes are held inside their root
  if a folder is swapped for a link after the path was checked or if a link at a file written beside the target
  points outside (on Unix via folder-relative operations; on Windows folders on the way are held open against
  being renamed or removed, while staging and rename still go by path and turning an empty folder into a
  junction in place remains a known limitation documented in `docs/architecture.md`). A refused write leaves
  nothing outside the root; on multi-file saves such as `model.save`, the hull file inside the root may
  already be written before a linked sidecar is refused.
- Floodable length curves, for spacing watertight bulkheads: `seacraft floodable` and the MCP tool
  `floodable_length` draw, for each position along the hull, the longest full-breadth compartment that can flood
  without immersing the margin line (76 mm below the deck edge at side by default), upright and free to trim, one
  curve per permeability. With a factor of subdivision and bulkhead positions, each compartment is judged against
  the permissible length at its centre, as a table, JSON, CSV or an SVG plot with the terminals and the bulkhead
  triangles, in English or Turkish. The curves are checked against a box barge's closed form and against
  SeaCraft's damage solver, not against a published floodable length table.
- Floodable length in the window: Analysis ▸ Floodable length draws the curves, the permissible curve and each
  compartment's triangle (within or over the permissible length, or not judged and why) over the hull's profile
  and margin line, with the compartments table under it. Bulkheads drag along the plot (Escape cancels), Ctrl+click
  adds one and Delete removes the selected one; each edit is one undo step and only re-judges the compartments,
  never recomputes the curves. The curves follow model edits off the window thread, dimmed while out of date, and
  Auto-recalculate can be turned off (then Recalculate or F5), as in the Heel view. Export SVG… and Copy CSV.
- The floodable length layout (loading, permeabilities, margin line, factor, bulkheads) is saved in the project
  file and is the starting point of `seacraft floodable` (`--no-layout` ignores it; each flag replaces its saved
  value) and of the MCP tool `floodable_length` (`use_layout: false`). A saved bulkhead outside the hull is named
  and its compartment left unjudged; one given on the command line is refused.
- The design report gains a Floodable length section when the project saves a layout.
- Control channel: `damage.floodable` (answered off the window thread, overrides never written to the project)
  and `ui.set {"floodable": true}`; the MCP tool `floodable_length` runs connected to the window.

## 0.7.0 (2026-11-26)

SeaCraft in Turkish. The desktop app, the command line and every document SeaCraft writes can now be read in
Turkish as well as English, and so can the website; files, `--json`, `--csv` and MCP replies are the same whatever
the language. A new mark, drawn from a hull's section, replaces the app icon, and the website is now published
with each release, so its numbers are the ones the downloads give.

- SeaCraft now speaks Turkish as well as English. **Help ▸ Language** switches the desktop app between the
  system's language, English and Türkçe while it runs, and remembers the choice; `seacraft-gui --lang tr` and
  `seacraft --lang tr …` choose it for one run, and `SEACRAFT_LANG=tr` for a shell. Without a choice SeaCraft
  follows the operating system's language, and English when it has no translation for it. In Turkish, the
  command line's tables, summaries and warnings, the design report, the lines plan (SVG and DXF), the curves,
  wave and plate drawings, the builder's offsets, sheets, templates and plywood panels, and
  `seacraft example --list` are all Turkish, and the MCP document tools take an optional `locale` (`en` unless
  given). What other programs read stays the same in every language: `.fef` and `.seacraft.json`, `--json` and
  `--csv`, MCP tool names and replies, DXF layer names, `--help` and `--version`, and `.` as the decimal point.
  Turkish terms follow `docs/i18n-glossary-tr.md`; `docs/i18n.md` describes how to add a string or a language.
- The website (https://seacraft.app/) is now in Turkish too, at `/tr/`, with a language switch in a new header
  that also carries the SeaCraft mark and a GitHub link. Whatever SeaCraft itself says on the page (a hull's
  description, where it heels, a method's warnings) is the program's own Turkish, from `seacraft --lang tr`, and the
  reports, lines plans and plywood sheets the Turkish page links to are written in Turkish. The example-hull picker
  is now a row of buttons under its own heading, and clicking beside the heel drawing no longer leaves a large
  blinking text caret in it.
- A new mark for the app icon, the website and its favicon: a hull's section as a body plan draws it, the
  kayık example's outline, light above a red waterline and blue below, in place of the old shield-like shape.
- The website's fonts now include Latin Extended, so Turkish `ğ`, `ş` and `İ` are drawn in the page's own fonts
  instead of a fallback.
- The website is now published when a release is published, so its numbers are the ones the downloads give,
  instead of from every change to `main`. Run by hand, the Website workflow publishes main's page with a release's
  program and example hulls.
- `seacraft heel --json` (and the MCP `heel_equilibrium` tool) now gives each settled state's solved
  `waterplane` as `n . p + d = 0` in model coordinates, so a drawing can place the heeled waterline without
  solving for it again.

## 0.6.0 (2026-11-22)

From a hull to the pieces you cut, and the numbers set against published data. The builder's toolkit gains
plywood panels laid flat with their measurements and nested onto sheets, and a plywood skiff whose panels all lie
flat within the default limits. Two new Analysis views show where the hull heels under trial weights and the
far-field wave pattern behind it. Hydrostatics and GZ, Holtrop-Mennen and Savitsky, Michell and strip-theory
seakeeping are each compared with published tank tests, worked examples or a published hull's equation
(`docs/oracles.md` §39, §42–§46); fixes to Holtrop-Mennen and Savitsky came out of it, and the Holtrop ones move
resistance results, as described below. The new views and dialogs are covered by headless tests and have been
tried by hand on Linux, where they work as far as anyone has seen; that is not a check of their numbers.

- Plywood panels can now be nested automatically onto plywood sheets across the CLI (`seacraft panels --nest blanks|split --gap-mm 10`), MCP (`export_panels`), the control channel (`build.panels`), and **File ▸ Builder panels…** (`nest` defaults to `none`, `gap_mm` to 10 mm). `blanks` joins stock sheets end to end with `--scarf-mm` into blanks long enough for the longest piece; `split` cuts long pieces at straight butt joints (moved away from multi-crossing notches) with matching lettered alignment marks (`A`, `B`, …). True-shape outline packing (`nest.rs`, `panel_layout.rs`) places pieces largest first, allowing 180° and mirror turns (never 90° across the grain); the layout is deterministic and repeatable, not the fewest possible sheets. With nesting on, SVG and DXF write one full-size per-sheet cutting file beside the main file (`NAME-sheet-1.svg`, …, listed as `sheet_files`, whatever scale the patterns are drawn at); older `NAME-sheet-N` files beyond the new layout are named in a warning and in `stale_sheet_files`, never deleted, and the desktop dialog names sheet files it would replace or leave before writing; an MCP `batch` refuses `export_panels` with both `nest` and `path`, since files cannot be rolled back; PDF puts scaled layout overview pages at the front before the full-size patterns and offsets tables (`layout_pages`), replies include `layout` (`null` without nesting) and the layout sheet count, and Builder panels adds **Nesting**, **Gap between pieces**, and a **Panels | Sheets** switch showing the full-size sheets (faded while out of date, with Export disabled until current) (`docs/oracles.md` §50).
- Every plywood panel pattern now carries its measurements: the overall length and width as dimension lines, the
  offsets from the baseline written at each crossing on the same rows as the offsets tables, and each seam's
  length along the flat edge under what it is stitched to. They are reference lines and text, never cut lines, so
  the window, PDF, SVG and DXF all show the same (`docs/oracles.md` §49).
- A new example hull, `skiff-4m`: a 4.3 m flat-bottom plywood skiff for oars or a 6 hp outboard, built
  stitch-and-glue, whose bottom (one piece across the centreline), sides and transom all lie flat in plywood within
  the default panel limits at subdivision levels 3 and 4. Open it from **File ▸ New design** or with
  `seacraft example skiff-4m`, then try **File ▸ Builder panels…** or `seacraft panels`. Its sides are placed so each
  rung of the control net is a ruling of a developable surface (`docs/oracles.md` §48).
- Heel and righting arm, a new Analysis view: where the hull settles with trial weights added, and why. The body
  plan shows the hull at its heel with B, G, the buoyancy and weight arrows and the righting lever, and the profile
  shows B, G and the weights along the hull; the heel, the lever as GZ minus the heeling arm, draft and trim read out
  beside them, over the GZ curve. Drag the body plan to heel the
  hull and let go to see it swing back to its equilibrium (or tick *Hold heel*), or stay put, with a note, when let
  go past the heel where its righting lever vanishes; the drawings and the GZ curve fill the drawer, with a line
  between them to drag; click a drawing to place a weight
  and type its mass, drag it to move it, and add the weights to a loading condition with undo. It starts from the
  bare hull at the dock's draft and KG or from a loading condition, is large-angle and always free to trim, and
  names loll (both heels), a capsize and a hull that cannot float. The equilibrium heel is checked against the
  wall-sided box-barge formula, derived in `docs/oracles.md` §47 rather than taken from a published source; with
  G on the centreline the lever matches the GZ curves, which use the same solver.
- `seacraft heel hull.fef (--kg m | --condition NAME) [--weight t@x,y,z]... [--heel deg] [--json]` reports the
  equilibrium heel, trim and draft with the weights added, or loll, a capsize or a hull that cannot float, and at
  `--heel` the righting lever split as GZ minus the heeling arm. MCP has `heel_equilibrium`, the control channel
  `stability.heel` and `ui.set {"heel": true}`; the stability-check skill uses it.
- Seakeeping is now compared with towing-tank measurements: SeaCraft's strip theory on Wigley I and III in regular
  head waves at Fn 0.2, 0.3 and 0.4 against Journée (1992), with the radiation coefficients, the wave loads on the
  restrained hull and the motions each checked on its own and their gaps held as bands (`docs/oracles.md` §46).
  At 4 to 12 rad/s the heave added mass agrees within 8–19 %; pitch damping, pitch added mass and the pitch
  resonance show strip theory's known gaps, a pattern Journée's own calculations show too. No numbers change.
- `seakeeping::head_sea_raos_on_hull` solves on an already built `Hull` (such as an exact mesh) and also returns
  the `WaveLoads` (heave force and pitch moment on the hull held still, per unit wave amplitude) that the motions
  are solved with. It solves upright and level whatever trim and heel its hydrostatic options carry, as its strips
  are cut level. `head_sea_raos` and the CLI, MCP and GUI outputs are unchanged.
- Plywood panels in the desktop app and over MCP. **File ▸ Builder panels…** (also **Export patterns…** in the
  Plate development view) lays the hull's panels flat in the background and lists each with whether it lies flat,
  its stretch, seam drift, area and plywood sheets, over a drawing of the same patterns the PDF prints; panels that
  do not lie flat are tinted and named with the reason. **Export…** writes PDF, SVG or DXF, and stays disabled,
  saying why, while a panel does not lie flat unless that is allowed. The control channel has `build.panels` and
  `ui.set {"panels": true}`; MCP has `export_panels`, which without a `path` only measures, and with one writes
  nothing when a panel does not lie flat (`written: false` and the reason) unless `allow_undevelopable`.
- The panel pattern PDF now carries each panel's offsets tables after the patterns (A4 landscape), listed on the
  first page and counted in every tile's "page n of m"; `seacraft panels --no-offsets-pages` (`offsets_pages:
  false`) leaves them out. The `--json` summary gives `offsets_pages`. The CLI's stretch limit message now reads
  like the others: "--max-stretch-pct must be more than zero, not 0".
- `build.templates` on the control channel no longer freezes the window: it is checked at once and drawn and
  written by a worker, and like `build.panels` its reply names the model revision it was computed on and whether
  the model changed meanwhile (`revision`, `model_changed`). Builder requests wait up to 300 s for their reply.

- Holtrop-Mennen and Savitsky are now checked against published worked examples (`docs/oracles.md` §42, §43), and
  two fixes came out of it. Holtrop wave resistance uses the 1984 hump coefficient `m4` in both wave fits, as
  Holtrop (1984) does, instead of the 1982 `m2`: the 1984 paper's example now reproduces to the kN. The wave
  term changes at every speed, by the factor `exp((m4 − m2)·cos(λ/Fn²))`: on the 1984 example by −6 % to +5 %
  (Fn 0.58–0.81); below Fn 0.40 by up to about ±7 % on ships with Cp near 0.6, and by up to about ±25 % at some
  speeds on full hulls (Cp 0.8) — the hump and hollow pattern shifts, so recompute any saved curve. The demo hull
  at 10 kn (Fn 0.50) goes from 35.79 to 33.93 kW effective power, and its cheapest trim in the trim scan moves
  from the bow-down end to even keel. Savitsky friction takes the Reynolds number on the mean wetted length λb, as Molland et al.
  (2011) do: the friction coefficient rises about 0.8 % and planing resistance about 0.4 %.
- The planing `wetted_length_m` (CLI table and CSV, MCP `planing_curve`, design report) is now the mean wetted length
  λb. It was λb/cos β, about 6 % longer at 20° deadrise, which is not a length but the wetted area over the beam.
  The new `wetted_area_m2` (CSV column, table column "area [m2]", report column) is the wetted bottom area the
  friction acts on.
- Holtrop's single-screw wake fraction is now the formula Holtrop (1984) prints, as Molland et al. (2011) also
  state it: its first term had no c20 and used √(CV·L/TA) for L/TA, and c19 switched on B/TA instead of on Cp at
  0.7. Wake fraction and delivered power change for every hull given a propeller (on the demo hull at 6 kn, w
  0.573 → 0.961, both far outside the fitted range and flagged). The relative rotative efficiency is now checked
  against two printed examples (`docs/oracles.md` §42).
- MCP tools run without the GUI now take a whole-number float such as `3.0` wherever a whole number is expected
  (`level`, `stations`, point indices, picture sizes), as the schema already allowed; before, `level` and the other
  counts were refused with "must be a whole number", and a picture size fell back to the default (#9).
- Holtrop wave resistance no longer turns NaN at vanishingly small Froude numbers (below about 1e-154).
- Holtrop's c15 now switches at L³/∇ 1726.91 as printed, so it can no longer turn slightly positive for hulls with
  L³/∇ between 1726.91 and 1728. A bulb centre above 0.6 T now counts as 0.6 T in the bulb terms, as Holtrop (1984)
  says it should, and the resistance warnings say so (CLI, MCP, GUI). The bulb resistance of such a bulb drops
  (by about half for ABT 20 m², T 10 m, hB 7 m).
- Hydrostatics and GZ are compared on the Wigley hull (`docs/oracles.md` §44, §45): ∇, KB, waterplane area,
  BM, midship area, LCB and LCF at five drafts from a quarter draft to the wall-sided topside, against closed
  forms worked out from the published hull equation; and KN to 80° heel, through deck-edge immersion at 37.7°,
  against an independent integration (`docs/oracles/wigley_gz.py`). An exact mesh of the equation agrees within
  0.01 % and 5e-6 m. The `wigley` example is held to its measured gaps: within 0.6 % at the design draft, up to
  5.5 % thin at a quarter draft, KN 0.3–0.7 % high. Tests and documents only; no result changes.

- The far-field wave pattern in the window, as the **Wave pattern** view in the Analysis drawer (Analysis menu,
  after Trim scan, or "Open wave pattern" in the Performance tab). Its header names the theory, thin-ship
  (Michell), and every input and readout says what it means on hover. One speed drives the view: a number in knots
  or as a Froude number, and a slider from Fn 0.10 to 1.00; a value typed outside it is kept and flagged. The view
  recomputes as the speed or a setting changes; a result that no longer matches the model, the draft or the
  settings is shown dimmed and never saved or reported as current. Readouts in plain words with units: the speed
  regime as a sentence, the transverse wavelength against the waterline length, hull speed (Fn 0.40, a rule of
  thumb), the highest crest and deepest trough, Michell's wave drag at this speed, the wash height on a line at a
  chosen distance, and for a catamaran the spacing and the interference (the pair against twice one demihull).
  A banner says first when thin-ship theory does not fit the hull (L/B under 6, a wide transom, Fn outside
  0.20–1.00), and that heel and trim are ignored. The map draws dark calm water with crest and trough tints, the
  hull footprint opaque, the Kelvin wedge, both wash lines (drag one to move them), a scale bar and a colour bar;
  scroll zooms, a drag pans, a double-click fits. The plots give C_w against Fn with hull speed, humps and hollows
  marked and the speed as a marker you can drag; for a catamaran the pair against 2 × one hull, and interference
  against spacing; and the waves along the wash line. "Save image…" writes PNG, SVG or VTI (exports keep the
  command line's light colour map). Plan view no longer carries the colour image: "Contours on Plan view" (off by
  default) draws faint contours and the wash lines over it. While the view is open the design report gains the
  wave section. For agents, `ui.set {"waves": true}` opens the view and `false` closes it. As on the command line,
  the pattern is checked against Kelvin's far-field asymptotics and wedge geometry (`docs/oracles.md` §40), not
  against a measured wave pattern; the wash height and interference are thin-ship estimates in deep water, not a
  wash assessment against any rule (§41).
- `seacraft waves --wash-distance` and the `wave_pattern` tool's `wash_distance` give the wash height (the largest
  crest-to-trough height on a line that far to the side), and every summary names the speed regime in a sentence.
  The default grid is finer at speed: the smaller of a twentieth of the transverse wavelength and L_WL / 60, capped
  at 250 000 points. `seacraft resistance --method michell --cat-spacing` adds an `interf.` column. The design
  report's wave section gives the regime and the wash height. The regime bands (Fn 0.30, 0.40, 0.50) are
  SeaCraft's own wording, not published thresholds (`docs/oracles.md` §41).
- `seacraft waves` and the MCP tool `wave_pattern` (also through the window's control channel, as
  `waves.compute`) draw the far-field thin-ship wave pattern behind a hull or a catamaran: the Kelvin wedge of
  transverse and divergent waves from Michell's spectrum, calm ahead of the bow. Outputs are a PNG colour map, an
  SVG contour map, VTK image data (`.vti`) and a longitudinal cut as CSV, with the wave-angle cut-off and Michell's
  warnings. Free waves only, so near the hull it is not the hull wave profile. Checked against Kelvin's far-field
  asymptotics and wedge geometry (Wu et al. 2019, `docs/oracles.md` §40), not against a measured wave pattern.
- `seacraft waves`, `seacraft panels` and the `wave_pattern` tool write their files all or none: every file is
  staged before any is replaced, so one that cannot be written leaves the others as they were. Two outputs that
  name one file are refused before any work, also through a symbolic link or by letter case alone; so is an output
  whose folder is missing or cannot be resolved.
- Michell resistance (CLI, MCP, the Performance tab and the control channel) now warns when the hull has a wetted
  transom larger than 5 % of its largest section, since Michell's integral assumes the hull closes at the stern.
  The demo hull and the runabout example are flagged at their design drafts. The four front ends now share one
  set of Michell warnings (`michell::michell_warnings`); the L/B and Fn messages are unchanged.
- `michell::wigley_grid` integrated the Wigley hull's wetted surface with a wrong slope and gave 15.14 m² for
  the 10 m hull instead of 14.88 m², so Cw on that grid read 1.8 % low (R_w was right). Hull-file Michell results
  take S from the hydrostatics and are unchanged.
- Michell wave resistance on the Wigley hull is now compared with published tank tests, Kajitani et al. (1983),
  and with an independent computation of Michell's integral (Peri 2026, arXiv:2610.14027): `docs/oracles.md` §39.
  Michell's hollow near Fn 0.35 is at the measured speed; its hump near Fn 0.32 is about 0.02 early and 18–54 %
  high. `DISCLAIMER.md` and the README say what this covers.

## 0.5.0 (2026-11-17)

Seeing and shaping the control net. All of this is covered by headless tests; the look of it (colours, the
triad, the markers) has been reviewed by eye on Linux only.

- The Profile view now looks from starboard, with the bow still on the right, so the half of a hull that is
  modelled is the half you see. A symmetric hull looks as it did. Each view's title says which way it faces
  ("Profile · from starboard", "Plan · half-breadths, starboard up", "Body plan · looking forward"), and an axis
  triad in the corner and edge labels (Aft, Fwd, Port, Stbd) say the same; View ▸ Orientation turns them off.
  `seacraft render --view profile` is unchanged and still looks from port.
- Control net behind the shaded hull is drawn dimmed. View ▸ Hidden net, or the toolbar's choice beside Net and
  Points, says whether it is dimmed, hidden or shown; an analysis mode (Zebra, Curvature, Draft) hides it too, and
  with no solid hull nothing is hidden. A click prefers the point in front; a hidden point can still be picked
  when nothing visible is in reach, except in the hidden mode. The point under the pointer is ringed.
- The station of the control point under the pointer, or of the selected one, is highlighted in all four views.
  In the Body plan the rest of the net is drawn fainter (View ▸ Station focus) and a caption gives the station's
  `x` and point count; the Inspector shows the same. **Alt+Left** and **Alt+Right** step the selection aft and
  forward along the point's lengthwise line. Stations are read from the net's own lines, so a station whose
  points lean is still one station.
- Several control points can be selected: **Shift+click** adds or removes one, **Shift+drag** on empty space
  draws a rectangle that adds the points in it (hidden ones are left out unless the hidden net is drawn as
  normal), Model ▸ Select station and Select lengthwise line add a whole line. Dragging one selected point drags
  them all as one undo step, and with several selected the Inspector moves them by a typed displacement. A plain
  drag on empty space still pans. **Esc** during a drag cancels it and puts the points back.
- **Ctrl+wheel** and a trackpad pinch zoom the views like the wheel; before they did nothing.
- Connected editing: with the **Connected** switch on, a dragged point draws its neighbours along, less the
  further they are along the net. A preset says how: which neighbours follow (lengthwise, round the station, or
  both), how the pull fades, how far it reaches, and which of x, y, z the followers move in. Seven presets are
  built in ("Blend both ways", "Blend lengthwise", "Blend around station", "Nudge", "Move station", "Beam only",
  "Height only"). Hovering shows which points would follow and how strongly; the wheel changes the reach during a
  drag. Holding **Ctrl** (**Cmd** on macOS) flips the switch for as long as it is held, also mid-drag. It is off
  by default and the choice is remembered. Your own presets go in `connected-edit.json` beside
  `seacraft-gui.json` (Model ▸ Create example presets file writes a commented example, Reload presets re-reads
  it); a mistake in that file is reported in the window and leaves the built-in presets working. A preset says
  how points move; it does not check or make anything fair.
- On a half model, a point on the centreline that is moved as part of a group or as a follower stays on the
  centreline, and no point of a symmetric layer goes below it. A centreline point moved on its own behaves as
  before.
- Control channel: `points.move`, `points.select`, `points.select_line`; `point.move` and `points.move` take an
  optional `"connected"` (a built-in preset's name or a preset object) and `"reach_m"`, and report every point
  moved; `ui.set` gains `orientation`, `hidden_net`, `station_focus`, `connected`, `connected_preset` and
  `connected_reach_m`; `ui.inspect` reports them and `selected_points`. MCP: `move_points`, and `"connected"` on
  `move_point` and `move_points`. An agent's move is connected only when the call says so, and never reads the
  user's presets file. While a point is being dragged in the window, an agent's point move is refused with an
  error, so the drag cannot silently undo it.
- Changed: the headless MCP server's `move_point` now holds a point at `y >= 0` when any face it belongs to is
  on a symmetric layer, as the window always did. It used to require all of them, so a point shared between a
  symmetric and an unsymmetric layer could be moved below the centreline headless and not in the window.

## 0.4.0 (2026-11-16)

- Every program says which source it was built from. `seacraft --version`, the window title, About and the MCP
  server show `0.3.0` only for a clean build of the tag `v0.3.0`; any other build names its commit, such as
  `0.3.0+67-ga4b51c2-dirty` after the release or `0.3.1-dev+gabc1234` before it, and reports name it too. About links to the exact commit.
- Builder patterns: `seacraft templates hull.fef -o moulds.pdf --skin-mm 6` cuts full-size station moulds from the
  refined hull, moved in by the skin thickness along the surface normal, with the mould face that goes on the
  station line, the largest bevel, waterlines, the design waterline and optional strongback legs or half moulds.
  `--profile` adds the backbone and `--transom X,RAKE` a raked transom drawn true in its own plane. A PDF is tiled
  over A4, A3, Letter or any paper size with join marks, a map page and two 100 mm check rules, or put one pattern
  on each page (`--single-page`); `.svg` and `.dxf` (millimetres, layered) give one drawing. The patterns are
  checked against closed-form shapes (cylinder, cone, box, raked plane) and against poppler's rendering of the
  PDF (100 mm drew as 1000 px at 254 dpi). Nobody has printed and measured a set yet, and the PDFs have not been
  opened on Windows or macOS. [`docs/building.md`](docs/building.md) is the builder's guide.
- Plywood panels: `seacraft panels hull.fef -o panels.pdf` lays each panel of a hard-chine hull flat for
  stitch-and-glue. Panels are found on the refined half model from its layers and creases; a symmetric panel that
  meets its mirror flat across the centreline is one piece, any other is cut twice, one turned over. Each pattern
  has its cut line, station lines, a tick wherever a station crosses an edge, what each edge is stitched to, and
  the measures: seam drift (flat against 3D length, from either end), stretch, the outline shift to the next
  subdivision level and the old edge-joining gap. A panel that drifts over 2 mm or stretches over 0.1 % RMS does
  not lie flat; then nothing is written unless `--allow-undevelopable` is given, and its pattern is headed so. The
  limits are provisional project judgement (`--max-seam-drift-mm`, `--max-stretch-pct`). `--offsets-csv` and
  `--offsets-pdf` give offsets from a straight baseline, and every run counts plywood sheets end to end
  (`--stock-mm`, `--scarf-mm`): an upper bound, no nesting. The flattening is the as-rigid-as-possible method of
  Liu et al. (2008); it is checked against closed-form shapes (cylinder and cone on their rulings, a folded strip,
  planar panels, a spherical cap by Gauss–Bonnet). It is geometry, not a bending test of plywood, it allows no
  plywood thickness, and no boat has been built from these patterns yet. Core and CLI only: the GUI, control
  channel and MCP follow.
- `seacraft offsets --pdf offsets.pdf [--imperial]` prints the table of offsets in millimetres above the keel, and
  with `--imperial` the same tables in feet-inches-eighths.
- `seacraft offsets --json` keeps its standard output to the JSON table when it also writes `--pdf`, `--html` or
  `--csv`: the "wrote" lines now go to standard error.
- GUI: File ▸ Builder templates… previews the page count on a background job and exports the patterns; File ▸
  Export ▸ Offsets table PDF…. The control channel gains `build.templates`, `model.export` format `offsets_pdf`
  (with `stations`, `waterline_steps`, `buttock_steps`, `level`, `imperial`) and `ui.set` `templates`.
- MCP: `export_templates` and `export_offsets_pdf`, headless and connected, and a `seacraft-boatbuilding` skill
  that has the agent ask for the skin thickness and relay every warning.
- The DejaVu fonts moved into the core crate; PDFs embed a subset of DejaVu Sans. No change to the GUI's text.
- GUI look: the docks, windows and menus take the viewports' slate instead of neutral grey; a field that holds a
  value is sunk and outlined where a button is raised; the selection blue marks only what is selected (the active
  layer, the open tab, the shading mode), and a display switch that is on is drawn raised instead; section headings
  are the brightest text in a dock; body text is 13 px; Create and the unsaved-changes Save are filled primary
  buttons. The analysis dock opens 384 px wide and the layer panel 264 px, and the hydrostatics readout goes two
  columns from a 364 px dock. The Builder templates window opens tall enough to show Export.
- GUI: an Analysis menu view (hydrostatic table, Bonjean curves, offsets, trim scan, plate development) opens in a
  drawer under the viewports instead of taking over and widening the Analysis dock. The drawer's header has the
  five views as tabs, Compute, Copy CSV and ✕; closing it gives the viewports their height back, and the dock
  keeps its tab and its width throughout. F5 recomputes the drawer's view and the dock's tab, each when it is out
  of date, and reaches the drawer with the dock hidden.
- GUI toolbar: the shading mode is one segmented control, and the subdivision level is labelled Precision and
  reads "Level 3". Fit and Maximise left the toolbar: each view has the two as icon buttons in its top right
  corner, where fit frames that view alone (F still frames all four) and maximise acts on that view, active or
  not.
- GUI Analysis dock: the pinned strip is one row of five tiles (name and unit over the value) with the dock's
  width control as an icon at its end, in place of two cramped rows and a "↔ wide" button. The Hydro tab loses
  its Recompute button: hydrostatics already recompute 120 ms after a change, and F5 still forces it. A slider's
  number is drawn as a field.
- GUI menus: File > New holds the three ways to start a model (Design…, From an example…, Demo hull). The View
  menu is grouped under Show, Shading, Panels, Precision and Views, with the dock's tabs indented under the dock.
  Help > Keyboard and mouse lists what the keys and the mouse do.
- GUI viewports: the control net and its creases are drawn dimmed until a control point is selected, so the hull
  is what the eye reads when nothing is being edited.
- GUI layer panel: the five switches are grouped under Shape and Used for; density and thickness are named
  fields that carry their units; the tooltip of "Move picked face to this layer" says what is missing while the
  button is disabled.
- GUI start screen: each recent file shows the folder it is in, on the start card and in File > Open recent, so
  two files of one name can be told apart. With no model the docks are empty: only the status bar and the start
  card say so, where both docks used to repeat it.
- GUI Builder templates: a tiled set of more than 40 pages gets a warning under its page count that names the two
  ways to need fewer, and Export is the window's filled primary button. The Builder templates and Report options
  windows lost their collapse arrow, like every other window.
- Fix: cutting a hull into sections lost the last point of the first closed loop and could report a later loop as
  open. This changes computed numbers where a section has closed loops. On the example hulls: the Wigley hull's
  midship section area and midship coefficient rise 9.5 % (Cm 0.6066 to 0.6639; the Wigley form's own value is
  2/3) and its prismatic coefficient falls 8.6 % (0.7286 to 0.6656, also 2/3 for the form); the demo hull's
  section area at its transom falls 1.0 %, so `seacraft sac` gives Cp 0.7097 instead of 0.7029. Every other
  quantity `hydro` and `sac` report for the seven example hulls moved by less than 0.01 %, and the demo-hull
  reference numbers checked in CI did not change.

## 0.3.0 (2026-11-13)

0.3.0-beta.1 with one fix:

- GUI: the wide Analysis dock can be dragged to any width, as the narrow one could. An Analysis menu view
  such as Offsets still opens it wide, but closing the view now gives back the narrow dock it had, instead of
  leaving it wide and fixed at 55 % of the window.

## 0.3.0-beta.1 (2026-11-07)

- GUI: the viewport hull is drawn on the GPU, so orbiting a large hull at a high subdivision level stays
  smooth. On one Linux machine with an RTX 3070 Ti, orbiting `container-230m` at level 4 went from about
  130-160 ms to about 8 ms per frame, and level 5 takes about 10 ms (`--no-gpu-hull` panics there in this build). Hull
  edges are smoother, faces are depth-tested instead of sorted, a face partly behind the eye is clipped instead of
  dropped, and wireframe lines are 1 pixel wide. Each view also keeps its waterline as one mesh, with the same
  pixels. This has not been run on Windows, macOS or an integrated GPU. `seacraft-gui --no-gpu-hull` draws the
  hull the old way, and the app falls back to it, with a message in the log, when the GPU refuses the mesh or
  a view's texture. On `container-230m` at level 5 that old drawing asks for a 403 MiB buffer and panics, so
  there it is no way out. No change to any computed number.
- GUI: the hull is drawn solid, so it looks darker and the grid no longer shows through it. No change to any
  computed number.
- A website at <https://havan.github.io/SeaCraft/>, built from `site/`. Its numbers and drawings come from
  running `seacraft` on the example hulls each time it is published. No change to any computed number.
- GUI: text is now set in DejaVu Sans and DejaVu Sans Mono, which replace egui's default fonts. Body and
  button text go from 12.5 to 12 pt to keep the same apparent size. The remove, layer visibility and
  wide dock buttons now use symbols those fonts contain, so they draw on every machine.
- GUI: Help > About SeaCraft shows the copyright, the warranty and licence notice, that results are not
  validated, a link to the source, and the licence texts. `--help` on both programs carries the notice too.
- `cargo xtask dist --target TRIPLE` builds the folder a release archive is made from, with the full
  licence text of every crate compiled in.
- Release builds for Linux (archive, AppImage, Flatpak bundle), Windows (zip) and macOS (disk images for Apple
  and Intel chips), made by a workflow that creates a draft release from a version tag. The window has a
  SeaCraft icon, and on Windows a window that cannot open says why in a message box.
- GUI: orbiting and hovering are faster with the waterplane on: the waterline is cut once per mesh and plane
  instead of once per view per frame. No change to any computed number.

## 0.2.1 (2026-11-07)

First public release. No change to any computed number.

- Licence is now `GPL-3.0-or-later`. Tags before this one say `GPL-2.0-or-later` but contain the same
  Apache-2.0-only code, so read them as `GPL-3.0-or-later` too.
- Corrected attribution, and added `NOTICE`, `DISCLAIMER.md` and a third-party licence list.
- Design reports, CLI text with stability criteria, and the GUI's criteria panels now say results are not
  validated. JSON and CSV output are unchanged.
- Added contributor documentation and CI.
- Concurrent solver calls share one thread budget instead of each starting a thread per core.
- The test gate takes about a quarter of the time: one optimised build that keeps debug checks.

## 0.2.0 (2026-11-06)

- GUI: one analysis dock, start screen, New design dialog, Model and Analysis menus, background jobs with
  stale results marked, theme tokens, layer management, recent files, message log, autosave and crash recovery.
- Example hull library: Wigley, runabout, trawler, piyade kayık, yacht and container ship.
- Stability past 90° of heel; hulls open at the deck are closed with a watertight lid; crease junctions pinned.
- Body plan convention: looking forward from aft, starboard on the right.

## 0.1.0 (2026-10-24)

First complete version: `.fef` round-trip, FREE!ship subdivision, hydrostatics, stability, IMO criteria,
loading conditions, damage stability, resistance, seakeeping, lines plans, exports, design report, command
line, control channel, MCP server and the desktop modeller.
