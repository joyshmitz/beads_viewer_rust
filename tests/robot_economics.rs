mod support;

use std::fs;
use std::path::Path;

use assert_cmd::Command;
use serde_json::{Value, json};

fn issue(id: &str, status: &str, blockers: &[&str]) -> Value {
    let dependencies: Vec<_> = blockers
        .iter()
        .map(|blocker| json!({"issue_id": id, "depends_on_id": blocker, "type": "blocks"}))
        .collect();
    json!({
        "id": id, "title": format!("Issue {id}"), "status": status,
        "priority": 2, "issue_type": "task", "dependencies": dependencies
    })
}

fn economics_command(dir: &Path, issues: &[Value]) -> Command {
    let data = dir.join("issues.jsonl");
    let rows: Vec<_> = issues.iter().map(Value::to_string).collect();
    fs::write(&data, rows.join("\n")).unwrap();
    let mut command = support::bvr();
    command
        .current_dir(dir)
        .env_remove("BVR_ECONOMICS_OVERLAY")
        .args(["--robot-economics", "--beads-file"])
        .arg(data);
    command
}

fn economics(issues: &[Value]) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let overlay = dir.path().join("economics.json");
    fs::write(&overlay, r#"{"hourly_rate":100,"hours_per_day":6}"#).unwrap();
    let output = economics_command(dir.path(), issues)
        .arg("--economics-overlay")
        .arg(overlay)
        .assert()
        .success();
    serde_json::from_slice(&output.get_output().stdout).unwrap()
}

#[test]
fn terminal_blockers_cannot_crowd_open_blockers_out_of_cost_of_delay() {
    // All 20 default slots would otherwise go to closed issues with three dependents.
    let closed: Vec<_> = (0..20).map(|i| format!("C-{i}")).collect();
    let mut issues: Vec<_> = closed.iter().map(|id| issue(id, "closed", &[])).collect();
    let mut blockers: Vec<_> = closed.iter().map(String::as_str).collect();
    issues.push(issue("D1", "open", &blockers));
    blockers.push("OPEN");
    // The blocker must be open, but its graph count includes closed dependents.
    issues.push(issue("D2", "closed", &blockers));
    blockers.push("ACTIVE");
    issues.push(issue("D3", "open", &blockers));
    issues.push(issue("OPEN", "open", &[]));
    issues.push(issue("ACTIVE", "in_progress", &[]));

    let output = economics(&issues);
    assert_eq!(output["schema_version"], "1");
    assert_eq!(output["projections"]["burn_rate_per_day"], 600.0);
    assert_eq!(
        output["projections"]["cost_of_delay"],
        json!([
            {"id":"OPEN", "title":"Issue OPEN", "dependents_count":2, "rate_per_day":600.0},
            {"id":"ACTIVE", "title":"Issue ACTIVE", "dependents_count":1, "rate_per_day":600.0}
        ])
    );
}

#[test]
fn only_terminal_blockers_leave_cost_of_delay_empty() {
    let output = economics(&[
        issue("C", "closed", &[]),
        issue("T", "tombstone", &[]),
        issue("D", "open", &["C", "T"]),
    ]);
    assert_eq!(output["projections"]["cost_of_delay"], json!([]));
}

#[test]
fn economic_drag_uses_open_status_not_readiness() {
    let output = economics(&[
        issue("Z", "deferred", &[]),
        issue("A", "blocked", &[]),
        issue("B", "awaiting_review", &[]),
        issue("C", " ClOsEd ", &[]),
        issue("T", " TombStone ", &[]),
        issue("D", "open", &["Z", "A", "B", "C", "T"]),
    ]);
    let ids: Vec<_> = output["projections"]["cost_of_delay"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["A", "B", "Z"]);
}

#[test]
fn economics_estimates_include_exactly_half_coverage() {
    let mut estimated = issue("A", "open", &[]);
    estimated["estimated_minutes"] = json!(90);
    let mut unestimated = issue("B", "in_progress", &[]);
    unestimated["estimated_minutes"] = json!(0);
    let mut issues = [estimated, unestimated, issue("C", "closed", &[])];
    let output = economics(&issues);

    assert_eq!(output["inputs"]["open_issues"], 2);
    assert_eq!(output["inputs"]["estimate_coverage_pct"], 0.5);
    assert_eq!(output["guards"]["estimate_coverage_below_threshold"], false);
    assert_eq!(output["guards"]["zero_throughput"], true);
    // At 50% coverage the second issue gets the known mean of 90 minutes.
    assert_eq!(output["projections"]["cost_to_complete"], 300.0);

    // Reopening the third issue lowers coverage to 1/3 without adding throughput.
    issues[2]["status"] = json!("open");
    let below = economics(&issues);
    assert_eq!(below["inputs"]["open_issues"], 3);
    assert_eq!(below["inputs"]["estimate_coverage_pct"], 1.0 / 3.0);
    assert_eq!(below["guards"]["estimate_coverage_below_threshold"], true);
    assert_eq!(below["guards"]["zero_throughput"], true);
    let projections = below["projections"].as_object().unwrap();
    assert!(!projections.contains_key("cost_to_complete"));
}

#[test]
fn economics_omits_cost_when_estimates_and_throughput_are_missing() {
    let output = economics(&[issue("A", "open", &[])]);
    assert_eq!(output["guards"]["estimate_coverage_below_threshold"], true);
    assert_eq!(output["guards"]["zero_throughput"], true);
    assert_eq!(output["guards"]["no_budget_envelope"], true);
    let projections = output["projections"].as_object().unwrap();
    assert_eq!(projections["burn_rate_per_day"], 600.0);
    assert!(!projections.contains_key("cost_to_complete"));
    assert!(!projections.contains_key("budget_utilization_pct"));
}

#[test]
fn economics_overlay_flag_overrides_the_environment() {
    let dir = tempfile::tempdir().unwrap();
    let env = dir.path().join("default.json");
    let flag = dir.path().join("override.json");
    fs::write(&env, r#"{"hourly_rate":50,"hours_per_day":8}"#).unwrap();
    fs::write(&flag, r#"{"hourly_rate":85,"hours_per_day":6}"#).unwrap();
    let run = |override_path: Option<&Path>| -> Value {
        let mut command = economics_command(dir.path(), &[issue("A", "open", &[])]);
        command.env("BVR_ECONOMICS_OVERLAY", &env);
        if let Some(path) = override_path {
            command.arg("--economics-overlay").arg(path);
        }
        let output = command.assert().success();
        serde_json::from_slice(&output.get_output().stdout).unwrap()
    };
    let default = run(None);
    let explicit = run(Some(&flag));
    assert_eq!(default["projections"]["burn_rate_per_day"], 400.0);
    assert_eq!(explicit["projections"]["burn_rate_per_day"], 510.0);
    for output in [&default, &explicit] {
        assert_eq!(output["overlay_hash"].as_str().unwrap().len(), 16);
        assert_eq!(output["data_hash"].as_str().unwrap().len(), 16);
    }
    assert_eq!(default["data_hash"], explicit["data_hash"]);
    assert_ne!(default["overlay_hash"], explicit["overlay_hash"]);
}

#[test]
fn economics_overlay_missing_or_invalid_does_not_emit_projections() {
    let dir = tempfile::tempdir().unwrap();
    let issues = [issue("A", "open", &[])];
    economics_command(dir.path(), &issues)
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicates::str::contains("requires --economics-overlay"));

    let invalid = dir.path().join("negative.json");
    fs::write(&invalid, r#"{"hourly_rate":-1,"hours_per_day":6}"#).unwrap();
    economics_command(dir.path(), &issues)
        .env("BVR_ECONOMICS_OVERLAY", invalid)
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicates::str::contains("hourly_rate must be"));
}
