#!/usr/bin/env python3
"""Negative and positive fixtures for the VDC scorecard drift gate."""

from __future__ import annotations

import contextlib
import io
import json
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import vdc  # noqa: E402

SCORECARD_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCORECARD_DIR.parents[1]


class VdcDriftGateTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.pins_path = vdc.resolve_pins_path(None)

    def run_check(self, *args: str) -> tuple[int, str, str]:
        out = io.StringIO()
        err = io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            rc = vdc.main(["--check", "--pins", str(self.pins_path), *args])
        return rc, out.getvalue(), err.getvalue()

    def make_committed_copy(self, tmp: Path) -> Path:
        out_dir = tmp / "scorecard"
        out_dir.mkdir()
        for name in ("scorecard.md", "scorecard.json"):
            shutil.copy2(SCORECARD_DIR / name, out_dir / name)
        return out_dir

    def test_committed_scorecard_matches_generated_output(self) -> None:
        rc, out, err = self.run_check()
        self.assertEqual(rc, 0, err)
        self.assertIn("committed scorecard matches", out)

    def test_stale_markdown_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            out_dir = self.make_committed_copy(Path(tmp))
            md = out_dir / "scorecard.md"
            md.write_text(md.read_text().replace("2026-12-20", "2026-12-18", 1))
            rc, _, err = self.run_check("--out-dir", str(out_dir))
            self.assertEqual(rc, 1)
            self.assertIn("drift detected", err)
            self.assertIn("scorecard.md", err)

    def test_stale_json_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            out_dir = self.make_committed_copy(Path(tmp))
            data = json.loads((out_dir / "scorecard.json").read_text())
            data["vdc"] = 1.0
            (out_dir / "scorecard.json").write_text(json.dumps(data, indent=2) + "\n")
            rc, _, err = self.run_check("--out-dir", str(out_dir))
            self.assertEqual(rc, 1)
            self.assertIn("scorecard.json", err)

    def test_pin_manifest_drift_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            out_dir = self.make_committed_copy(tmp_path)
            pins = json.loads(self.pins_path.read_text())
            pins["pins"]["graphite-api"]["commit"] = "0" * 40
            drifted_pins = tmp_path / "pins.json"
            drifted_pins.write_text(json.dumps(pins) + "\n")
            out = io.StringIO()
            err = io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                rc = vdc.main(
                    [
                        "--check",
                        "--pins",
                        str(drifted_pins),
                        "--out-dir",
                        str(out_dir),
                    ]
                )
            self.assertEqual(rc, 1)
            self.assertIn("0000000", err.getvalue())
            self.assertIn("00a0e5b", err.getvalue())

    def test_missing_scorecard_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            rc, _, err = self.run_check("--out-dir", tmp)
            self.assertEqual(rc, 1)
            self.assertIn("missing: scorecard.json", err)
            self.assertIn("missing: scorecard.md", err)

    def test_hand_copied_pin_literals_are_rejected(self) -> None:
        catalog = json.loads((SCORECARD_DIR / "capabilities.json").read_text())
        catalog["oracles"]["api"]["pin"] = "0886b7a"
        with tempfile.TemporaryDirectory() as tmp:
            bad_catalog = Path(tmp) / "capabilities.json"
            bad_catalog.write_text(json.dumps(catalog))
            with self.assertRaises(SystemExit) as raised:
                vdc.main(["--pins", str(self.pins_path), "--catalog", str(bad_catalog)])
            self.assertIn("hand-maintained", str(raised.exception))


if __name__ == "__main__":
    unittest.main()
