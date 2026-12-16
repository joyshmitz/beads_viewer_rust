#!/usr/bin/env bash
# triad.sh — run the three bvr robot-projection primitives against a beads
# corpus and cache the JSON envelopes.
#
# Usage:
#   ./triad.sh [beads-file] [overlay-json] [out-dir]
#
# Defaults:
#   beads-file   .beads/issues.jsonl (relative to working directory)
#   overlay-json .bv/economics.json  (copy from examples/contract-consumers/economics.sample.json)
#   out-dir      .bv/runs            (inside .bv/ so cached JSON stays gitignored)
#
# Output files after successful validation:
#   <out-dir>/overview.json
#   <out-dir>/delivery.json
#   <out-dir>/economics.json (only with an overlay)
#
# Each file is a stable, machine-readable contract. Lens renderers and
# downstream consumers read from here; nobody re-runs bvr per lens.

set -euo pipefail

BEADS_FILE="${1:-.beads/issues.jsonl}"
OVERLAY="${2:-.bv/economics.json}"
OUT_DIR="${3:-.bv/runs}"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
exec python3 "$SCRIPT_DIR/contracts.py" triad "$BEADS_FILE" "$OVERLAY" "$OUT_DIR"
