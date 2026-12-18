#![allow(clippy::too_many_lines)]

#[path = "support/discovery.rs"]
pub mod discovery_fixture;
mod support;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use assert_cmd::Command;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use bvr::store_consistency::{
    ConsistencyCheckLimits, ConsistencyStatus, check_store_consistency_with_hook,
    resolve_store_context_for_beads_dir,
};

fn bvr_cmd(cwd: &Path) -> Command {
    let mut cmd = support::bvr();
    cmd.current_dir(cwd);
    cmd
}

fn write_jsonl(path: &Path, issues: &[Value]) {
    let mut body = String::new();
    for issue in issues {
        body.push_str(&serde_json::to_string(issue).expect("serialize issue"));
        body.push('\n');
    }
    fs::write(path, body).expect("write jsonl");
}

fn write_sqlite(
    path: &Path,
    issues: &[(&str, &str, &str, i32)],
    deps: &[(&str, &str, &str)],
    wal_mode: bool,
) {
    let conn = rusqlite::Connection::open(path).expect("open sqlite");
    conn.pragma_update(None, "synchronous", "OFF")
        .expect("disable test fsync");
    if wal_mode {
        conn.pragma_update(None, "journal_mode", "WAL")
            .expect("enable WAL");
    }
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS issues (
            id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'open',
            priority INTEGER NOT NULL DEFAULT 2,
            issue_type TEXT NOT NULL DEFAULT 'task',
            assignee TEXT,
            updated_at TEXT,
            ephemeral INTEGER NOT NULL DEFAULT 0,
            deleted_at TEXT
        );
        CREATE TABLE IF NOT EXISTS labels (
            issue_id TEXT NOT NULL,
            label TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS dependencies (
            issue_id TEXT NOT NULL,
            depends_on_id TEXT NOT NULL,
            type TEXT NOT NULL DEFAULT 'blocks'
        );",
    )
    .expect("create schema");
    for (id, title, status, priority) in issues {
        conn.execute(
            "INSERT INTO issues (id, title, status, priority) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![id, title, status, priority],
        )
        .expect("insert issue");
    }
    for (issue_id, depends_on_id, dep_type) in deps {
        conn.execute(
            "INSERT INTO dependencies (issue_id, depends_on_id, type) VALUES (?1, ?2, ?3)",
            rusqlite::params![issue_id, depends_on_id, dep_type],
        )
        .expect("insert dependency");
    }
    if wal_mode {
        // Checkpoint and close so no -wal/-shm sidecars remain on a clean copy.
        let _: (i32, i32, i32) = conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .expect("checkpoint");
    }
}

fn dir_fingerprint(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut map = BTreeMap::new();
    for entry in fs::read_dir(dir).expect("read dir") {
        let entry = entry.expect("dir entry");
        let name = entry.file_name().to_string_lossy().to_string();
        let bytes = fs::read(entry.path()).expect("read file bytes");
        let digest = Sha256::digest(&bytes).to_vec();
        map.insert(name, digest);
    }
    map
}

fn strip_generated_at(value: &mut Value) {
    if let Some(obj) = value.as_object_mut() {
        obj.remove("generated_at");
    }
}

#[test]
fn fork_reports_keep_their_payload_and_source_context_in_pretty_json_and_toon() {
    let dir = tempfile::tempdir().expect("tempdir");
    let beads = dir.path().join(".beads");
    fs::create_dir(&beads).unwrap();
    let jsonl = beads.join("issues.jsonl");
    write_jsonl(
        &jsonl,
        &[json!({"id":"T-1","title":"Task","status":"open","priority":1,"issue_type":"task"})],
    );
    let overlay = dir.path().join("synthetic.json");
    fs::write(&overlay, r#"{"hourly_rate":1,"hours_per_day":1}"#).unwrap();

    for (flag, field) in [
        ("--robot-orient", "summary"),
        ("--robot-delivery", "flow_distribution"),
        ("--robot-economics", "projections"),
    ] {
        let render = |format: &str| {
            let mut cmd = bvr_cmd(dir.path());
            cmd.args([flag, "--check-consistency", "--format", format])
                .arg("--beads-file")
                .arg(&jsonl)
                .env("BV_PRETTY_JSON", "1")
                .env("TOON_KEY_FOLDING", "off")
                .env("TOON_INDENT", "2");
            if flag == "--robot-economics" {
                cmd.arg("--economics-overlay").arg(&overlay);
            }
            String::from_utf8(cmd.assert().success().get_output().stdout.clone()).unwrap()
        };
        let pretty = render("json");
        assert!(pretty.starts_with("{\n  \""), "{flag} lost pretty JSON");
        let report: Value = serde_json::from_str(&pretty).unwrap();
        assert!(!report[field].is_null(), "{flag} lost {field}");
        assert_eq!(report["output_format"], "json");
        let selected = &report["source_provenance"]["selected"];
        assert_eq!(selected["kind"], "jsonl");
        assert_eq!(selected["issue_count"], 1);
        let hash = report["data_hash"].as_str().expect("report hash");
        assert_ne!(hash, "");
        assert_eq!(selected["data_hash"], hash);
        assert_eq!(report["store_consistency"]["status"], "jsonl_only");
        assert_eq!(report["store_consistency"]["check_complete"], true);

        let toon = render("toon");
        assert!(toon.lines().any(|line| line.starts_with(field)), "{flag}");
        for expected in [
            "output_format: toon",
            "source_provenance:",
            "store_consistency:",
            "  status: jsonl_only",
            "  check_complete: true",
            &format!("    data_hash: {hash}"),
        ] {
            assert!(toon.lines().any(|line| line == expected), "{flag}: {toon}");
        }
    }
}

fn blocker_pair(updated_at: &str) -> [Value; 2] {
    [
        json!({
            "id": "B", "title": "Blocker", "status": "open", "issue_type": "task",
            "created_at": "2026-03-12T13:00:00Z", "updated_at": updated_at
        }),
        json!({
            "id": "X", "title": "Dependent", "status": "open", "issue_type": "task", "priority": 2,
            "dependencies": [{"issue_id": "X", "depends_on_id": "B", "type": "blocks"}]
        }),
    ]
}

fn robot_json(cwd: &Path, args: &[&str], code: i32) -> Value {
    let output = bvr_cmd(cwd)
        .args(args)
        .args(["--format", "json"])
        .assert()
        .code(code);
    let stderr = &output.get_output().stderr;
    assert!(
        stderr.is_empty(),
        "{args:?}: {}",
        String::from_utf8_lossy(stderr)
    );
    serde_json::from_slice(&output.get_output().stdout).expect("one robot JSON document")
}

#[test]
fn jsonl_diagnostics_are_discoverable_in_envelope_consistency_and_diff_schemas() {
    let temp = tempfile::tempdir().unwrap();
    let full = robot_json(temp.path(), &["--robot-schema"], 0);
    let plan = robot_json(
        temp.path(),
        &["--robot-schema", "--schema-command", "plan"],
        0,
    );
    assert_eq!(plan["envelope"], full["envelope"]);
    let provenance = &full["envelope"]["properties"]["source_provenance"];
    let selected = &provenance["properties"]["selected"];
    assert_eq!(
        selected,
        &full["commands"]["robot-consistency"]["properties"]["provenance"]["properties"]["selected"]
    );
    let load = &selected["properties"]["jsonl_load"];
    assert_eq!(
        load,
        &full["commands"]["robot-diff"]["properties"]["from_jsonl_load"]
    );
    assert_eq!(load["properties"]["readiness_withheld"]["type"], "boolean");
    assert_eq!(load["properties"]["rejected_records"]["minimum"], 0);
    assert_eq!(load["properties"]["rejections"]["maxItems"], 32);
    assert_eq!(selected["properties"]["unavailable_repos"]["type"], "array");
}

#[test]
fn rejected_jsonl_blocker_never_releases_the_dependent() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let plan = |path| robot_json(root, &["--robot-plan", "--beads-file", path], 0);
    write_jsonl(
        &root.join("good.jsonl"),
        &blocker_pair("2026-03-12T13:01:00Z"),
    );
    write_jsonl(
        &root.join("bad.jsonl"),
        &blocker_pair("2026-03-12T11:41:23Z"),
    );
    let before = dir_fingerprint(root);
    let good = plan("good.jsonl");
    assert_eq!(good["source_provenance"]["selected"]["issue_count"], 2);
    assert_eq!(good["plan"]["total_actionable"], 1);
    assert_eq!(good["plan"]["tracks"][0]["items"][0]["id"], "B");
    assert_eq!(
        good["plan"]["tracks"][0]["items"][0]["unblocks"],
        json!(["X"])
    );

    let bad = plan("bad.jsonl");
    assert_eq!(
        bad["plan"]["tracks"],
        json!([]),
        "a skipped B cannot release X"
    );
    assert_eq!(bad["plan"]["total_actionable"], 0);
    assert!(bad["plan"]["summary"]["highest_impact"].is_null());
    let selected = &bad["source_provenance"]["selected"];
    assert_eq!(selected["issue_count"], 1);
    let load = &selected["jsonl_load"];
    assert_eq!(load["records"], 2);
    assert_eq!(load["rejected_records"], 1);
    assert_eq!(load["rejections"][0]["line"], 1);
    assert_eq!(load["rejections"][0]["id"], "B");
    assert_eq!(load["readiness_withheld"], true);
    let check = robot_json(
        root,
        &["--robot-consistency", "--beads-file", "bad.jsonl"],
        2,
    );
    assert_eq!(check["provenance"]["selected"]["jsonl_load"], *load);
    assert_eq!(check["status"], "incomplete");
    assert_eq!(check["check_complete"], false);
    assert_eq!(check["incomplete_reason"], "jsonl_records_rejected");
    assert_eq!(dir_fingerprint(root), before);
}

#[test]
fn jsonl_blank_lines_and_valid_updates_do_not_withhold_ready_work() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let [open, child] = blocker_pair("2026-03-12T13:01:00Z");
    let mut closed = open.clone();
    closed["status"] = json!("closed");
    fs::write(
        root.join("updates.jsonl"),
        format!("\u{feff}\r\n{open}\r\n  \t\n{child}\n{closed}"),
    )
    .unwrap();
    let plan = robot_json(root, &["--robot-plan", "--beads-file", "updates.jsonl"], 0);
    assert_eq!(plan["plan"]["total_actionable"], 1);
    assert_eq!(plan["plan"]["tracks"][0]["items"][0]["id"], "X");
    let selected = &plan["source_provenance"]["selected"];
    assert_eq!(selected["issue_count"], 2);
    let load = &selected["jsonl_load"];
    assert_eq!(load["records"], 3);
    assert_eq!(load["blank_lines"], 2);
    assert_eq!(load["duplicate_records"], 1);
    assert_eq!(load["rejected_records"], 0);
    assert_eq!(load["readiness_withheld"], false);
}

#[test]
fn jsonl_empty_and_all_rejected_inputs_cannot_recommend_work() {
    let temp = tempfile::tempdir().unwrap();
    for (name, body, rejected, blanks) in [
        ("empty", "", 0, 0),
        ("blank", "\n \t\n", 0, 2),
        ("invalid", "not JSON\n\n{}\n", 2, 1),
    ] {
        fs::write(temp.path().join(name), body).unwrap();
        let next = robot_json(temp.path(), &["--robot-next", "--beads-file", name], 0);
        assert!(next.get("id").is_none());
        assert!(next.get("claim_command").is_none());
        let selected = &next["source_provenance"]["selected"];
        assert_eq!(selected["issue_count"], 0);
        let load = &selected["jsonl_load"];
        assert_eq!(load["rejected_records"], rejected);
        assert_eq!(load["blank_lines"], blanks);
        assert_eq!(load["readiness_withheld"], rejected > 0);
    }
}

#[test]
fn jsonl_partial_load_keeps_evidence_but_no_claim_paths() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let beads = root.join(".beads");
    fs::create_dir(&beads).unwrap();
    let [invalid, child] = blocker_pair("2026-03-12T11:41:23Z");
    let grandchild = json!({
        "id":"Y", "title":"Grandchild", "status":"open", "issue_type":"task",
        "dependencies":[{"issue_id":"Y","depends_on_id":"X","type":"blocks"}]
    });
    write_jsonl(&beads.join("issues.jsonl"), &[invalid, child, grandchild]);
    let graph = robot_json(root, &["--robot-graph"], 0);
    assert_eq!(graph["nodes"], 2);
    let hash = graph["data_hash"].as_str().unwrap();
    let chain = robot_json(root, &["--robot-blocker-chain", "Y"], 0);
    assert_eq!(chain["root_blockers"][0]["id"], "X");
    assert_eq!(chain["root_blockers"][0]["actionable"], false);
    for flag in [
        "--robot-next",
        "--robot-orient",
        "--robot-triage",
        "--robot-triage-by-track",
        "--robot-triage-by-label",
        "--robot-plan",
        "--robot-priority",
        "--robot-capacity",
    ] {
        let report = robot_json(root, &[flag, "--check-consistency"], 0);
        assert_eq!(report["data_hash"], hash, "{flag}");
        let body = report.to_string();
        assert!(!body.contains("br update"), "{flag} still offers a claim");
        assert_eq!(
            report["store_consistency"]["check_complete"], false,
            "{flag}"
        );
        match flag {
            "--robot-next" => assert!(report.get("id").is_none()),
            "--robot-orient" => {
                assert!(report.get("top_pick").is_none());
                assert_eq!(report["summary"]["actionable_issues"], 0);
                assert_eq!(report["summary"]["open_issues"], 2);
            }
            "--robot-plan" => assert_eq!(report["plan"]["tracks"], json!([])),
            "--robot-priority" => assert_eq!(report["recommendations"], json!([])),
            "--robot-capacity" => assert_eq!(report["actionable_count"], 0),
            _ => {
                let triage = &report["triage"];
                assert_eq!(triage["quick_ref"]["top_picks"], json!([]));
                assert_eq!(triage["recommendations"], json!([]));
                assert_eq!(triage["quick_ref"]["actionable_count"], 0);
                assert_eq!(triage["quick_ref"]["total_open"], 2);
            }
        }
    }
}

#[test]
fn capacity_cannot_schedule_work_from_a_partial_graph() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let plan = |path| {
        robot_json(
            root,
            &["--robot-capacity", "--agents", "2", "--db", path],
            0,
        )
    };
    let independent = json!({
        "id":"C", "title":"Independent", "status":"open", "issue_type":"task",
        "estimated_minutes":60
    });
    for (name, timestamp) in [
        ("bad.jsonl", "2026-03-12T11:41:23Z"),
        ("good.jsonl", "2026-03-12T13:01:00Z"),
    ] {
        let [blocker, child] = blocker_pair(timestamp);
        write_jsonl(&root.join(name), &[blocker, child, independent.clone()]);
    }

    let clean = plan("good.jsonl");
    assert_eq!(clean["actionable"], json!(["B", "C"]));
    assert_eq!(clean["critical_path"], json!(["B", "X"]));
    assert!(clean["parallelizable_pct"].as_f64().unwrap() > 0.0);
    assert!(clean["estimated_days"].as_f64().unwrap() > 0.0);

    let partial = plan("bad.jsonl");
    assert_eq!(partial["agents"], 2);
    assert_eq!(partial["open_issue_count"], 2);
    assert_eq!(partial["actionable_count"], 0);
    for field in [
        "actionable",
        "critical_path",
        "critical_path_length",
        "parallelizable_pct",
        "parallel_minutes",
        "serial_minutes",
        "estimated_days",
        "total_days",
        "total_minutes",
    ] {
        assert!(
            partial.get(field).is_none(),
            "partial capacity leaked {field}"
        );
    }
}

#[test]
fn rejected_jsonl_record_prevents_false_match_even_when_sqlite_is_selected() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let beads = root.join(".beads");
    fs::create_dir(&beads).unwrap();
    write_sqlite(
        &beads.join("beads.db"),
        &[("X", "Dependent", "open", 2)],
        &[("X", "B", "blocks")],
        false,
    );
    let pair = blocker_pair("2026-03-12T11:41:23Z");
    let jsonl = beads.join("issues.jsonl");
    let check = |file, code| {
        robot_json(
            root,
            &[
                "--robot-consistency",
                "--beads-file",
                file,
                "--consistency-timeout-ms",
                "30000",
            ],
            code,
        )
    };
    // The surviving rows alone match the database. Validation of the extra
    // row is the only thing that distinguishes the partial read.
    write_jsonl(&jsonl, &pair[1..]);
    assert_eq!(check(".beads/beads.db", 0)["status"], "verified_match");
    // Both readers accept the largest allowed record with a CRLF terminator.
    let mut row = pair[1].to_string().into_bytes();
    row.resize(10 * 1024 * 1024, b' ');
    row.extend_from_slice(b"\r\n");
    fs::write(&jsonl, row).unwrap();
    assert_eq!(check(".beads/beads.db", 0)["status"], "verified_match");
    write_jsonl(&jsonl, &pair);
    let before = dir_fingerprint(&beads);
    for source in [".beads/beads.db", ".beads/issues.jsonl"] {
        let report = check(source, 2);
        assert_eq!(report["status"], "incomplete");
        assert_eq!(report["check_complete"], false);
        assert_eq!(report["incomplete_reason"], "jsonl_records_rejected");
        assert_eq!(dir_fingerprint(&beads), before);
    }
    for (bad, reason) in [
        ("{\"id\":\"B\"".to_string(), "jsonl_parse_error"),
        (
            "x".repeat(10 * 1024 * 1024 + 1),
            "jsonl_line_limit_exceeded",
        ),
    ] {
        fs::write(&jsonl, format!("{}\n{bad}\n", pair[1])).unwrap();
        let report = check(".beads/beads.db", 2);
        assert_eq!(report["status"], "unstable");
        assert_eq!(report["check_complete"], false);
        assert_eq!(report["incomplete_reason"], reason);
    }
}

#[test]
fn malformed_jsonl_withholds_scoped_picks_even_without_a_known_blocker_id() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let valid = json!({
        "id":"X", "title":"Dependent", "status":"open", "issue_type":"task",
        "labels":["scope"]
    });
    fs::write(root.join("mixed.jsonl"), format!("{valid}\ntruncated\n")).unwrap();
    for flags in [
        ["--robot-next", "--graph-root", "X"],
        ["--robot-next", "--label", "scope"],
        ["--robot-plan", "--label", "scope"],
        ["--robot-triage", "--label", "scope"],
        ["--robot-plan", "--save-baseline", "mixed"],
        ["--robot-plan", "--export-pages", "site"],
    ] {
        let mut args = vec!["--db", "mixed.jsonl"];
        args.extend(flags);
        let output = robot_json(root, &args, 0);
        assert!(output.get("id").is_none());
        assert!(!output.to_string().contains("br update"));
        assert!(!root.join("site").exists());
        if flags[0] == "--robot-plan" {
            assert_eq!(output["plan"]["tracks"], json!([]));
        }
        let load = &output["source_provenance"]["selected"]["jsonl_load"];
        assert_eq!(load["readiness_withheld"], true);
        assert_eq!(
            load["rejections"],
            json!([{"line":2, "reason":"malformed_record"}])
        );
    }
    // When the write itself is the requested operation it must fail before
    // creating a baseline, overwriting an export or producing a script.
    let before = dir_fingerprint(root);
    for action in [
        &["--save-baseline", "mixed"][..],
        &["--export-pages", "site"],
        &["--export-graph", "graph.json"],
        &["--emit-script"],
    ] {
        let result = bvr_cmd(root)
            .args(["--db", "mixed.jsonl"])
            .args(action)
            .assert()
            .failure();
        let out = result.get_output();
        assert!(out.stdout.is_empty(), "{action:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("readiness withheld"));
        assert_eq!(dir_fingerprint(root), before);
    }
    let output = bvr_cmd(root)
        .args([
            "--robot-triage",
            "--brief",
            "--db",
            "mixed.jsonl",
            "--format",
            "toon",
        ])
        .env("TOON_KEY_FOLDING", "off")
        .assert()
        .success();
    let toon = std::str::from_utf8(&output.get_output().stdout).unwrap();
    assert!(toon.contains("readiness_withheld: true"), "{toon}");
    assert!(!toon.contains("br update"), "{toon}");
    assert!(!toon.contains("truncated"), "{toon}");
}

// Neither a pending WAL transaction nor an exclusive database lock may
// be mistaken for an idle checkpoint. POSIX locks are process-wide.
#[cfg(unix)]
fn assert_writer_busy(cwd: &Path) {
    let output = bvr_cmd(cwd)
        .args(["--robot-consistency", "--consistency-timeout-ms", "200"])
        .assert()
        .code(2)
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(report["status"], "unavailable");
    assert_eq!(report["incomplete_reason"], "sqlite_locked_or_busy");
    assert_eq!(report["check_complete"], false);
}

#[cfg(unix)]
#[test]
fn empty_wal_does_not_hide_a_pending_nonexclusive_write() {
    let dir = tempfile::tempdir().unwrap();
    let beads = dir.path().join(".beads");
    fs::create_dir(&beads).unwrap();
    let db = beads.join("beads.db");
    write_jsonl(
        &beads.join("issues.jsonl"),
        &[json!({"id":"W-1","title":"Ready","status":"open","priority":1,"issue_type":"task"})],
    );
    write_sqlite(&db, &[("W-1", "Ready", "open", 1)], &[], true);
    let writer = rusqlite::Connection::open(&db).unwrap();
    writer
        .execute_batch("BEGIN IMMEDIATE; UPDATE issues SET priority = 2;")
        .unwrap();
    assert_eq!(fs::metadata(beads.join("beads.db-wal")).unwrap().len(), 0);
    assert!(beads.join("beads.db-shm").is_file());
    assert_writer_busy(dir.path());
    writer.execute_batch("ROLLBACK").unwrap();
    let output = bvr_cmd(dir.path())
        .arg("--robot-consistency")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(report["status"], "verified_match");
    assert_eq!(report["check_complete"], true);
}

// br can leave a checkpointed database with a WAL header but no frames.
// The first Unix reader then reinitializes the existing shared-memory index.
#[cfg(unix)]
#[test]
fn idle_wal_reader_preserves_cold_and_warm_indexes_and_detects_writes() {
    if discovery_fixture::has_source_override() {
        return discovery_fixture::run_with_default_sources();
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let beads = dir.path().join(".beads");
    fs::create_dir(&beads).expect("create .beads");
    let db = beads.join("beads.db");
    let wal = beads.join("beads.db-wal");
    let shm = beads.join("beads.db-shm");
    write_jsonl(
        &beads.join("issues.jsonl"),
        &[json!({"id":"W-1","title":"Ready","status":"open","priority":1,"issue_type":"task"})],
    );
    write_sqlite(&db, &[("W-1", "Initial", "open", 1)], &[], true);
    let writer = rusqlite::Connection::open(&db).expect("open writer");
    writer
        .execute("UPDATE issues SET title = 'Ready'", [])
        .expect("commit");
    let wal_bytes = fs::read(&wal).expect("read real WAL");
    assert!(wal_bytes.len() > 32);
    writer
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .expect("checkpoint the committed row");
    let cold_index = fs::read(&shm).expect("read checkpointed index");
    drop(writer);
    fs::write(&wal, &wal_bytes[..32]).expect("leave header only");
    fs::write(&shm, &cold_index).expect("restore the checkpointed index");
    let ctx = resolve_store_context_for_beads_dir(&beads).expect("resolve");
    let limits = ConsistencyCheckLimits::default();
    let cold = dir_fingerprint(&beads);
    let first = check_store_consistency_with_hook(&ctx, limits, || {});
    assert_eq!(first.status, ConsistencyStatus::VerifiedMatch, "{first:?}");
    assert!(first.check_complete);
    assert_eq!(dir_fingerprint(&beads), cold);

    // Let SQLite initialize the index as a separate reader would.
    let reader =
        rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("open reader");
    let title: String = reader
        .query_row("SELECT title FROM issues", [], |row| row.get(0))
        .expect("warm the index");
    assert_eq!(title, "Ready");
    drop(reader);
    assert_eq!(fs::metadata(&wal).unwrap().len(), 32);
    assert_eq!(fs::metadata(&shm).unwrap().len(), 32_768);
    fs::File::open(&shm)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(10))
        .expect("force a distinguishable timestamp without a sleep");

    let modified = fs::metadata(&shm).unwrap().modified().unwrap();
    let before = dir_fingerprint(&beads);
    for _ in 0..2 {
        let report = check_store_consistency_with_hook(&ctx, limits, || {});
        assert_eq!(
            report.status,
            ConsistencyStatus::VerifiedMatch,
            "{report:?}"
        );
        assert!(report.check_complete);
        assert_eq!(report.sqlite_issue_count, Some(1));
        assert_eq!(fs::metadata(&shm).unwrap().modified().unwrap(), modified);
        assert_eq!(dir_fingerprint(&beads), before);
    }

    // Even a timestamp change after the reader acquired its snapshot must
    // invalidate this check. Do not ignore SHM wholesale or skip WAL checks.
    for path in [&shm, &wal, &db] {
        let report = check_store_consistency_with_hook(&ctx, limits, || {
            fs::File::open(path)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(20))
                .expect("touch after reads");
        });
        assert_eq!(report.status, ConsistencyStatus::Unstable, "{path:?}");
        assert!(!report.check_complete);
        assert_eq!(
            report.incomplete_reason.as_deref(),
            Some("sqlite_changed_during_check")
        );
    }

    // A header-only WAL can also coexist with an exclusive writer.
    let writer = rusqlite::Connection::open(&db).unwrap();
    writer
        .execute_batch("PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE;")
        .unwrap();
    writer
        .execute("UPDATE issues SET priority = 2", [])
        .unwrap();
    assert_eq!(fs::metadata(&wal).unwrap().len(), 32);
    assert_writer_busy(dir.path());
    drop(writer);
}

// ============================================================================
// Acceptance test 1:
// Identical stores, missing issue on either side, and equal-count status or
// dependency conflicts across robot, TUI, and export surfaces.
// ============================================================================

#[test]
fn acceptance_1_identical_missing_and_equal_count_conflicts_across_all_surfaces() {
    // 1A: Identical stores -> verified_match, deterministic provenance, JSONL precedence.
    {
        let dir = tempfile::tempdir().expect("tempdir");
        let beads = dir.path().join(".beads");
        fs::create_dir_all(&beads).expect("create .beads");
        write_jsonl(
            &beads.join("issues.jsonl"),
            &[
                json!({"id":"T-1","title":"Root task","status":"open","priority":1,"issue_type":"task"}),
                json!({"id":"T-2","title":"Dependent task","status":"open","priority":2,"issue_type":"task","dependencies":[{"issue_id":"T-2","depends_on_id":"T-1","type":"blocks"}]}),
            ],
        );
        write_sqlite(
            &beads.join("beads.db"),
            &[
                ("T-1", "Root task", "open", 1),
                ("T-2", "Dependent task", "open", 2),
            ],
            &[("T-2", "T-1", "blocks")],
            false,
        );

        let out1 = bvr_cmd(dir.path())
            .args(["--robot-consistency"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let out2 = bvr_cmd(dir.path())
            .args(["--robot-consistency"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();

        let mut v1: Value = serde_json::from_slice(&out1).expect("json 1");
        let mut v2: Value = serde_json::from_slice(&out2).expect("json 2");
        assert_eq!(v1["status"], "verified_match");
        assert_eq!(v1["check_complete"], true);
        assert_eq!(v1["divergent"], false);
        assert_eq!(v1["read_only"], true);
        assert_eq!(v1["provenance"]["selected"]["kind"], "jsonl");
        assert_eq!(v1["provenance"]["selection_reason"], "jsonl_preferred");
        assert_eq!(v1["provenance"]["peer"]["kind"], "sqlite");
        assert_eq!(v1["jsonl_issue_count"], 2);
        assert_eq!(v1["sqlite_issue_count"], 2);

        strip_generated_at(&mut v1);
        strip_generated_at(&mut v2);
        assert_eq!(
            v1, v2,
            "identical store provenance and consistency report must be deterministic"
        );
    }

    // 1B: Missing issue on JSONL side (present only in SQLite).
    {
        let dir = tempfile::tempdir().expect("tempdir");
        let beads = dir.path().join(".beads");
        fs::create_dir_all(&beads).expect("create .beads");
        write_jsonl(
            &beads.join("issues.jsonl"),
            &[
                json!({"id":"SHARED-1","title":"Shared","status":"open","priority":1,"issue_type":"task"}),
            ],
        );
        write_sqlite(
            &beads.join("beads.db"),
            &[
                ("SHARED-1", "Shared", "open", 1),
                ("SQLITE-ONLY", "Only in db", "open", 2),
            ],
            &[],
            false,
        );

        let out = bvr_cmd(dir.path())
            .args(["--robot-consistency"])
            .assert()
            .code(2)
            .get_output()
            .stdout
            .clone();
        let report: Value = serde_json::from_slice(&out).expect("json");
        assert_eq!(report["status"], "divergent");
        assert_eq!(report["check_complete"], true);
        assert_eq!(report["divergent"], true);
        assert_eq!(report["only_in_jsonl"], json!([]));
        assert_eq!(report["only_in_sqlite"], json!(["SQLITE-ONLY"]));
        assert_eq!(report["only_in_sqlite_count"], 1);
        let hints = report["remediation_hints"].as_array().expect("hints");
        assert!(!hints.is_empty(), "expected non-empty remediation hints");
    }

    // 1C: Missing issue on SQLite side (present only in JSONL) — preserves JSONL precedence.
    {
        let dir = tempfile::tempdir().expect("tempdir");
        let beads = dir.path().join(".beads");
        fs::create_dir_all(&beads).expect("create .beads");
        write_jsonl(
            &beads.join("issues.jsonl"),
            &[
                json!({"id":"SHARED-1","title":"Shared","status":"open","priority":2,"issue_type":"task"}),
                json!({"id":"JSONL-ONLY","title":"Only in jsonl","status":"open","priority":0,"issue_type":"bug"}),
            ],
        );
        write_sqlite(
            &beads.join("beads.db"),
            &[("SHARED-1", "Shared", "open", 2)],
            &[],
            false,
        );

        // --robot-triage --check-consistency still exits 0, triages JSONL-ONLY (JSONL precedence),
        // and surfaces store_consistency inline!
        let triage_out = bvr_cmd(dir.path())
            .args(["--robot-triage", "--check-consistency"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let triage: Value = serde_json::from_slice(&triage_out).expect("triage json");
        assert_eq!(triage["source_provenance"]["selected"]["kind"], "jsonl");
        let rec_ids: Vec<&str> = triage["triage"]["recommendations"]
            .as_array()
            .expect("recs")
            .iter()
            .filter_map(|r| r["id"].as_str())
            .collect();
        assert!(
            rec_ids.contains(&"JSONL-ONLY"),
            "JSONL precedence must keep JSONL-ONLY in triage recommendations: {rec_ids:?}"
        );
        assert_eq!(triage["store_consistency"]["status"], "divergent");
        assert_eq!(triage["store_consistency"]["check_complete"], true);
        assert_eq!(
            triage["store_consistency"]["only_in_jsonl"],
            json!(["JSONL-ONLY"])
        );
    }

    // 1D: Equal-count stores with status conflict AND dependency conflict across Robot, Export, and TUI.
    {
        let dir = tempfile::tempdir().expect("tempdir");
        let beads = dir.path().join(".beads");
        fs::create_dir_all(&beads).expect("create .beads");
        write_jsonl(
            &beads.join("issues.jsonl"),
            &[
                json!({"id":"EQ-1","title":"Close race item","status":"open","priority":1,"issue_type":"task"}),
                json!({"id":"EQ-2","title":"Dep drift item","status":"open","priority":2,"issue_type":"task","dependencies":[{"issue_id":"EQ-2","depends_on_id":"EQ-1","type":"blocks"}]}),
                json!({"id":"EQ-3","title":"Clean item","status":"open","priority":3,"issue_type":"task"}),
            ],
        );
        write_sqlite(
            &beads.join("beads.db"),
            &[
                ("EQ-1", "Close race item", "closed", 1),
                ("EQ-2", "Dep drift item", "open", 2),
                ("EQ-3", "Clean item", "open", 3),
            ],
            &[],
            false,
        );

        // Robot JSON
        let out = bvr_cmd(dir.path())
            .args(["--robot-consistency"])
            .assert()
            .code(2)
            .get_output()
            .stdout
            .clone();
        let report: Value = serde_json::from_slice(&out).expect("consistency json");
        assert_eq!(report["status"], "divergent");
        assert_eq!(report["check_complete"], true);
        assert_eq!(report["jsonl_issue_count"], 3);
        assert_eq!(report["sqlite_issue_count"], 3);
        assert_eq!(report["only_in_jsonl_count"], 0);
        assert_eq!(report["only_in_sqlite_count"], 0);
        assert_eq!(report["status_conflict_count"], 1);
        assert_eq!(
            report["status_conflicts"][0],
            json!({"id":"EQ-1","jsonl_status":"open","sqlite_status":"closed"})
        );
        assert_eq!(report["dependency_conflict_count"], 1);
        assert_eq!(report["dependency_conflicts"][0]["id"], "EQ-2");
        assert_eq!(
            report["dependency_conflicts"][0]["only_in_jsonl"],
            json!(["blocks:EQ-1"])
        );

        // Robot TOON
        let toon_out = bvr_cmd(dir.path())
            .args(["--robot-consistency", "--format", "toon"])
            .assert()
            .code(2)
            .get_output()
            .stdout
            .clone();
        let toon_text = String::from_utf8(toon_out).expect("toon utf8");
        assert!(toon_text.contains("divergent"), "toon output: {toon_text}");
        assert!(toon_text.contains("EQ-1"), "toon output: {toon_text}");

        // Markdown export (--export-md --check-consistency)
        let md_path = dir.path().join("export.md");
        bvr_cmd(dir.path())
            .args(["--export-md"])
            .arg(&md_path)
            .args(["--check-consistency", "--no-hooks"])
            .assert()
            .success();
        let md_text = fs::read_to_string(&md_path).expect("read export.md");
        assert!(md_text.contains("## Source Provenance"), "{md_text}");
        assert!(md_text.contains("### Store Consistency"), "{md_text}");
        assert!(md_text.contains("divergent"), "{md_text}");
        assert!(md_text.contains("Status Conflict `EQ-1`"), "{md_text}");
        assert!(md_text.contains("Dependency Conflict `EQ-2`"), "{md_text}");

        // JSON export (--export --export-format json --check-consistency)
        let json_export_path = dir.path().join("export.json");
        bvr_cmd(dir.path())
            .args(["--export"])
            .arg(&json_export_path)
            .args([
                "--export-format",
                "json",
                "--check-consistency",
                "--no-hooks",
            ])
            .assert()
            .success();
        let json_export: Value =
            serde_json::from_str(&fs::read_to_string(&json_export_path).expect("read export.json"))
                .expect("parse export.json");
        assert_eq!(
            json_export["source_provenance"]["selected"]["kind"],
            "jsonl"
        );
        assert_eq!(json_export["store_consistency"]["status"], "divergent");
        assert_eq!(json_export["store_consistency"]["status_conflict_count"], 1);
        assert_eq!(
            json_export["store_consistency"]["dependency_conflict_count"],
            1
        );

        // Pages export (--export-pages --check-consistency)
        let pages_dir = dir.path().join("pages-out");
        bvr_cmd(dir.path())
            .args(["--export-pages"])
            .arg(&pages_dir)
            .args([
                "--pages-include-history=false",
                "--check-consistency",
                "--no-hooks",
            ])
            .assert()
            .success();
        let meta: Value = serde_json::from_str(
            &fs::read_to_string(pages_dir.join("data/meta.json")).expect("meta.json"),
        )
        .expect("parse meta.json");
        assert_eq!(meta["source_provenance"]["selected"]["kind"], "jsonl");
        assert_eq!(meta["store_consistency"]["status"], "divergent");
        assert_eq!(meta["store_consistency"]["check_complete"], true);

        let summary: Value = serde_json::from_str(
            &fs::read_to_string(pages_dir.join("data/export_summary.json"))
                .expect("export_summary.json"),
        )
        .expect("parse export_summary.json");
        assert_eq!(summary["store_consistency"]["status"], "divergent");

        let bundle_readme =
            fs::read_to_string(pages_dir.join("README.md")).expect("bundle README.md");
        assert!(bundle_readme.contains("## Source Provenance"));
        assert!(bundle_readme.contains("### Store Consistency"));

        // TUI surface (--debug-render main --check-consistency)
        let tui_out = bvr_cmd(dir.path())
            .args([
                "--debug-render",
                "main",
                "--debug-width",
                "180",
                "--debug-height",
                "20",
                "--check-consistency",
            ])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let tui_text = String::from_utf8(tui_out).expect("tui utf8");
        assert!(
            tui_text.contains("src=jsonl"),
            "TUI header must show selected source provenance:\n{tui_text}"
        );
        assert!(
            tui_text.contains("store=DRIFT(2)"),
            "TUI header must show drift count:\n{tui_text}"
        );
        assert!(
            tui_text.contains("Store drift"),
            "TUI status line must surface actionable drift diagnostic:\n{tui_text}"
        );
    }
}

// ============================================================================
// Acceptance test 2:
// Open writer lock, hot journal, concurrent JSONL/SQLite mutation during
// comparison, and strict time/memory/issue bounding.
// ============================================================================

#[test]
fn acceptance_2_open_writer_concurrent_mutation_and_bounded_limits() {
    if discovery_fixture::has_source_override() {
        return discovery_fixture::run_with_default_sources();
    }
    // 2A: Active writer holding BEGIN EXCLUSIVE on rollback-mode SQLite DB.
    {
        let dir = tempfile::tempdir().expect("tempdir");
        let beads = dir.path().join(".beads");
        fs::create_dir_all(&beads).expect("create .beads");
        let jsonl = beads.join("issues.jsonl");
        let db = beads.join("beads.db");
        write_jsonl(
            &jsonl,
            &[
                json!({"id":"L-1","title":"Lock test","status":"open","priority":1,"issue_type":"task"}),
            ],
        );
        write_sqlite(&db, &[("L-1", "Lock test", "open", 1)], &[], false);

        let writer = rusqlite::Connection::open(&db).expect("open writer");
        writer
            .execute_batch("BEGIN EXCLUSIVE;")
            .expect("begin exclusive");
        writer
            .execute("UPDATE issues SET status = 'closed' WHERE id = 'L-1'", [])
            .expect("uncommitted update");

        let started = Instant::now();
        let out = bvr_cmd(dir.path())
            .args(["--robot-consistency", "--consistency-timeout-ms", "200"])
            .assert()
            .code(2)
            .get_output()
            .stdout
            .clone();
        let elapsed = started.elapsed();
        drop(writer);

        assert!(
            elapsed < Duration::from_secs(5),
            "bounded consistency check must not stall on held writer lock (took {elapsed:?})"
        );
        let report: Value = serde_json::from_slice(&out).expect("json");
        assert_ne!(report["status"], "verified_match");
        assert!(
            report["status"] == "unavailable" || report["status"] == "unstable",
            "expected unavailable/unstable, got: {report}"
        );
        assert_eq!(report["check_complete"], false);
        assert!(
            report["incomplete_reason"]
                .as_str()
                .is_some_and(|r| r == "sqlite_locked_or_busy" || r == "sqlite_hot_journal_present"),
            "unexpected incomplete_reason: {report}"
        );
    }

    // 2B: Active writer holding PRAGMA locking_mode = EXCLUSIVE on WAL-mode SQLite DB.
    {
        let dir = tempfile::tempdir().expect("tempdir");
        let beads = dir.path().join(".beads");
        fs::create_dir_all(&beads).expect("create .beads");
        let jsonl = beads.join("issues.jsonl");
        let db = beads.join("beads.db");
        write_jsonl(
            &jsonl,
            &[
                json!({"id":"W-1","title":"WAL lock test","status":"open","priority":1,"issue_type":"task"}),
            ],
        );
        write_sqlite(&db, &[("W-1", "WAL lock test", "open", 1)], &[], true);

        let writer = rusqlite::Connection::open(&db).expect("open wal writer");
        writer
            .execute_batch("PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE;")
            .expect("wal exclusive");
        writer
            .execute(
                "INSERT INTO issues (id, title, status, priority) VALUES ('W-2', 'In flight', 'open', 1)",
                [],
            )
            .expect("wal write");

        let started = Instant::now();
        let out = bvr_cmd(dir.path())
            .args(["--robot-consistency", "--consistency-timeout-ms", "200"])
            .assert()
            .code(2)
            .get_output()
            .stdout
            .clone();
        let elapsed = started.elapsed();
        drop(writer);

        assert!(
            elapsed < Duration::from_secs(5),
            "bounded WAL check took too long: {elapsed:?}"
        );
        let report: Value = serde_json::from_slice(&out).expect("json");
        assert_eq!(report["status"], "unavailable");
        assert_eq!(report["check_complete"], false);
        assert_eq!(report["incomplete_reason"], "sqlite_locked_or_busy");
    }

    // 2C: Concurrent JSONL rewrite during comparison -> unstable, check_complete=false (never verified_match).
    {
        let dir = tempfile::tempdir().expect("tempdir");
        let beads = dir.path().join(".beads");
        fs::create_dir_all(&beads).expect("create .beads");
        let jsonl = beads.join("issues.jsonl");
        let db = beads.join("beads.db");
        write_jsonl(
            &jsonl,
            &[
                json!({"id":"R-1","title":"Race item","status":"open","priority":1,"issue_type":"task"}),
            ],
        );
        write_sqlite(&db, &[("R-1", "Race item", "open", 1)], &[], false);

        let ctx = resolve_store_context_for_beads_dir(&beads).expect("resolve");
        let report = check_store_consistency_with_hook(
            &ctx,
            ConsistencyCheckLimits::default(),
            || {
                // Mutate JSONL while comparison is in flight (same byte length, same timestamp second).
                write_jsonl(
                    &jsonl,
                    &[
                        json!({"id":"R-1","title":"Race iteX","status":"open","priority":1,"issue_type":"task"}),
                    ],
                );
            },
        );
        assert_eq!(report.status, ConsistencyStatus::Unstable);
        assert!(!report.check_complete);
        assert_eq!(
            report.incomplete_reason.as_deref(),
            Some("jsonl_changed_during_check")
        );
    }

    // 2D: Bounded issue count limit prevents unbounded memory allocation.
    {
        let dir = tempfile::tempdir().expect("tempdir");
        let beads = dir.path().join(".beads");
        fs::create_dir_all(&beads).expect("create .beads");
        let issues: Vec<Value> = (1..=6)
            .map(|i| json!({"id":format!("B-{i}"),"title":format!("Bounded {i}"),"status":"open","priority":2,"issue_type":"task"}))
            .collect();
        write_jsonl(&beads.join("issues.jsonl"), &issues);
        let rows: Vec<(String, String, &'static str, i32)> = (1..=6)
            .map(|i| (format!("B-{i}"), format!("Bounded {i}"), "open", 2))
            .collect();
        let row_refs: Vec<(&str, &str, &str, i32)> = rows
            .iter()
            .map(|(id, title, status, prio)| (id.as_str(), title.as_str(), *status, *prio))
            .collect();
        write_sqlite(&beads.join("beads.db"), &row_refs, &[], false);

        let out = bvr_cmd(dir.path())
            .args(["--robot-consistency", "--consistency-max-issues", "2"])
            .assert()
            .code(2)
            .get_output()
            .stdout
            .clone();
        let report: Value = serde_json::from_slice(&out).expect("json");
        assert_eq!(report["status"], "incomplete");
        assert_eq!(report["check_complete"], false);
        assert_eq!(report["bounds"]["max_issues"], 2);
        assert_eq!(report["bounds"]["truncated"], true);
        assert_eq!(report["incomplete_reason"], "issue_limit_exceeded");

        // Orphaned consistency bound flag without --check-consistency / --robot-consistency exits 2.
        bvr_cmd(dir.path())
            .args(["--robot-triage", "--consistency-max-issues", "2"])
            .assert()
            .code(2);
    }
}

// ============================================================================
// Acceptance test 3:
// Read-only operation on copies (including WAL copy & chmod 0555/0444),
// JSONL-only workspace, healthy graph/exit/schema preservation, and
// intentionally stale snapshot detection.
// ============================================================================

#[test]
fn acceptance_3_readonly_copies_jsonl_only_healthy_compatibility_and_stale_snapshot() {
    // 3A: Strict read-only proof on BOTH rollback-mode and clean WAL-mode copies.
    for wal_mode in [false, true] {
        let dir = tempfile::tempdir().expect("tempdir");
        let beads = dir.path().join(".beads");
        fs::create_dir_all(&beads).expect("create .beads");
        write_jsonl(
            &beads.join("issues.jsonl"),
            &[
                json!({"id":"RO-1","title":"First","status":"open","priority":1,"issue_type":"task"}),
                json!({"id":"RO-2","title":"Second","status":"open","priority":2,"issue_type":"task","dependencies":[{"issue_id":"RO-2","depends_on_id":"RO-1","type":"blocks"}]}),
            ],
        );
        write_sqlite(
            &beads.join("beads.db"),
            &[("RO-1", "First", "open", 1), ("RO-2", "Second", "open", 2)],
            &[("RO-2", "RO-1", "blocks")],
            wal_mode,
        );

        let before = dir_fingerprint(&beads);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for entry in fs::read_dir(&beads).expect("read .beads") {
                let path = entry.expect("entry").path();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o444))
                    .expect("chmod 0444 file");
            }
            fs::set_permissions(&beads, fs::Permissions::from_mode(0o555))
                .expect("chmod 0555 .beads");
        }

        // Robot consistency, robot triage + check, markdown export + check, TUI debug render + check
        let cons_out = bvr_cmd(dir.path())
            .args(["--robot-consistency"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let cons: Value = serde_json::from_slice(&cons_out).expect("consistency json");
        assert_eq!(cons["status"], "verified_match", "wal_mode={wal_mode}");
        assert_eq!(cons["check_complete"], true);
        assert_eq!(cons["read_only"], true);

        let triage_plain: Value = serde_json::from_slice(
            &bvr_cmd(dir.path())
                .args(["--robot-triage"])
                .assert()
                .success()
                .get_output()
                .stdout,
        )
        .expect("triage plain");
        let triage_checked: Value = serde_json::from_slice(
            &bvr_cmd(dir.path())
                .args(["--robot-triage", "--check-consistency"])
                .assert()
                .success()
                .get_output()
                .stdout,
        )
        .expect("triage checked");
        assert_eq!(
            triage_plain["triage"]["recommendations"], triage_checked["triage"]["recommendations"],
            "graph ordering must be identical with and without --check-consistency"
        );
        assert_eq!(
            triage_checked["store_consistency"]["status"],
            "verified_match"
        );

        let plan_plain: Value = serde_json::from_slice(
            &bvr_cmd(dir.path())
                .args(["--robot-plan"])
                .assert()
                .success()
                .get_output()
                .stdout,
        )
        .expect("plan plain");
        let plan_checked: Value = serde_json::from_slice(
            &bvr_cmd(dir.path())
                .args(["--robot-plan", "--check-consistency"])
                .assert()
                .success()
                .get_output()
                .stdout,
        )
        .expect("plan checked");
        assert_eq!(plan_plain["plan"], plan_checked["plan"]);

        let md_path = dir.path().join("ro-export.md");
        bvr_cmd(dir.path())
            .args(["--export-md"])
            .arg(&md_path)
            .args(["--check-consistency", "--no-hooks"])
            .assert()
            .success();

        let tui_out = bvr_cmd(dir.path())
            .args([
                "--debug-render",
                "main",
                "--debug-width",
                "160",
                "--debug-height",
                "16",
                "--check-consistency",
            ])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let tui_text = String::from_utf8(tui_out).expect("tui utf8");
        assert!(tui_text.contains("store=ok"), "{tui_text}");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&beads, fs::Permissions::from_mode(0o755))
                .expect("restore dir perms");
            for entry in fs::read_dir(&beads).expect("read .beads") {
                let path = entry.expect("entry").path();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o644))
                    .expect("restore file perms");
            }
        }

        let after = dir_fingerprint(&beads);
        assert_eq!(
            before, after,
            "read-only copy (wal_mode={wal_mode}) must have zero file creations or byte mutations"
        );
    }

    // 3B: JSONL-only workspace -> jsonl_only, check_complete=true, exit 0, machine schemas valid.
    {
        let dir = tempfile::tempdir().expect("tempdir");
        let beads = dir.path().join(".beads");
        fs::create_dir_all(&beads).expect("create .beads");
        write_jsonl(
            &beads.join("issues.jsonl"),
            &[
                json!({"id":"JO-1","title":"JSONL only","status":"open","priority":1,"issue_type":"task"}),
            ],
        );

        let before = dir_fingerprint(&beads);
        let out = bvr_cmd(dir.path())
            .args(["--robot-consistency"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let report: Value = serde_json::from_slice(&out).expect("json");
        assert_eq!(report["status"], "jsonl_only");
        assert_eq!(report["check_complete"], true);
        assert_eq!(report["divergent"], false);
        assert_eq!(report["provenance"]["selected"]["kind"], "jsonl");
        assert!(report["provenance"].get("peer").is_none());
        assert_eq!(before, dir_fingerprint(&beads));

        // Schema & capabilities advertise robot-consistency cleanly.
        let schema_out: Value = serde_json::from_slice(
            &bvr_cmd(dir.path())
                .args(["--robot-schema", "--schema-command", "robot-consistency"])
                .assert()
                .success()
                .get_output()
                .stdout,
        )
        .expect("schema json");
        assert_eq!(schema_out["command"], "robot-consistency");
        assert!(
            schema_out["schema"]["properties"]
                .get("check_complete")
                .is_some()
        );
        assert!(
            schema_out["schema"]["properties"]
                .get("provenance")
                .is_some()
        );

        let caps_out: Value = serde_json::from_slice(
            &bvr_cmd(dir.path())
                .args(["--robot-capabilities"])
                .assert()
                .success()
                .get_output()
                .stdout,
        )
        .expect("caps json");
        assert!(
            caps_out["commands"]
                .as_array()
                .expect("commands")
                .iter()
                .any(|c| c["name"] == "robot-consistency")
        );
    }

    // 3C: Intentionally stale JSONL snapshot after SQLite closes an issue.
    {
        let dir = tempfile::tempdir().expect("tempdir");
        let beads = dir.path().join(".beads");
        fs::create_dir_all(&beads).expect("create .beads");
        fs::write(
            beads.join("metadata.json"),
            r#"{"database":"beads.db","jsonl_export":"issues.jsonl"}"#,
        )
        .expect("write metadata");
        write_jsonl(
            &beads.join("issues.jsonl"),
            &[
                json!({"id":"STALE-1","title":"Already closed in DB","status":"open","priority":0,"issue_type":"task"}),
            ],
        );
        // Sleep briefly or write DB second so DB is at least as new as JSONL.
        write_sqlite(
            &beads.join("beads.db"),
            &[("STALE-1", "Already closed in DB", "closed", 0)],
            &[],
            false,
        );

        // Pinning JSONL explicitly via BV_DATA_SOURCE=jsonl reads the stale snapshot
        // (preserving JSONL precedence) while flagging the closed conflict in SQLite.
        let pinned_out: Value = serde_json::from_slice(
            &bvr_cmd(dir.path())
                .env("BV_DATA_SOURCE", "jsonl")
                .args(["--robot-triage", "--check-consistency"])
                .assert()
                .success()
                .get_output()
                .stdout,
        )
        .expect("pinned json");
        assert_eq!(pinned_out["source_provenance"]["selected"]["kind"], "jsonl");
        assert_eq!(
            pinned_out["source_provenance"]["selection_reason"],
            "env_jsonl_override"
        );
        assert_eq!(pinned_out["store_consistency"]["status"], "divergent");
        assert_eq!(
            pinned_out["store_consistency"]["status_conflicts"],
            json!([{"id":"STALE-1","jsonl_status":"open","sqlite_status":"closed"}])
        );

        // Auto mode selects the newer SQLite store and STILL reports the stale JSONL peer.
        let auto_out: Value = serde_json::from_slice(
            &bvr_cmd(dir.path())
                .args(["--robot-consistency"])
                .assert()
                .code(2)
                .get_output()
                .stdout,
        )
        .expect("auto consistency json");
        assert_eq!(auto_out["status"], "divergent");
        assert_eq!(auto_out["check_complete"], true);
        assert_eq!(auto_out["provenance"]["selected"]["kind"], "sqlite");
        assert_eq!(auto_out["provenance"]["peer"]["kind"], "jsonl");
        assert_eq!(
            auto_out["status_conflicts"],
            json!([{"id":"STALE-1","jsonl_status":"open","sqlite_status":"closed"}])
        );
    }
}
