"""Exercise the published shell consumers with an existing bvr and disposable projects."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parent
TRIAD = ROOT / "triad.sh"
ROLLUP = ROOT / "portfolio/rollup.sh"


class ConsumerTests(unittest.TestCase):
    def setUp(self):
        project = tempfile.TemporaryDirectory(prefix="bvr reports ")
        self.addCleanup(project.cleanup)
        self.work = Path(project.name).resolve()
        self.env = os.environ.copy()
        for key in ["BV_OUTPUT_FORMAT", "TOON_DEFAULT_FORMAT", "BVR_TRIAD_ALLOW_STALE",
                    "BVR_RUNS_DIR", "BVR_HTML_SKIP_TRIAD", "BEADS_DB", "BEADS_DIR", "BD_DB",
                    "BEADS_JSONL"]:
            self.env.pop(key, None)
        name = self.env.pop("BVR_BIN", None) or "bvr"
        binary = shutil.which(name)
        self.assertTrue(binary, f"missing bvr executable: {name}")
        self.binary = Path(binary).resolve()
        (self.work / "bvr").symlink_to(self.binary)
        self.env["PATH"] = str(self.work) + os.pathsep + self.env["PATH"]
        self.unknown = self.project("unknown")
        self.known = self.project("one hour", 60)
        self.zero = self.project("real zero", 60, rate=0)

    def project(self, name, minutes=None, rate=85, currency="USD", overlay=True):
        path = self.work / name
        (path / ".beads").mkdir(parents=True)
        task = dict(id="T-1", title=name, status="open", priority=2, issue_type="task")
        if minutes is not None:
            task["estimated_minutes"] = minutes
        (path / ".beads/issues.jsonl").write_text(json.dumps(task) + "\n", encoding="utf-8")
        if overlay:
            (path / ".bv").mkdir()
            settings = dict(hourly_rate=rate, hours_per_day=6, currency=currency)
            (path / ".bv/economics.json").write_text(json.dumps(settings), encoding="utf-8")
        return path

    def invoke(self, *args, success=True, cwd=None, error=None):
        result = subprocess.run(
            args, cwd=cwd or self.work, env=self.env, capture_output=True, text=True, timeout=30
        )
        self.assertEqual(result.returncode == 0, success, (args, result.stderr, result.stdout))
        if error is not None:
            self.assertIn(error, result.stderr)
        return result.stdout

    def generate(self, project, dest=None):
        dest = dest or project / ".bv/runs"
        self.invoke(TRIAD, project / ".beads/issues.jsonl", project / ".bv/economics.json", dest)
        return dest

    def brief(self, audience, runs, **kwargs):
        return self.invoke(ROOT / "lenses" / audience / "brief.sh", runs, **kwargs)

    def pages(self, runs):
        dest = self.work / "html"
        self.invoke("python3", "-B", ROOT / "html/render.py", "--runs-dir", runs, "--out-dir", dest)
        return {page.stem: page.read_text(encoding="utf-8") for page in dest.glob("*.html")}

    def test_path_fallback_forces_json_even_in_a_toon_environment(self):
        self.env.update(BV_OUTPUT_FORMAT="toon", TOON_DEFAULT_FORMAT="toon")
        runs = self.generate(self.known)
        documents = [json.loads((runs / f"{name}.json").read_text(encoding="utf-8"))
                     for name in ("overview", "delivery", "economics")]
        self.assertEqual({doc["output_format"] for doc in documents}, {"json"})
        self.assertEqual(len({doc["data_hash"] for doc in documents}), 1)
        self.assertEqual(documents[2]["projections"]["cost_to_complete"], 85)

    def test_explicit_binary_takes_precedence_and_failure_never_falls_back(self):
        local = self.work / "target/release/bvr"
        local.parent.mkdir(parents=True)
        local.symlink_to(shutil.which("false"))
        self.env["BVR_BIN"] = str(self.binary)
        runs = self.generate(self.known)
        self.env["BVR_BIN"] = str(self.work / "absent")
        self.invoke(ROLLUP, self.known, success=False)
        self.env.pop("BVR_BIN")
        self.invoke(TRIAD, self.known / ".beads/issues.jsonl",
                    self.known / ".bv/economics.json", runs, success=False)

    def test_snapshot_is_shared_even_if_the_source_changes_between_commands(self):
        issues = self.known / ".beads/issues.jsonl"
        wrapper = self.work / "change after first read"
        wrapper.write_text(
            '#!/bin/sh\nset -eu\n"$REAL_BVR" "$@"\n'
            'if [ "$1" = --robot-overview ]; then printf "%s\\n" "$NEXT_ROW" > "$LIVE"; fi\n',
            encoding="utf-8",
        )
        wrapper.chmod(0o700)
        # bvr data_hash need not change when only the estimate changes.
        row = json.loads(issues.read_text(encoding="utf-8"))
        row["estimated_minutes"] = 120
        self.env.update(BVR_BIN=str(wrapper), REAL_BVR=str(self.binary),
                        LIVE=str(issues), NEXT_ROW=json.dumps(row))
        runs = self.generate(self.known)
        self.assertEqual(json.loads(issues.read_text(encoding="utf-8")), row)
        data = json.loads((runs / "economics.json").read_text(encoding="utf-8"))
        self.assertEqual(data["projections"]["cost_to_complete"], 85)

    def test_input_and_output_cannot_be_the_same_overlay(self):
        settings = self.known / ".bv/economics.json"
        before = settings.read_bytes()
        self.invoke(TRIAD, self.known / ".beads/issues.jsonl", settings,
                    settings.parent, success=False)
        self.assertEqual(settings.read_bytes(), before)

    def test_stale_wal_is_respected_even_in_the_same_second(self):
        beads = self.known / ".beads"
        for name, nanos in [("beads.db", 1), ("issues.jsonl", 2), ("beads.db-wal", 3)]:
            path = beads / name
            path.touch()
            instant = 1_700_000_000_000_000_000 + nanos
            os.utime(path, ns=(instant, instant))
        self.invoke(TRIAD, beads / "issues.jsonl", self.known / ".bv/economics.json",
                    self.work / "reports", success=False, error="refusing stale JSONL input")
        self.invoke(ROLLUP, self.known, success=False, error="refusing stale JSONL input")
        self.env["BVR_TRIAD_ALLOW_STALE"] = "1"
        self.generate(self.known)
        self.assertEqual(json.loads(self.invoke(ROLLUP, self.known))["project_count"], 1)

    def test_missing_and_zero_are_distinct_for_all_lenses(self):
        for project, expected in [(self.unknown, None), (self.zero, 0), (self.known, 85)]:
            with self.subTest(name=project.name):
                runs = self.generate(project)
                self.assertIn("no unlock", self.brief("engineer", runs).lower())
                owner = self.brief("owner", runs)
                money = "—" if expected is None else f"{expected} USD"
                # jq versions differ in whether they preserve the trailing .0
                amount = "—" if expected is None else rf"{expected}(?:\.0+)? USD"
                self.assertRegex(owner, rf"(?m)^  cost to finish:  {amount}$")
                investor = self.brief("investor", runs)
                self.assertRegex(investor, rf"(?m)^  cost to complete:    {amount}$")
                if expected is None:
                    self.assertIn("zero_throughput", owner)
                response = self.invoke("jq", "-f", ROOT / "lenses/erp/adapter.jq",
                                       "--arg", "project", project.name, runs / "economics.json")
                self.assertEqual(json.loads(response)["metrics"]["forecast_cost_to_complete"], expected)
                pages = self.pages(runs)
                self.assertIn(f"cost_to_complete</td><td>{money}</td>", pages["investor"])
                self.assertIn(f">{money}</span><span", pages["owner"])

    def test_empty_work_and_tiny_cost_are_not_fabricated_zeroes(self):
        project = self.project("empty")
        (project / ".beads/issues.jsonl").write_text("", encoding="utf-8")
        runs = self.generate(project)
        self.assertIn("cost to finish:  —", self.brief("owner", runs))
        report = json.loads(self.invoke(ROLLUP, project))
        self.assertIsNone(report["totals"]["forecast_cost_to_complete"])
        self.assertEqual(report["totals"]["open_items"], 0)
        tiny = self.generate(self.project("fraction", 60, rate=0.001))
        self.assertIn("cost_to_complete</td><td>0.001 USD", self.pages(tiny)["investor"])

    def test_demo_uses_current_project(self):
        result = subprocess.run([ROOT / "demo.sh"], cwd=self.known, env=self.env,
                                capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("engineer brief", result.stdout)
        self.assertIn("financial summary", result.stdout)
        record = json.loads(result.stdout[result.stdout.index("{"):])
        self.assertEqual(record["project"], self.known.name)
        self.assertEqual(record["metrics"]["forecast_cost_to_complete"], 85)

    def test_absent_overlay_cannot_reuse_a_cached_forecast(self):
        runs = self.generate(self.known)
        self.generate(self.project("without settings", overlay=False), runs)
        self.assertFalse((runs / "economics.json").exists())
        self.assertNotIn("cost to finish", self.brief("owner", runs))
        self.assertIn("unavailable", self.brief("engineer", runs))

    def test_failure_leaves_previous_reports_intact(self):
        runs = self.generate(self.known)
        snapshots = {path: path.read_bytes() for path in runs.glob("*.json")}
        self.assertEqual(len(snapshots), 3)
        invalid = self.work / "invalid.json"
        invalid.write_text("bad overlay", encoding="utf-8")
        self.invoke(TRIAD, self.unknown / ".beads/issues.jsonl", invalid, runs, success=False)
        self.assertEqual(snapshots, {path: path.read_bytes() for path in runs.glob("*.json")})

    def test_partial_jsonl_does_not_replace_reports_or_enter_portfolio(self):
        runs = self.generate(self.known)
        snapshots = {path: path.read_bytes() for path in runs.glob("*.json")}
        issues = self.known / ".beads/issues.jsonl"
        with issues.open("a", encoding="utf-8") as file:
            file.write('{"id":"B","title":"lost","issue_type":"task","status":""}\n')
        # A stale-export override cannot authorize a rejected record.
        self.env["BVR_TRIAD_ALLOW_STALE"] = "1"
        self.invoke(TRIAD, issues, self.known / ".bv/economics.json", runs,
                    success=False, error="rejected JSONL records")
        self.assertEqual(snapshots, {path: path.read_bytes() for path in runs.glob("*.json")})
        self.invoke(ROLLUP, self.known, success=False, error="rejected JSONL records")

    def test_erp_rejects_direct_economics_from_partial_data(self):
        issues = self.known / ".beads/issues.jsonl"
        with issues.open("a", encoding="utf-8") as file:
            file.write("truncated\n")
        raw = self.invoke(self.binary, "--robot-economics", "--format", "json",
                          "--beads-file", issues, "--economics-overlay", self.known / ".bv/economics.json")
        selected = json.loads(raw)["source_provenance"]["selected"]
        self.assertEqual(selected["jsonl_load"]["rejected_records"], 1)
        path = self.work / "direct-economics.json"
        path.write_text(raw, encoding="utf-8")
        response = self.invoke("jq", "-f", ROOT / "lenses/erp/adapter.jq", path,
                               success=False, error="incomplete input")
        self.assertEqual(response, "")

    def test_cached_partial_report_cannot_issue_claims_even_with_matching_hashes(self):
        runs = self.generate(self.known)
        path = runs / "delivery.json"
        data = json.loads(path.read_bytes())
        for selected, problem in [
            ({"jsonl_load": {"rejected_records": 1, "readiness_withheld": True}}, "rejected JSONL records"),
            ({"unavailable_repos": ["missing"]}, "unavailable workspace"),
            ({"jsonl_load": "broken"}, "invalid source metadata"),
            (None, "invalid source metadata"),
        ]:
            with self.subTest(selected=selected):
                data["source_provenance"]["selected"] = selected
                path.write_text(json.dumps(data), encoding="utf-8")
                for lens in ["engineer", "owner", "investor"]:
                    self.assertEqual(self.brief(lens, runs, success=False, error=problem), "")
                pages = self.pages(runs)
                self.assertEqual(set(pages), {"index", "engineer", "owner", "investor"})
                for page in pages.values():
                    self.assertIn(problem, page)
                    self.assertNotIn("br update", page)
                    self.assertNotIn("85 USD", page)

    def test_explicit_mismatched_hash_is_rejected_by_shell_lenses(self):
        runs = self.generate(self.unknown)
        other = self.project("other", 60)
        task = other / ".beads/issues.jsonl"
        row = json.loads(task.read_text(encoding="utf-8"))
        row["id"] = "T-2"
        task.write_text(json.dumps(row), encoding="utf-8")
        shutil.copyfile(self.generate(other) / "economics.json", runs / "economics.json")
        for lens in ["engineer", "owner", "investor"]:
            self.assertEqual(self.brief(lens, runs, success=False), "")
        pages = self.pages(runs)
        self.assertEqual(len(pages), 4)
        for page in pages.values():
            self.assertIn("data_hash mismatch", page)
            self.assertNotIn("85 USD", page)

    def test_incompatible_versions_are_never_combined(self):
        runs = self.generate(self.known)
        path = runs / "economics.json"
        data = json.loads(path.read_text(encoding="utf-8"))
        data["version"] = "v0.2.1"
        path.write_text(json.dumps(data), encoding="utf-8")
        self.assertEqual(self.brief("owner", runs, success=False), "")
        page = self.pages(runs)["investor"]
        self.assertIn("version mismatch", page)
        self.assertNotIn("85 USD", page)

    def test_portfolio_coverage_cannot_turn_missing_into_zero(self):
        for projects, total, known, count in [
            ([self.unknown], None, None, 0),
            ([self.zero], 0, 0, 1),
            ([self.known, self.unknown], None, 85, 1),
            ([self.known, self.zero], 85, 85, 2),
            ([self.known, self.project("no overlay", overlay=False)], None, 85, 1),
        ]:
            with self.subTest(projects=projects):
                report = json.loads(self.invoke(ROLLUP, *projects))
                self.assertEqual(report["project_count"], len(projects))
                self.assertEqual(report["totals"]["forecast_cost_to_complete"], total)
                self.assertEqual(report["coverage"]["known_forecast_cost"], known)
                self.assertEqual(report["coverage"]["forecast_projects"], count)
                self.assertEqual(report["totals"]["open_items"], len(projects))

    def test_portfolio_never_adds_unlike_currencies_or_drops_a_missing_project(self):
        euro = self.project("euro", 120, currency="EUR")
        report = json.loads(self.invoke(ROLLUP, self.known, euro))
        self.assertIsNone(report["totals"]["forecast_cost_to_complete"])
        self.assertIsNone(report["totals"]["daily_burn"])
        self.assertIsNone(report["coverage"]["known_forecast_cost"])
        self.assertEqual(report["coverage"]["currencies"], ["EUR", "USD"])
        self.invoke(ROLLUP, self.known, self.work / "not here", success=False)

    def test_portfolio_rejects_duplicate_roots_and_their_aliases(self):
        alias = self.work / "same project"
        alias.symlink_to(self.known, target_is_directory=True)
        for duplicate in [alias, self.known]:
            self.assertEqual(self.invoke(ROLLUP, self.known, duplicate, success=False), "")

    def test_portfolio_uses_one_binary_for_all_projects(self):
        # A stale project-local binary must not override the selected tool.
        local = self.known / "target/release/bvr"
        local.parent.mkdir(parents=True)
        local.symlink_to(shutil.which("false"))
        report = json.loads(self.invoke(ROLLUP, self.known, self.zero))
        self.assertEqual(report["totals"]["forecast_cost_to_complete"], 85)
        metadata = self.generate(self.known) / "economics.json"
        version = json.loads(metadata.read_text(encoding="utf-8"))["version"]
        self.assertEqual({row["version"] for row in report["by_project"]}, {version})

    def test_blank_currency_and_optional_erp_project(self):
        runs = self.generate(self.project("blank", 60, currency="  "))
        response = self.invoke("jq", "-f", ROOT / "lenses/erp/adapter.jq", runs / "economics.json")
        record = json.loads(response)
        self.assertEqual(record["project"], "unknown")
        self.assertIsNone(record["currency"])
        self.assertIn("currency unspecified", self.brief("owner", runs))
        self.assertIn("currency unspecified", self.brief("investor", runs))

    def test_render_uses_callers_relative_paths(self):
        self.env["BVR_RUNS_DIR"] = "one hour/.bv/isolated-runs"
        self.invoke(ROOT / "html/render.sh", "one hour/.beads/issues.jsonl",
                    "one hour/.bv/economics.json", "one hour/pages")
        page = (self.known / "pages/investor.html").read_text(encoding="utf-8")
        self.assertIn("85 USD", page)
        self.assertNotIn("project: bvr", page)
        self.assertTrue((self.known / ".bv/isolated-runs/economics.json").is_file())

    def test_real_br_clean_export_and_dirty_tracker(self):
        root = self.work / "live"
        root.mkdir()
        tracker_env = self.env.copy()
        def br(*args):
            subprocess.run(["br", *args], cwd=root, env=tracker_env, check=True,
                           capture_output=True, timeout=30)
        br("init", "--prefix", "sample")
        br("create", "--title", "Ready", "--type", "task")
        br("sync", "--flush-only")
        issues = root / ".beads/issues.jsonl"
        db = root / ".beads/beads.db"
        # A clean br export can update database metadata just after writing JSONL.
        newer = issues.stat().st_mtime_ns + 1
        os.utime(db, ns=(newer, newer))
        # A caller may have another br workspace selected.
        self.env["BEADS_JSONL"] = str(self.work / "not-the-test-export")
        self.generate(root)
        self.invoke(TRIAD, "issues.jsonl", "../rates.json", "../relative", cwd=issues.parent)
        relative = json.loads((root / "relative/delivery.json").read_bytes())
        self.assertEqual(relative["open_issues"], 1)
        nested = issues.parent / "nested"
        nested.mkdir()
        self.invoke(TRIAD, "../issues.jsonl", "../../rates.json", "../../from-child", cwd=nested)
        self.assertEqual(json.loads((root / "from-child/delivery.json").read_bytes())["open_issues"], 1)
        br("create", "--no-auto-flush", "--title", "Not yet exported", "--type", "task")
        self.invoke(TRIAD, "issues.jsonl", "../rates.json", "../relative",
                    cwd=issues.parent, success=False, error="refusing stale JSONL input")
        self.invoke(TRIAD, "../issues.jsonl", "../../rates.json", "../../from-child",
                    cwd=nested, success=False, error="refusing stale JSONL input")
        self.assertEqual(self.invoke(ROLLUP, root, success=False, error="refusing stale JSONL input"), "")
        br("sync", "--flush-only")
        report = json.loads(self.invoke(ROLLUP, root))
        self.assertEqual(report["totals"]["open_items"], 2)

    def test_no_default_currency_or_aggregation_of_incompatible_windows(self):
        unlabelled = self.project("unlabelled", 60, currency=None)
        runs = self.generate(unlabelled)
        self.assertNotIn("USD", self.brief("investor", runs))
        self.assertNotIn("USD", self.pages(runs)["investor"])
        response = self.invoke("jq", "-f", ROOT / "lenses/erp/adapter.jq",
                               "--arg", "project", "unlabelled", runs / "economics.json")
        self.assertIsNone(json.loads(response)["currency"])
        report = json.loads(self.invoke(ROLLUP, self.known, unlabelled))
        self.assertIsNone(report["totals"]["forecast_cost_to_complete"])
        other = self.project("weekly", 60)
        path = other / ".bv/economics.json"
        config = json.loads(path.read_text(encoding="utf-8"))
        config["throughput_window_days"] = 7
        path.write_text(json.dumps(config), encoding="utf-8")
        report = json.loads(self.invoke(ROLLUP, self.known, other))
        self.assertIsNone(report["totals"]["closed_items_in_window"])
        self.assertEqual(report["totals"]["forecast_cost_to_complete"], 170)


if __name__ == "__main__":
    unittest.main()
