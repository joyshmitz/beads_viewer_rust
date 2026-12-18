"""Produce a consistent set of bvr JSON reports or a portfolio summary."""

from datetime import datetime, timezone
import fcntl
import hashlib
import json
import math
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile


REPORTS = ("overview", "delivery", "economics")


def binary(root):
    local = root / "target/release/bvr"
    override = os.environ.get("BVR_BIN")
    if not override and local.is_file() and os.access(local, os.X_OK):
        return local.resolve()
    path = shutil.which(override or "bvr")
    if not path:
        raise ValueError(f"executable not found: {override or 'bvr'}")
    return Path(path).resolve()


def clean_export(path):
    # br can update its own sync metadata after a successful export. Only
    # accept that explanation for a verified export from this exact tracker.
    directory = path.absolute().parent
    if directory.name != ".beads":
        directory = directory.resolve()
    if path.name != "issues.jsonl" or directory.name != ".beads":
        return False
    db = directory / "beads.db"
    if not db.is_file() or db.stat().st_size == 0:
        return False
    env = os.environ.copy()
    env.pop("BD_DB", None)
    env.pop("BEADS_JSONL", None)
    env.update(BEADS_DIR=str(directory.resolve()), BEADS_DB=str(db.resolve()))
    try:
        result = subprocess.run(
            ["br", "sync", "--status", "--no-auto-flush", "--no-auto-import", "--json"],
            cwd=directory.parent.resolve(), env=env, capture_output=True, check=True, timeout=15,
        )
        status = json.loads(result.stdout)
    except (OSError, ValueError, subprocess.SubprocessError):
        return False
    return (
        isinstance(status, dict)
        and status.get("dirty_count") == 0
        and status.get("db_newer") is False
        and status.get("jsonl_newer") is False
        and status.get("coverage_drift") is False
        and status.get("workspace_health") == "healthy"
        and status.get("jsonl_content_hash") == hashlib.sha256(path.read_bytes()).hexdigest()
    )


def check_source(path):
    if not path.is_file():
        raise ValueError(f"missing issues file: {path}")
    if os.environ.get("BVR_TRIAD_ALLOW_STALE") == "1":
        return
    modified = path.stat().st_mtime_ns
    # A checkpoint can retire the WAL. Check the database after it and
    # inspect each file only once, without an is_file/stat race.
    for name in ("beads.db-wal", "beads.db"):
        tracker = path.with_name(name)
        try:
            info = tracker.stat()
        except FileNotFoundError:
            continue
        if stat.S_ISREG(info.st_mode) and info.st_mtime_ns > modified:
            if clean_export(path):
                return
            raise ValueError(
                f"refusing stale JSONL input {path}, newer tracker state at {tracker}. "
                "Run br sync --flush-only or set BVR_TRIAD_ALLOW_STALE=1 for a historical snapshot."
            )


def source_warning(data):
    # data_hash describes surviving issues. The same hash can be produced
    # after dropping an invalid blocker or by a genuinely complete export.
    if "source_provenance" not in data:  # Older cached reports.
        return ""
    provenance = data["source_provenance"]
    selected = provenance.get("selected") if isinstance(provenance, dict) else None
    if not isinstance(selected, dict):
        return "invalid source metadata"
    if selected.get("unavailable_repos"):
        return "unavailable workspace sources"
    if "jsonl_load" not in selected:
        return ""
    load = selected["jsonl_load"]
    if (not isinstance(load, dict) or type(load.get("rejected_records")) is not int
            or load["rejected_records"] < 0 or type(load.get("readiness_withheld")) is not bool):
        return "invalid source metadata"
    if load["rejected_records"]:
        return "rejected JSONL records"
    if load["readiness_withheld"]:
        return "readiness withheld"
    return ""


def check_report(name, data):
    if not isinstance(data, dict) or data.get("output_format") != "json":
        raise ValueError(f"not a {name} JSON envelope")
    warning = source_warning(data)
    if warning:
        raise ValueError(f"refusing {name} with {warning}")
    for field in ("version", "data_hash", "generated_at"):
        if not isinstance(data.get(field), str) or not data[field].strip():
            raise ValueError(f"missing {field} in {name}")
    if name != "overview" and data.get("schema_version") != "1":
        raise ValueError(f"unsupported {name} schema")
    if name == "overview":
        count = data["summary"]["open_issues"]
    elif name == "delivery":
        count = data["open_issues"]
        for field in ("flow_distribution", "urgency_profile", "milestone_pressure"):
            if not isinstance(data.get(field), list):
                raise ValueError(f"missing delivery {field}")
    else:
        count = data["inputs"]["open_issues"]
        projections = data["projections"]
        for key in ("burn_rate_per_day", "throughput_issues_per_day", "cost_to_complete"):
            if key == "cost_to_complete" and projections.get(key) is None:
                continue
            number = projections[key]
            if type(number) not in (int, float) or not math.isfinite(number) or number < 0:
                raise ValueError(f"invalid {key}")
        if not isinstance(data.get("guards"), dict) or not data.get("overlay_hash"):
            raise ValueError("incomplete economics report")
    if type(count) is not int or count < 0:
        raise ValueError(f"invalid open count in {name}")


def read_reports(folder, required=("overview", "delivery")):
    reports = {}
    for name in REPORTS:
        path = folder / f"{name}.json"
        if name not in required and not path.exists():
            continue
        data = json.loads(path.read_bytes())
        check_report(name, data)
        reports[name] = data
    for field in ("data_hash", "version"):
        if len({data[field] for data in reports.values()}) != 1:
            raise ValueError(f"{field} mismatch in {folder}")
    return reports


def run(executable, name, issues, overlay=None):
    command = [executable, f"--robot-{name}", "--beads-file", issues, "--format", "json"]
    if overlay is not None:
        command.extend(["--economics-overlay", overlay])
    env = os.environ.copy()
    for key in ("BEADS_DB", "BEADS_DIR", "BD_DB", "BV_DATA_SOURCE", "BVR_ECONOMICS_OVERLAY"):
        env.pop(key, None)
    return subprocess.check_output(command, env=env)


def triad(issues, overlay, dest):
    executable = binary(Path.cwd())
    check_source(issues)
    dest.mkdir(parents=True, exist_ok=True)
    # Lock the directory itself. Readers take a shared lock on the same inode.
    directory = os.open(dest, os.O_RDONLY | os.O_DIRECTORY)
    try:
        fcntl.flock(directory, fcntl.LOCK_EX)
        targets = [dest / f"{name}.json" for name in REPORTS]
        for target in targets:
            if target.is_symlink() or (target.exists() and not target.is_file()):
                raise ValueError(f"invalid report destination: {target}")
            if target.resolve() in (issues.resolve(), overlay.resolve()):
                raise ValueError(f"input would be overwritten: {target}")
        with tempfile.TemporaryDirectory(dir=dest) as scratch:
            stage = Path(scratch)
            # data_hash alone cannot detect an estimate-only edit.
            snapshot = stage / "issues.jsonl"
            shutil.copyfile(issues, snapshot)
            for name in REPORTS:
                if name == "economics" and not overlay.exists():
                    print(f"triad: overlay {overlay} missing, skipping economics", file=sys.stderr)
                    continue
                raw = run(executable, name, snapshot, overlay if name == "economics" else None)
                (stage / f"{name}.json").write_bytes(raw)
            reports = read_reports(stage)
            # No public file changes before all commands and checks succeed.
            for target in targets:
                staged = stage / target.name
                if staged.exists():
                    staged.replace(target)
                elif target.exists():
                    target.replace(stage / "superseded-economics.json")
            print(f"triad: wrote {', '.join(reports)} to {dest}")
    finally:
        os.close(directory)


def project(root, executable):
    issues = root / ".beads/issues.jsonl"
    overlay = root / ".bv/economics.json"
    check_source(issues)
    name = "economics" if overlay.exists() else "delivery"
    data = json.loads(run(executable, name, issues, overlay if name == "economics" else None))
    check_report(name, data)
    inputs = data.get("inputs", {})
    projections = data.get("projections", {})
    currency = (inputs.get("currency") or "").strip() or None
    return {
        "project": root.resolve().name,
        "version": data["version"],
        "currency": currency,
        "burn": projections.get("burn_rate_per_day"),
        "cost_to_complete": projections.get("cost_to_complete"),
        "open_items": inputs.get("open_issues", data.get("open_issues")),
        "closed_items_in_window": inputs.get("closed_in_window"),
        "throughput_window_days": inputs.get("throughput_window_days"),
        "budget_envelope": inputs.get("budget_envelope"),
        "budget_utilization_pct": projections.get("budget_utilization_pct"),
        "estimate_coverage_pct": inputs.get("estimate_coverage_pct"),
        "guards_tripped": [key for key, value in data.get("guards", {}).items() if value],
        "data_hash": data["data_hash"],
        "overlay_hash": data.get("overlay_hash"),
    }


def portfolio(roots):
    if len({root.resolve() for root in roots}) != len(roots):
        raise ValueError("the same project was supplied more than once")
    executable = binary(Path.cwd())
    rows = [project(root, executable) for root in roots]
    if len({row["version"] for row in rows}) != 1:
        raise ValueError("bvr version mismatch between projects")
    currencies = sorted({row["currency"] for row in rows if row["currency"]})
    windows = {row["throughput_window_days"] for row in rows}
    forecasts = [row for row in rows if row["cost_to_complete"] is not None]

    def amount(items, key):
        if len(currencies) != 1 or not items:
            return None
        if any(not row["currency"] or row[key] is None for row in items):
            return None
        return math.fsum(row[key] for row in items)

    return {
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "project_count": len(rows),
        "totals": {
            "daily_burn": amount(rows, "burn"),
            "forecast_cost_to_complete": amount(rows, "cost_to_complete"),
            "open_items": sum(row["open_items"] for row in rows),
            "closed_items_in_window": (
                sum(row["closed_items_in_window"] for row in rows)
                if len(windows) == 1 and None not in windows else None
            ),
        },
        "coverage": {
            "currencies": currencies,
            "forecast_projects": len(forecasts),
            "known_forecast_cost": amount(forecasts, "cost_to_complete"),
        },
        "by_project": rows,
    }


if __name__ == "__main__":
    operation = sys.argv[1] if len(sys.argv) > 1 else "reports"
    args = sys.argv[2:]
    try:
        paths = list(map(Path, args))
        if operation == "triad":
            triad(*paths)
        elif operation == "validate" and len(args) > 1:
            read_reports(paths[0], args[1:])
        elif operation == "portfolio" and paths:
            print(json.dumps(portfolio(paths), indent=2, allow_nan=False))
        else:
            raise ValueError("expected triad <issues> <overlay> <dest>, validate <dir> <names...> or portfolio <projects...>")
    except (OSError, ValueError, TypeError, KeyError, OverflowError, subprocess.CalledProcessError) as error:
        raise SystemExit(f"{operation}: {error}") from error
