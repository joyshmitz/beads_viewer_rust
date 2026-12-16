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
fn economics_limits_open_blockers_before_projecting_cost() {
    let dir = tempfile::tempdir().unwrap();
    let overlay = dir.path().join("economics.json");
    fs::write(&overlay, r#"{"hourly_rate":10,"hours_per_day":8}"#).unwrap();
    let issues = [
        issue("C", "closed", &[]),
        issue("A", "open", &[]),
        issue("B", "open", &[]),
        issue("D", "open", &["C", "A", "B"]),
        issue("E", "open", &["C", "B"]),
        issue("F", "open", &["C"]),
    ];
    for (args, expected) in [
        (&[][..], vec!["B", "A"]),
        (&["--insight-limit", "1"], vec!["B"]),
        (&["--insight-limit=0"], vec!["B"]),
    ] {
        let out = economics_command(dir.path(), &issues)
            .arg("--economics-overlay")
            .arg(&overlay)
            .args(args)
            .assert()
            .success();
        let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
        let ids: Vec<_> = value["projections"]["cost_of_delay"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, expected);
        assert_eq!(value["inputs"]["open_issues"], 5);
        assert_eq!(value["projections"]["burn_rate_per_day"], 80.0);
        assert_eq!(
            value["projections"]["cost_of_delay"][0],
            json!({"id":"B", "title":"Issue B", "dependents_count":2, "rate_per_day":80.0})
        );
    }
}

#[test]
fn default_limits_truncate_only_lists_at_twenty() {
    let dir = tempfile::tempdir().unwrap();
    let ids: Vec<_> = (0..21).map(|i| format!("A-{i:02}")).collect();
    let mut issues: Vec<_> = ids
        .iter()
        .map(|id| {
            let mut item = issue(id, "open", &[]);
            item["due_date"] = json!("2000-01-01T00:00:00Z");
            item
        })
        .collect();
    let blockers: Vec<_> = ids.iter().map(String::as_str).collect();
    issues.push(issue("dependent", "open", &blockers));
    let path = dir.path().join("economics.json");
    fs::write(&path, r#"{"hourly_rate":10,"hours_per_day":8}"#).unwrap();
    for (flags, count) in [(&[][..], 20), (&["--insight-limit=21"], 21)] {
        let out = economics_command(dir.path(), &issues)
            .arg("--economics-overlay")
            .arg(&path)
            .args(flags)
            .assert()
            .success();
        let econ: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
        let out = support::bvr()
            .current_dir(dir.path())
            .args(["--robot-delivery", "--beads-file"])
            .arg(dir.path().join("issues.jsonl"))
            .args(flags)
            .assert()
            .success();
        let delivery: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
        assert_eq!(econ["inputs"]["open_issues"], 22);
        assert_eq!(delivery["open_issues"], 22);
        for list in [
            &econ["projections"]["cost_of_delay"],
            &delivery["milestone_pressure"],
        ] {
            let actual: Vec<_> = list
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["id"].as_str().unwrap())
                .collect();
            assert_eq!(actual, blockers[..count]);
        }
    }
}

#[test]
fn economics_large_window_includes_old_closures_without_calendar_underflow() {
    let dir = tempfile::tempdir().unwrap();
    let overlay = dir.path().join("economics.json");
    fs::write(
        &overlay,
        r#"{"hourly_rate":10,"hours_per_day":8,"throughput_window_days":4294967295}"#,
    )
    .unwrap();
    let mut closed = issue("old", "closed", &[]);
    closed["closed_at"] = json!("2000-01-01T00:00:00Z");
    let mut future = issue("future", "closed", &[]);
    future["closed_at"] = json!("9999-12-01T00:00:00Z");
    let out = economics_command(dir.path(), &[closed, future])
        .arg("--economics-overlay")
        .arg(&overlay)
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["inputs"]["throughput_window_days"], u32::MAX);
    assert_eq!(value["inputs"]["closed_in_window"], 1);
    assert_eq!(value["guards"]["zero_throughput"], false);
    assert!(
        value["projections"]["throughput_issues_per_day"]
            .as_f64()
            .unwrap()
            > 0.0
    );
}

#[test]
fn economics_rejects_nonfinite_projections_before_writing_json() {
    let dir = tempfile::tempdir().unwrap();
    let overlay = dir.path().join("economics.json");
    let mut task = issue("A", "open", &[]);
    task["estimated_minutes"] = json!(120);
    for (settings, field) in [
        (
            r#"{"hourly_rate":1e308,"hours_per_day":8}"#,
            "burn_rate_per_day",
        ),
        (
            r#"{"hourly_rate":1e308,"hours_per_day":1}"#,
            "cost_to_complete",
        ),
        (
            r#"{"hourly_rate":50,"hours_per_day":8,"budget_envelope":1e-310}"#,
            "budget_utilization_pct",
        ),
    ] {
        fs::write(&overlay, settings).unwrap();
        for format in ["json", "toon"] {
            economics_command(dir.path(), std::slice::from_ref(&task))
                .args(["--format", format, "--economics-overlay"])
                .arg(&overlay)
                .assert()
                .code(1)
                .stdout("")
                .stderr(predicates::str::contains(field));
        }
    }
}

#[test]
fn large_finite_team_rate_is_not_multiplied_by_dependents() {
    let dir = tempfile::tempdir().unwrap();
    let overlay = dir.path().join("economics.json");
    fs::write(&overlay, r#"{"hourly_rate":1e308,"hours_per_day":1}"#).unwrap();
    let out = economics_command(
        dir.path(),
        &[
            issue("A", "open", &[]),
            issue("B", "open", &["A"]),
            issue("C", "open", &["A"]),
        ],
    )
    .arg("--economics-overlay")
    .arg(&overlay)
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    let blocker = &value["projections"]["cost_of_delay"][0];
    assert_eq!(blocker["dependents_count"], 2);
    assert_eq!(blocker["rate_per_day"], 1e308);
}

#[test]
fn positive_projection_must_not_underflow_to_a_reported_zero() {
    let dir = tempfile::tempdir().unwrap();
    let overlay = dir.path().join("economics.json");
    let mut task = issue("A", "open", &[]);
    task["estimated_minutes"] = json!(1);
    for (settings, field) in [
        (r#"{"hourly_rate":1e-500,"hours_per_day":1}"#, "hourly_rate"),
        (
            r#"{"hourly_rate":1e-200,"hours_per_day":1e-200}"#,
            "burn_rate_per_day",
        ),
        (
            r#"{"hourly_rate":1e-323,"hours_per_day":1}"#,
            "cost_to_complete",
        ),
        (
            r#"{"hourly_rate":1e-200,"hours_per_day":1,"budget_envelope":1e200}"#,
            "budget_utilization_pct",
        ),
    ] {
        fs::write(&overlay, settings).unwrap();
        for format in ["json", "toon"] {
            economics_command(dir.path(), std::slice::from_ref(&task))
                .args(["--format", format, "--economics-overlay"])
                .arg(&overlay)
                .assert()
                .code(1)
                .stdout("")
                .stderr(predicates::str::contains(field));
        }
    }
}

#[test]
fn economics_zero_budget_preserves_the_amount_without_dividing_by_zero() {
    let dir = tempfile::tempdir().unwrap();
    let overlay = dir.path().join("economics.json");
    let mut task = issue("A", "open", &[]);
    task["estimated_minutes"] = json!(60);
    for rate in [0.0, 100.0] {
        let settings = json!({"hourly_rate":rate, "hours_per_day":6, "budget_envelope":0});
        fs::write(&overlay, settings.to_string()).unwrap();
        let out = economics_command(dir.path(), std::slice::from_ref(&task))
            .arg("--economics-overlay")
            .arg(&overlay)
            .assert()
            .success();
        let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
        assert_eq!(value["inputs"]["budget_envelope"], 0.0);
        assert_eq!(value["guards"]["no_budget_envelope"], false);
        assert_eq!(value["projections"]["cost_to_complete"], rate);
        assert!(value["projections"].get("budget_utilization_pct").is_none());
    }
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
    for blank in ["", "  \t "] {
        economics_command(dir.path(), &issues)
            .env("BVR_ECONOMICS_OVERLAY", blank)
            .assert()
            .code(1)
            .stdout("")
            .stderr(predicates::str::contains("requires --economics-overlay"));
    }

    let invalid = dir.path().join("negative.json");
    fs::write(&invalid, r#"{"hourly_rate":-1,"hours_per_day":6}"#).unwrap();
    economics_command(dir.path(), &issues)
        .env("BVR_ECONOMICS_OVERLAY", invalid)
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicates::str::contains("hourly_rate must be"));
}
