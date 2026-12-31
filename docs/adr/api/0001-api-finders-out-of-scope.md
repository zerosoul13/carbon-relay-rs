# graphite-api-rs ADR 0001: Legacy finder surfaces (Whisper/Carbonlink) are out of scope

- Status: Accepted
- Date: 2026-12-20 (BRO-251 decision; landed on `main` 2026-12-31 by BRO-435)
- Owner: Sillyon (BRO-251; founder-approved Tier 2 implement-or-exclude sweep)
- Component: graphite-api-rs
- Related: BRO-38, VDC row `api.finders`, go-carbon-rs ADR 0001 (carbonlink out
  of scope), VDC row `cache.storage.whisper` (Whisper on-disk storage out of scope)

## Context

graphite-web discovers series through its finder layer: `WhisperFinder` walks
the on-disk `.wsp` files, and `CarbonlinkFinder` asks a carbon daemon's
carbonlink server for the newest points still buffered in its in-memory cache.
The pinned graphite-api v1.1.3 oracle exposes the same two finder surfaces
(`WhisperFinder`, `CarbonlinkFinder`) as its storage-discovery layer for
`/metrics/find` and `/render`.

The Brownfield stack replaces both backing stores: ClickHouse ReplacingMergeTree
replaces Whisper (`cache.storage.whisper` is already out of scope), and
go-carbon-rs does not serve carbonlink (go-carbon-rs ADR 0001). A legacy finder
would therefore have nothing to discover — there are no `.wsp` files to walk and
no carbonlink endpoint to query. graphite-api-rs instead reads ClickHouse
directly through its own storage finder for `/metrics/find` and `/render`.

The scorecard row `api.finders` was catalogued as a Gap until this decision.

## Decision

1. **Do not re-implement the legacy finder surfaces.** graphite-api-rs does not
   ship `WhisperFinder` or `CarbonlinkFinder`, and does not promise parity with
   graphite-web's `.wsp` or carbonlink discovery behaviour.
2. **Define the storage-discovery path.** graphite-api-rs serves `/metrics/find`
   and `/render` from a single ClickHouse-backed finder that reads ClickHouse
   directly, consistent with the recent-point read path in go-carbon-rs ADR 0001.
3. **Record the exclusion.** `api.finders` is out of scope for the VDC drop-in
   claim and removed from the in-scope denominator (its standard 1.0 weight goes
   to 0.0). No Whisper/Carbonlink finder parity scenario is required.

## Consequences

- Deployments that relied on graphite-web's Whisper/Carbonlink finders are
  covered by the ClickHouse-backed finder instead; they must not expect `.wsp`
  or carbonlink discovery from the Rust stack.
- This closes the api-side counterpart of two already-recorded exclusions:
  `cache.storage.whisper` (Whisper on-disk storage) and `cache.carbonlink`
  (carbonlink cache queries). The storage-discovery surface is now explicit
  end to end: ingest → ClickHouse → graphite-api-rs direct reads.
- The in-scope VDC denominator drops by 1.0 weighted unit (46 → 45 in-scope
  capabilities at the 2026-12-20 baseline).

## Re-opening

To bring `api.finders` back in scope, implement a storage finder with executable
parity evidence against the pinned graphite-api oracle for `/metrics/find` and
`/render`, surface it on the component README matrix, and (for *Proven drop-in*)
add a Lean 4 implementation-refinement proof — then move the row back to
`scope: "in"` with a weight justified in `docs/scorecard/README.md`.
