#!/usr/bin/env bash
# portfolio/rollup.sh — aggregate economics + delivery across N projects.
#
# Given a list of projects (each a directory with its own .beads/ and
# optional .bv/economics.json overlay), this runs one bvr per project and emits
# a single rollup JSON. The rollup is the canonical primitive for a
# multi-project finance dashboard, PMO overview, or cross-project agent
# coordinator.
#
# Usage:
#   ./rollup.sh project-a-dir project-b-dir [project-c-dir...]
#
# Assumption per project directory:
#   - .beads/issues.jsonl
#   - .bv/economics.json (for economics; optional — portfolio shows null if absent)
#
# Output: JSON on stdout with shape
#   {
#     "generated_at": "...",
#     "project_count": N,
#     "totals": {
#       "daily_burn": ...,
#       "forecast_cost_to_complete": ...,
#       "open_items": ...,
#       "closed_items_in_window": ...
#     },
#     "coverage": { "currencies": [...], "forecast_projects": ..., "known_forecast_cost": ... },
#     "by_project": [
#       { "project": "...", "burn": ..., "cost_to_complete": ..., "open_items": ...,
#         "guards_tripped": [...], "data_hash": ..., "overlay_hash": ... },
#       ...
#     ]
#   }
#
# Incomplete totals and incompatible currencies produce null.

set -euo pipefail

if [[ $# -eq 0 ]]; then
  echo "usage: $0 project-dir [project-dir...]" >&2
  exit 2
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
exec python3 "$SCRIPT_DIR/../contracts.py" portfolio "$@"
