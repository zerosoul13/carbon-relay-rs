# graphite-api-rs ADR 0002: Image (PNG) rendering is out of scope

- Status: Accepted
- Date: 2026-12-20 (BRO-251 decision; landed on `main` 2026-12-31 by BRO-435)
- Owner: Sillyon (BRO-251; founder-approved Tier 2 implement-or-exclude sweep)
- Component: graphite-api-rs
- Related: BRO-41, VDC row `api.render-png`

## Context

graphite-web's `/render` endpoint can return several output formats, including
PNG images (`format=png`) and SVG. The pinned graphite-api v1.1.3 oracle serves
JSON responses and does not render images. The drop-in target for the read path
is graphite-web, so PNG rendering is a graphite-web capability that has no
graphite-api equivalent.

BRO-41 bundles two concerns: (a) an explicit decision on PNG/image rendering,
and (b) hardening response-format and tag edge cases (`seriesByTag`, tag
ordering, empty/null series) beyond the starter golden-signal set. This decision
covers only (a); (b) is separate implement/parity work and remains in scope.

PNG rendering was not catalogued before this decision.

## Decision

1. **Do not implement image rendering.** graphite-api-rs's `/render` serves JSON
   (and any other text formats it already supports), not PNG/SVG images.
2. **Record the exclusion.** `api.render-png` is catalogued as out of scope with
   weight 0.0 (it was never in scope, so the denominator is unchanged by the row
   beyond its existence). No PNG parity scenario is required.
3. **Keep the rest of BRO-41 in scope.** Response-format and tag edge-case
   hardening is tracked separately and is not affected by this exclusion.

## Consequences

- Dashboards or consumers that request `format=png` from graphite-web must render
  client-side or use a different renderer; graphite-api-rs will not return
  images.
- The read-path drop-in claim is bounded to JSON (and supported text) rendering,
  which is what the pinned graphite-api oracle serves.

## Re-opening

To bring `api.render-png` in scope, implement PNG rendering with executable
parity evidence against graphite-web's PNG output, surface it on the component
README matrix, and (for *Proven drop-in*) add a Lean 4 implementation-refinement
proof — then move the row to `scope: "in"` with a weight justified in
`docs/scorecard/README.md`.
