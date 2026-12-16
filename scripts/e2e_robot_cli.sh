#!/usr/bin/env bash
# e2e_robot_cli.sh — shell-level robot CLI verification with replay artifacts.
#
# Usage:
#   scripts/e2e_robot_cli.sh [path-to-bvr-binary]
#
# Notes:
# - Requires Python 3 and an existing bvr. Build/test with `rch` separately.
# - E2E_DIFF_FIXTURE may be a JSONL file or a Git revision of E2E_FIXTURE.
# - Reusing E2E_ARTIFACT_DIR keeps earlier runs and prints the new directory.

set -euo pipefail
umask 077

# Exercise the default format unless a scenario explicitly selects another.
unset BEADS_DB BEADS_DIR BD_DB BV_DATA_SOURCE BVR_ECONOMICS_OVERLAY
unset BV_OUTPUT_FORMAT BV_PRETTY_JSON TOON_DEFAULT_FORMAT TOON_STATS TOON_INDENT TOON_KEY_FOLDING

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

BVR="${BVR_BIN:-${1:-${PROJECT_ROOT}/target/debug/bvr}}"
FIXTURE="${E2E_FIXTURE:-${PROJECT_ROOT}/tests/testdata/minimal.jsonl}"
DIFF_FIXTURE="${E2E_DIFF_FIXTURE:-${PROJECT_ROOT}/tests/testdata/all_closed.jsonl}"
ARTIFACT_ROOT="${E2E_ARTIFACT_DIR:-$(mktemp -d "${TMPDIR:-/tmp}/bvr_e2e_robot_XXXXXX")}"

PASS=0
FAIL=0

log() {
    echo "  [robot-e2e] $*"
}

snapshot_baseline() {
    local stdout_file="$1" destination="$2" exit_code="$3" revision
    if [[ "$exit_code" != 0 ]]; then
        # A failed diff has no resolved_revision. Follow bvr's project_dir_for_load_target
        # and resolve_reference_file_path so a valid cwd namesake cannot hide the error.
        python3 -I - "$FIXTURE" "$DIFF_FIXTURE" "$destination" <<'PY' || return 1
import os
from pathlib import Path
import shutil
import sys

fixture, reference, destination = sys.argv[1:]
project = Path(fixture).parent
if project.name == ".beads":
    project = project.parent
# Keep the reference literal. A trailing slash on a file is invalid.
for candidate in (os.path.join(project, reference), reference):
    if os.path.isfile(candidate):
        shutil.copyfile(candidate, destination)
        break
PY
        return 0
    fi
    # Respect the CLI's fixture-relative file precedence. For a Git reference,
    # keep the commit bvr resolved, even when HEAD later moves.
    revision="$(python3 -I -c 'import json, sys; print(json.load(sys.stdin)["resolved_revision"])' < "$stdout_file")" || return 1
    if [[ -f "$revision" && ( "$revision" == /* || "$revision" == "$DIFF_FIXTURE" ) ]]; then
        cp -- "$revision" "$destination"
    elif [[ "$revision" =~ ^[0-9a-f]{40}([0-9a-f]{24})?$ ]]; then
        git -C "$(dirname -- "$FIXTURE")" cat-file blob "$revision:./$(basename -- "$FIXTURE")" > "$destination.partial" &&
            mv -- "$destination.partial" "$destination"
    else
        echo "error: could not snapshot diff baseline $DIFF_FIXTURE" >&2
        return 1
    fi
}

write_artifacts() {
    local scenario="$1"
    shift
    local stdout_file="$1"
    shift
    local stderr_file="$1"
    shift
    local exit_code="$1"
    shift
    local replay_args=()
    local arg quoted
    local stats_setup="unset TOON_STATS"
    if [[ "${TOON_STATS:-}" == 1 ]]; then
        stats_setup="export TOON_STATS=1"
    fi
    local scenario_dir="${ARTIFACT_ROOT}/${scenario}"
    mkdir -- "$scenario_dir" || return 1
    cp "$stdout_file" "$scenario_dir/stdout.txt" || return 1
    cp "$stderr_file" "$scenario_dir/stderr.txt" || return 1
    cp "$FIXTURE" "$scenario_dir/fixture.jsonl" || return 1
    for arg in "$@"; do
        if [[ "$scenario" == robot_diff && "$arg" == "$DIFF_FIXTURE" ]]; then
            snapshot_baseline "$stdout_file" "$scenario_dir/diff_since.jsonl" "$exit_code" || return 1
            if [[ -f "$scenario_dir/diff_since.jsonl" ]]; then
                replay_args+=("\"\$bundle/diff_since.jsonl\"")
                continue
            fi
        fi
        printf -v quoted '%q' "$arg"
        replay_args+=("$quoted")
    done
    cat > "$scenario_dir/replay.sh" <<EOF || return 1
#!/usr/bin/env bash
set -euo pipefail
unset BEADS_DB BEADS_DIR BD_DB BV_DATA_SOURCE BVR_ECONOMICS_OVERLAY
unset BV_OUTPUT_FORMAT BV_PRETTY_JSON TOON_DEFAULT_FORMAT TOON_INDENT TOON_KEY_FOLDING
$stats_setup
default_bvr=$(printf '%q' "$BVR")
BVR_BIN="\${BVR_BIN:-\$default_bvr}"
bundle="\$(CDPATH= cd -- "\$(dirname -- "\$0")" && pwd -P)"
"\$BVR_BIN" ${replay_args[*]} --beads-file "\$bundle/fixture.jsonl"
EOF
    chmod 700 "$scenario_dir/replay.sh" || return 1
    python3 -I - "$scenario" "$BVR" "$FIXTURE" "$exit_code" "$@" <<'PY' > "$scenario_dir/meta.json"
import json
import sys
print(json.dumps({
  "scenario": sys.argv[1],
  "binary": sys.argv[2],
  "fixture": sys.argv[3],
  "exit_code": int(sys.argv[4]),
  "args": sys.argv[5:],
}, indent=2))
PY
}

run_capture() {
    local scenario="$1"
    shift
    local out_dir="${ARTIFACT_ROOT}/_tmp/${scenario}"
    mkdir -p "$out_dir" || return 1
    local stdout_file="${out_dir}/stdout.txt"
    local stderr_file="${out_dir}/stderr.txt"
    local exit_code=0
    if [[ "$scenario" == next_toon ]]; then
        local -x TOON_STATS=1
    fi
    "$BVR" "$@" --beads-file "$FIXTURE" >"$stdout_file" 2>"$stderr_file" || exit_code=$?
    write_artifacts "$scenario" "$stdout_file" "$stderr_file" "$exit_code" "$@" || return 1
    return "$exit_code"
}

pass() {
    PASS=$((PASS + 1))
    log "PASS: $1"
}

fail() {
    FAIL=$((FAIL + 1))
    log "FAIL: $1"
}

check_payload() {
    python3 -I - "$1" "$ARTIFACT_ROOT/$1" <<'PY'
import json
from pathlib import Path
import re
import sys

scenario, folder = sys.argv[1], Path(sys.argv[2])
raw = (folder / "stdout.txt").read_text(encoding="utf-8")
if scenario == "next_toon":
    if not (re.search(r"^output_format: toon$", raw, re.M)
            and re.search(r'^data_hash: (?:"[0-9a-f]{16}"|[0-9a-f]{16})$', raw, re.M)
            and re.search(r"^(id|message): .+", raw, re.M)
            and "savings" in (folder / "stderr.txt").read_text(encoding="utf-8")):
        raise SystemExit("missing TOON envelope, result or statistics")
    sys.exit(0)

data = json.loads(raw)
if scenario != "schema_full" and data["output_format"] != "json":
    raise SystemExit("expected JSON output")
if scenario == "triage_json":
    count = data["triage"]["quick_ref"]["total_open"]
    valid = type(count) is int and count >= 0
elif scenario == "docs_guide":
    valid = data["topic"] == "guide" and isinstance(data["guide"], dict) and data["guide"]
elif scenario == "schema_full":
    valid = isinstance(data["commands"]["robot-triage"], dict)
elif scenario == "graph_dot":
    valid = data["format"] == "dot" and re.fullmatch(r"digraph G \{.*\}\s*", data["graph"], re.S)
elif scenario == "robot_diff":
    valid = (isinstance(data["diff"]["summary"], dict)
             and all(re.fullmatch(r"[0-9a-f]{16}", data[key])
                     for key in ("from_data_hash", "to_data_hash")))
else:
    raise SystemExit("missing payload check for " + scenario)
if not valid:
    raise SystemExit("invalid " + scenario + " payload")
PY
}

check_scenario() {
    if run_capture "$@" && check_payload "$1"; then
        pass "$1"
    else
        fail "$1"
    fi
}

if [[ ! -x "$BVR" ]]; then
    echo "error: bvr binary not found at $BVR" >&2
    exit 1
fi
if [[ "$BVR" != /* ]]; then
    BVR="$PWD/$BVR"
fi
if [[ ! -f "$FIXTURE" ]]; then
    echo "error: fixture not found at $FIXTURE" >&2
    exit 1
fi

# A competing mkdir utility can report success when a different process
# created the directory. Use one exclusive system call to claim the first run.
ARTIFACT_ROOT="$(python3 -I - "$ARTIFACT_ROOT" <<'PY'
import os
from pathlib import Path
import sys
import tempfile

def reserve(root):
    root.mkdir(parents=True, exist_ok=True)
    if not any(root.iterdir()):
        try:
            os.mkdir(root / "_tmp", 0o700)
            return root
        except FileExistsError:
            pass  # Another invocation claimed the empty directory first.
    root = Path(tempfile.mkdtemp(prefix="run-", dir=root))
    os.mkdir(root / "_tmp", 0o700)
    return root

print(reserve(Path(sys.argv[1]).absolute()))
PY
)"

log "Binary: $BVR"
log "Fixture: $FIXTURE"
log "Artifacts: $ARTIFACT_ROOT"

check_scenario triage_json --robot-triage
check_scenario next_toon --robot-next --format toon
check_scenario docs_guide --robot-docs guide
check_scenario schema_full --robot-schema
check_scenario graph_dot --robot-graph --graph-format dot
check_scenario robot_diff --robot-diff --diff-since "$DIFF_FIXTURE"

echo
log "Results: $PASS passed, $FAIL failed"
log "Artifacts preserved at: $ARTIFACT_ROOT"

if [[ "$FAIL" -gt 0 ]]; then
    exit 1
fi
