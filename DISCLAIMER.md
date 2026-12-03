# Disclaimer

This disclaimer covers the software, models, data, documentation and every other file in this
repository and in anything built from it (together, "the files").

## Results are not validated

Most of SeaCraft's simulation calculations have not been validated against tank tests, sea trials,
full-scale measurements or approved naval-architecture software. That includes hydrostatics,
stability, damage stability, the weather criterion, resistance, planing and seakeeping.

The automated tests mostly check closed-form cases, such as a box barge, and scripts written for the
project. Many of those reference numbers are not published values, and some simply freeze SeaCraft's
own earlier output to catch changes. [`docs/oracles.md`](docs/oracles.md) says where each one came
from. Passing those tests shows that the code agrees with those cases, not that its results are right
for a real vessel.

Two results have been compared with published tank tests. One is Michell wave resistance for the Wigley
parabolic hull (L/B 10, B/T 1.6) at Froude numbers 0.28–0.37, against Kajitani et al. (1983). It is not a match: Michell
overpredicts the resistance hump near Fn 0.32 by 18–54 % and places it about 0.02 too early, while its hollow
near Fn 0.35 is at the measured speed. The test holds the program to those bands, read from the published
figures ([`docs/oracles.md`](docs/oracles.md) §39). It covers that hull and speed range only.

Hydrostatics and GZ have been compared on that one hull as well, though not with experiment: its hydrostatics at
five drafts against closed forms worked out from the published hull equation, and its GZ curve to 80° against an
independent integration of the same equation ([`docs/oracles.md`](docs/oracles.md) §44, §45). The example model
departs from the equation by up to 5.5 % below half draft, and the test holds it to those measured gaps. No real
hull, no published GZ table and no trimmed condition has been compared.

The Holtrop-Mennen resistance equations reproduce the worked examples printed in Holtrop & Mennen (1982) and
Holtrop (1984), and the Savitsky planing equations reproduce the worked example in Molland, Turnock & Hudson
(2011) ([`docs/oracles.md`](docs/oracles.md) §42, §43). That checks that the equations were transcribed
correctly, not that either method predicts a real vessel's resistance. Differences remain, each stated in
[`docs/oracles.md`](docs/oracles.md) with its size: SeaCraft uses Holtrop's 1984 form factor and hump coefficient,
so the 1982 example's total comes out 1.2 % above the print; it takes the correlation allowance on the hull's
wetted surface only; it solves Savitsky's trim with the centre of pressure under the centre of gravity, resolves
the planing drag as Δ tan τ + D_F, and adds Savitsky's roughness allowance, which Molland's example leaves out.
Of Holtrop's propulsion factors, the relative rotative efficiency reproduces two printed examples; the wake
fraction and thrust deduction are checked only against a hand calculation from the printed formulas.

Strip-theory seakeeping (heave and pitch in regular head waves) has been compared with published tank tests for
two hulls only: Wigley I and III (L/B 10, B/T 1.6) at Fn 0.2 to 0.4, against Journée's (1992) towing-tank
measurements, with the radiation coefficients, the wave loads on the restrained hull and the motions checked
separately ([`docs/oracles.md`](docs/oracles.md) §46). It is not a match everywhere. At 4 to 12 rad/s the heave
added mass agrees within 8–19 % (at 3 rad/s it is up to 60 % off); the pitch damping comes out up to 2.7 times the
measured value at 4 to 7 rad/s, and from about 6 rad/s the pitch added mass is about 30 % low, so the pitch
resonance falls at shorter waves than measured. On Wigley I at Fn 0.4 the pitch peak is overpredicted by about
70 %. In waves of λ/L 1.25 and longer at Fn 0.2 and 0.3, away from resonance, heave on both hulls and pitch on
Wigley III are within 30 % and 30° of the tank; in shorter waves they can be 70 % off. Journée's own strip-theory
calculations, in the figures read for this, show the same pattern, though not at every point. The tests hold the
program to the gaps measured. Nothing else about seakeeping has been compared with experiments: not other hulls,
transom sterns, other headings, the irregular-sea statistics or the MSI.

Floodable length curves (`seacraft floodable`, the MCP tool `floodable_length`, the window's Floodable length
view, the design report's section and the control channel's `damage.floodable`) follow the definitions in Rawson &
Tupper (*Basic Ship Theory*, Vol. 1) and Gillmer & Johnson (*Introduction to Naval Architecture*, 1982), the
trial-waterline method of Gillmer & Johnson and the triangle check of Rawson & Tupper; neither book prints worked
numbers. They are checked against a box barge's closed form and against SeaCraft's own
damage solver ([`docs/oracles.md`](docs/oracles.md) §53-§55), not against a published floodable length table or
approved software. The margin line is measured from the moulded deck edge, with no deck thickness, every
compartment is full breadth with one permeability, and the factor of subdivision is the user's: SeaCraft does not
compute it from the rules. A compartment that passes the check is not shown to meet SOLAS or any other rule.

The wave pattern (`seacraft waves`, the MCP tool `wave_pattern`, the Wave pattern view and Plan view contours in the
window, the design report) is far-field thin-ship theory: free waves only, without the local disturbance, so near the hull
it is not the hull wave profile. It is computed upright at the draft; heel and trim are ignored. It has been
checked against its own far-field asymptotics and Kelvin's wedge geometry ([`docs/oracles.md`](docs/oracles.md)
§40), not against a measured wave pattern: none was found for the Wigley hull. Transom sterns are computed and
flagged, not refused. The wash height and the catamaran interference are thin-ship estimates in deep water: the
wash height is not a wash assessment against any rule or limit, and the interference has not been compared with
a published catamaran result or a towing test ([`docs/oracles.md`](docs/oracles.md) §41). The speed-regime
sentences use SeaCraft's own bands, not published thresholds.

Building patterns (station moulds, profile and transom) and the printed table of offsets are geometry the
program computed from the hull. They have not been compared with a built boat, and no printed set has been
measured. A builder must print at 100 %, measure the printed calibration rules, and check dimensions against
the design before cutting anything.

Plywood panel patterns are the least-stretch flattening of the modelled surface. Their stretch and seam drift
are geometry measured against the model, not a bending test of plywood: a panel the program says lies flat may
still not take the shape, and no plywood thickness is allowed for. The 2 mm and 0.1 % limits are the project's
provisional judgement, not a published rule, and no boat has yet been built from these patterns.

Results can be wrong, including results that look plausible. A qualified person must check them
independently before anyone relies on them for a design, construction, operating or safety decision.

## Not an approval

SeaCraft does not approve anything. A `PASS` against an IMO, SOLAS or other criterion is arithmetic
on the program's own numbers. It does not show compliance, and it does not replace the approval of a
classification society, flag state, or other authority. A design report produced by SeaCraft is not
a stability booklet or a certificate.

## No warranty

The files are provided "as is", without warranty of any kind, express or implied, including warranties
of accuracy, merchantability, fitness for a particular purpose and non-infringement.

## No liability

To the fullest extent permitted by law, the SeaCraft contributors are not liable for any claim, damage,
loss, injury or other liability arising from the files or from their use, modification or distribution,
whether in contract, tort or otherwise.

## No indemnity

No contributor indemnifies, defends or holds harmless anyone who uses, modifies or distributes the
files, including against claims that the files infringe someone else's rights.

## Your responsibility

Whoever uses the files is solely responsible for how they use them, for what they make with them, and
for complying with the laws and rules that apply. The contributors do not authorise, endorse or accept
responsibility for any harmful or unlawful use.

## No endorsement

Using, modifying or distributing the files does not mean that any contributor endorses you, your
product, your vessel or your results. Do not use a contributor's name to suggest such an endorsement
without written permission.

## Relation to the licence

This disclaimer adds to the warranty and liability terms of the licence the files are distributed under
([`LICENSE`](LICENSE), sections 15 and 16). It does not restrict any right that licence grants; where
the two differ, the licence governs.
