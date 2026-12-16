use std::fs;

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

fn economics(issues: &[Value]) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("issues.jsonl");
    let overlay = dir.path().join("economics.json");
    let rows: Vec<_> = issues.iter().map(Value::to_string).collect();
    fs::write(&data, rows.join("\n")).unwrap();
    fs::write(&overlay, r#"{"hourly_rate":100,"hours_per_day":6}"#).unwrap();
    let output = assert_cmd::cargo::cargo_bin_cmd!("bvr")
        .current_dir(dir.path())
        .args(["--robot-economics", "--beads-file"])
        .arg(data)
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
