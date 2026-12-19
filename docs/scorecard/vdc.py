#!/usr/bin/env python3
"""Compute the Verified Drop-in Coverage (VDC) score from the capability catalog.

VDC is the north-star metric for the Graphite modernization: the weighted share
of catalogued, in-scope capabilities that are Proven drop-in.

    VDC = weighted proven capabilities / weighted in-scope capabilities

Phase 0 weighting is equal-count: every in-scope capability has weight 1.0 and
out-of-scope capabilities have weight 0.0 (they are deliberate non-goals and are
excluded from both numerator and denominator).

Status is *derived* from four movement-rule gates, never asserted by hand:

    proven          implemented=yes AND parity_tested=yes AND lean_proven=yes AND readme_visible=yes
    tested          implemented=yes AND parity_tested=yes AND readme_visible=yes AND lean_proven=no
    partial         implemented in {yes, partial} AND (parity_tested=no OR readme_visible=no)
    gap             implemented=no (in-scope)
    out_of_scope    scope=out

Usage:
    python3 docs/scorecard/vdc.py [--catalog PATH] [--out-dir DIR]

Writes <out-dir>/scorecard.json and <out-dir>/scorecard.md and prints a one-line
summary. Exits non-zero if the catalog fails validation.
"""

from __future__ import annotations

import argparse
import datetime as _dt
import json
import sys
from pathlib import Path

GATES = ("implemented", "parity_tested", "lean_proven", "readme_visible")
STATUS_ORDER = ("proven", "tested", "partial", "gap", "out_of_scope")
IN_SCOPE_STATUSES = ("proven", "tested", "partial", "gap")
COMPONENTS = ("relay", "cache", "api")

STATUS_LABEL = {
    "proven": "Proven drop-in",
    "tested": "Tested (proof pending)",
    "partial": "Partial",
    "gap": "Gap",
    "out_of_scope": "Out of scope",
}


def derive_status(row: dict) -> str:
    if row["scope"] == "out":
        return "out_of_scope"

    impl = row["implemented"]
    parity = row["parity_tested"]
    lean = row["lean_proven"]
    readme = row["readme_visible"]

    if impl == "yes" and parity == "yes" and lean == "yes" and readme == "yes":
        return "proven"
    if impl == "yes" and parity == "yes" and readme == "yes":
        return "tested"
    if impl in ("yes", "partial"):
        return "partial"
    return "gap"


def validate(catalog: dict) -> None:
    if catalog.get("schema_version") != 1:
        raise SystemExit("unsupported catalog schema_version")
    seen: set[str] = set()
    for row in catalog["capabilities"]:
        rid = row.get("id")
        if not rid or rid in seen:
            raise SystemExit(f"duplicate or missing capability id: {rid!r}")
        seen.add(rid)

        scope = row.get("scope")
        if scope not in ("in", "out"):
            raise SystemExit(f"{rid}: scope must be 'in' or 'out', got {scope!r}")

        if row.get("component") not in COMPONENTS:
            raise SystemExit(f"{rid}: unknown component {row.get('component')!r}")

        try:
            weight = float(row["weight"])
        except (KeyError, ValueError):
            raise SystemExit(f"{rid}: weight missing or not numeric")
        if scope == "in" and weight <= 0:
            raise SystemExit(f"{rid}: in-scope weight must be > 0")
        if scope == "out" and weight != 0:
            raise SystemExit(f"{rid}: out-of-scope weight must be 0")

        # The three drop-in gates are "not applicable" for out-of-scope rows; a
        # capability can still be (or not be) visible on the README matrix.
        for gate in GATES:
            val = row.get(gate, "-")
            if scope == "out" and gate != "readme_visible":
                if val != "-":
                    raise SystemExit(f"{rid}: out-of-scope gate {gate} must be '-'")
                continue
            allowed = {"yes", "no", "partial"} if gate == "implemented" else {"yes", "no"}
            if val not in allowed:
                raise SystemExit(f"{rid}: bad {gate} value {val!r}")


def compute(catalog: dict) -> dict:
    rows = []
    per_status = {s: 0 for s in STATUS_ORDER}
    per_status_weighted = {s: 0.0 for s in STATUS_ORDER}
    per_component = {
        c: {"in_scope": 0, "proven": 0, "tested": 0, "partial": 0, "gap": 0, "out_of_scope": 0}
        for c in COMPONENTS
    }
    in_scope_weight = 0.0
    proven_weight = 0.0

    for row in catalog["capabilities"]:
        status = derive_status(row)
        weight = float(row["weight"])
        out = dict(row)
        out["status"] = status
        rows.append(out)

        per_status[status] += 1
        per_status_weighted[status] += weight
        per_component[row["component"]][status] += 1

        if status == "out_of_scope":
            continue
        per_component[row["component"]]["in_scope"] += 1
        in_scope_weight += weight
        if status == "proven":
            proven_weight += weight

    in_scope_count = sum(per_status[s] for s in IN_SCOPE_STATUSES)
    vdc = proven_weight / in_scope_weight if in_scope_weight > 0 else 0.0
    tested_plus_proven = per_status_weighted["proven"] + per_status_weighted["tested"]
    tested_coverage = tested_plus_proven / in_scope_weight if in_scope_weight > 0 else 0.0

    return {
        "metric": "VDC",
        "weighting": catalog.get("weighting"),
        "date": _dt.date.today().isoformat(),
        "oracles": catalog["oracles"],
        "counts": per_status,
        "in_scope_count": in_scope_count,
        "out_of_scope_count": per_status["out_of_scope"],
        "proven_count": per_status["proven"],
        "vdc": vdc,
        "tested_coverage_diagnostic": tested_coverage,
        "per_component": per_component,
        "capabilities": rows,
    }


def _pct(x: float) -> str:
    return f"{x * 100:.1f}%"


def render_markdown(result: dict) -> str:
    c = result["per_component"]
    lines: list[str] = []
    lines.append("# Verified Drop-in Coverage")
    lines.append("")
    lines.append(
        "One number the team follows for the Graphite modernization: the weighted share "
        "of catalogued, in-scope capabilities that are **Proven drop-in**."
    )
    lines.append("")
    lines.append(f"## Score — {_pct(result['vdc'])}")
    lines.append("")
    lines.append(
        f"**{result['proven_count']}** proven of **{result['in_scope_count']}** in-scope "
        f"capabilities ({result['out_of_scope_count']} out-of-scope capabilities excluded)."
    )
    lines.append("")
    lines.append(
        f"Parity diagnostic: **{_pct(result['tested_coverage_diagnostic'])}** of in-scope "
        "capabilities are Proven or parity-tested (the drop-in progress that is ahead of "
        "the Lean-refinement headline). Recorded as `tested_coverage_diagnostic` in "
        "`scorecard.json`."
    )
    lines.append("")
    lines.append(f"Baseline date: **{result['date']}**. Weighting: **{result['weighting']}**.")
    lines.append("")
    lines.append("Pinned oracle versions:")
    lines.append("")
    for comp, oracle in result["oracles"].items():
        lines.append(f"- **{comp}**: {oracle['upstream']} {oracle['version']} (`{oracle['pin']}`)")
    lines.append("")
    lines.append("## Status counts")
    lines.append("")
    lines.append("| Status | Count | Definition |")
    lines.append("| --- | --- | --- |")
    lines.append(
        f"| Proven drop-in | {result['counts']['proven']} | implemented + parity-tested + Lean-proven + README-visible |"
    )
    lines.append(
        f"| Tested (proof pending) | {result['counts']['tested']} | implemented + parity-tested + README-visible; Lean proof pending |"
    )
    lines.append(
        f"| Partial | {result['counts']['partial']} | implemented but missing parity evidence and/or README visibility |"
    )
    lines.append(f"| Gap | {result['counts']['gap']} | in-scope but not implemented |")
    lines.append(
        f"| Out of scope | {result['counts']['out_of_scope']} | deliberate non-goal (weight 0, excluded) |"
    )
    lines.append("")
    lines.append("## By component")
    lines.append("")
    lines.append("| Component | In scope | Proven | Tested | Partial | Gap | Out of scope |")
    lines.append("| --- | --- | --- | --- | --- | --- | --- |")
    for comp in COMPONENTS:
        d = c[comp]
        lines.append(
            f"| {comp} | {d['in_scope']} | {d['proven']} | {d['tested']} | "
            f"{d['partial']} | {d['gap']} | {d['out_of_scope']} |"
        )
    lines.append("")
    lines.append("## Movement rules")
    lines.append("")
    lines.append(
        "A capability **counts** as Proven drop-in only when all four gates hold; the "
        "scorecard derives status from the gates, so a hand-written status cannot drift:"
    )
    lines.append("")
    lines.append("1. **implemented** — the code path exists and is wired in.")
    lines.append(
        "2. **parity_tested** — executable evidence (parity harness, differential fuzz, or "
        "oracle-derived unit/conformance test) that behaviour matches the pinned oracle."
    )
    lines.append(
        "3. **lean_proven** — a Lean 4 proof linked to the implementation (refinement), "
        "not just a model check."
    )
    lines.append(
        "4. **readme_visible** — the capability appears on the compatibility matrix / README."
    )
    lines.append("")
    lines.append(
        "> Note: only capabilities with a Lean implementation-refinement proof linked to "
        "Rust source hashes count as Proven drop-in. At this snapshot go-carbon-rs has "
        "`DROP-CFG-02` (`cache.config.write-strategy-rejection`), `DROP-ING-02` and "
        "`DROP-TIME-02` (`cache.ingest.invalid-retention`) refined in Lean, and graphite-api-rs "
        "has `DROP-TIME-03` refined (`api.render` remains Tested because its other clauses are "
        "unproven); the relay has no Lean proofs."
    )
    lines.append("")
    lines.append("## Capability catalog")
    lines.append("")
    lines.append("| ID | Component | Area | Capability | Status | Evidence |")
    lines.append("| --- | --- | --- | --- | --- | --- |")
    for row in result["capabilities"]:
        lines.append(
            f"| `{row['id']}` | {row['component']} | {row['area']} | {row['capability']} "
            f"| {STATUS_LABEL[row['status']]} | {row['evidence']} |"
        )
    lines.append("")
    lines.append(
        "_Generated by `docs/scorecard/vdc.py` from `docs/scorecard/capabilities.json`. "
        "Refresh weekly or on merge._"
    )
    lines.append("")
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description="Compute the VDC score.")
    parser.add_argument(
        "--catalog",
        default=Path(__file__).resolve().parent / "capabilities.json",
        type=Path,
        help="path to capabilities.json (default: alongside this script)",
    )
    parser.add_argument(
        "--out-dir",
        default=Path(__file__).resolve().parent,
        type=Path,
        help="directory to write scorecard.json and scorecard.md",
    )
    args = parser.parse_args()

    catalog = json.loads(args.catalog.read_text())
    validate(catalog)
    result = compute(catalog)

    args.out_dir.mkdir(parents=True, exist_ok=True)
    (args.out_dir / "scorecard.json").write_text(json.dumps(result, indent=2) + "\n")
    (args.out_dir / "scorecard.md").write_text(render_markdown(result))

    print(
        f"VDC = {_pct(result['vdc'])} "
        f"({result['proven_count']}/{result['in_scope_count']} in-scope; "
        f"{result['counts']['tested']} tested, {result['counts']['partial']} partial, "
        f"{result['counts']['gap']} gap, {result['counts']['out_of_scope']} out-of-scope) — "
        f"date {result['date']}"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
