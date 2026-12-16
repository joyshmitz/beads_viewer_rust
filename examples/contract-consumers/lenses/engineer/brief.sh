#!/usr/bin/env bash
# Engineer lens — concise terminal briefing from the cached triad.
#
# Answers: "what should I do right now, what unblocks the most, what's
# blocking me?" Leans on overview (next step) + delivery (flow mix as a
# sanity check that we're not drowning in debt) + economics (cost-of-delay
# ordering mirrors blocks_count, useful when picking between equal-priority
# items).
#
# Usage: ./brief.sh [runs-dir]
set -euo pipefail
RUNS_DIR="${1:-.bv/runs}"

exec 9<"$RUNS_DIR"
flock -s 9
python3 "$(dirname "${BASH_SOURCE[0]}")/../../contracts.py" validate "$RUNS_DIR" overview delivery

OV="$RUNS_DIR/overview.json"
DL="$RUNS_DIR/delivery.json"
EC="$RUNS_DIR/economics.json"

printf '== engineer brief — %s ==\n\n' "$(jq -r '.generated_at' "$OV")"

printf 'graph state:\n'
jq -r '.summary | "  open=\(.open_issues)  in_progress=\(.in_progress_issues)  blocked=\(.blocked_issues)  cycles=\(.cycle_count)"' "$OV"

printf '\nnext moves (unlock coverage):\n'
jq -r '(.unlock_maximizers // [])[:10] |
  if length == 0 then "  no unlock recommendations"
  else .[] | "  \(.id)  +\(.marginal_unlocks) unlocks  — \(.title)\n    claim: \(.claim_command)" end' "$OV"

printf '\nflow mix (sanity check):\n'
jq -r '.flow_distribution[] | select(.count>0) | "  \(.category): \(.count) (\(.pct)%)"' "$DL"

if [[ ! -f "$EC" ]]; then
  printf '\neconomics unavailable (no overlay)\n'
  exit 0
fi

printf '\ntop open blockers by downstream reach (includes historical dependents):\n'
jq -r '.projections.cost_of_delay[:5][] | "  \(.id)  deps=\(.dependents_count)  — \(.title)"' "$EC"

printf '\nguards:\n'
jq -r '.guards | to_entries | map(select(.value==true)) | if length==0 then "  none tripped" else .[] | "  * \(.key)" end' "$EC"
