#!/usr/bin/env bash
# Owner / delivery-lead lens — rewrites the triad as a delivery-posture
# briefing: how is capacity distributed, what urgency cohorts are live,
# where is the schedule pressure.
#
# Deliberately skips per-issue IDs. Owners want aggregates, not claim
# commands.
#
# Usage: ./brief.sh [runs-dir]
set -euo pipefail
RUNS_DIR="${1:-.bv/runs}"

DL="$RUNS_DIR/delivery.json"
EC="$RUNS_DIR/economics.json"

exec 9<"$RUNS_DIR"
flock -s 9
python3 "$(dirname "${BASH_SOURCE[0]}")/../../contracts.py" validate "$RUNS_DIR" delivery

printf '== delivery posture — %s ==\n\n' "$(jq -r '.generated_at' "$DL")"

OPEN=$(jq -r '.open_issues' "$DL")
printf 'active work: %s open issue(s)\n\n' "$OPEN"

printf 'flow mix (where capacity is going):\n'
jq -r '.flow_distribution[] | "  \(.category | ascii_upcase):  \(.pct)%  (\(.count) item\(if .count == 1 then "" else "s" end))"' "$DL"

printf '\nurgency cohorts:\n'
jq -r '.urgency_profile[] | "  \(.category | ascii_upcase):  \(.pct)%  (\(.count))"' "$DL"

printf '\nmilestone pressure:\n'
PRESSURE_COUNT=$(jq '.milestone_pressure | length' "$DL")
if [[ "$PRESSURE_COUNT" -eq 0 ]]; then
  printf '  none (no due_date items inside window)\n'
else
  jq -r '.milestone_pressure[] | "  \(.id)  \(if .is_overdue then "OVERDUE" else "due soon" end)\(if .is_blocked then " [BLOCKED]" else "" end): \(.title)"' "$DL"
fi

if [[ -f "$EC" ]]; then
  printf '\ndelivery-adjacent economics:\n'
  jq -r '
    ((.inputs.currency // "") | gsub("^\\s+|\\s+$"; "") | if length == 0 then "currency unspecified" else . end) as $currency |
    "  burn rate:       \(.projections.burn_rate_per_day) \($currency)/day",
    "  throughput:      \(.projections.throughput_issues_per_day | .*100|round/100) items/day",
    "  cost to finish:  \(.projections.cost_to_complete | if . == null then "—" else "\(.) \($currency)" end)",
    (.guards | to_entries[] | select(.value == true) | "  guard: \(.key)")
  ' "$EC"
fi
