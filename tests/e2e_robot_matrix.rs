//! End-to-end robot command matrix tests.
//!
//! Runs every robot command against test fixtures and validates:
//! - Exit code is 0
//! - Output is valid JSON
//! - Envelope fields are present (`generated_at`, `data_hash`)
//! - Command-specific payload fields exist
//!
//! Generates per-scenario diagnostics on failure.

mod support;
mod test_utils;

use serde_json::Value;
use serde_json::json;
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::path::PathBuf;
use std::process::Output;
use support::bvr;
use test_utils::{JsonType, assert_valid_envelope, validate_fields, validate_type_at};
use toon::toon_to_json;

const FIXTURE: &str = "tests/testdata/minimal.jsonl";
const COMPLEX_FIXTURE: &str = "tests/testdata/synthetic_complex.jsonl";
const E2E_ARTIFACT_DIR_ENV: &str = "BVR_E2E_ARTIFACT_DIR";

fn sanitize_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "scenario".to_string()
    } else {
        trimmed.to_string()
    }
}

fn shell_quote(token: &str) -> String {
    if token.is_empty() {
        return "''".to_string();
    }
    if token
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '/' | ':' | '='))
    {
        token.to_string()
    } else {
        format!("'{}'", token.replace('\'', "'\"'\"'"))
    }
}

fn args_fingerprint(args: &[String], fixture: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    args.hash(&mut hasher);
    fixture.hash(&mut hasher);
    hasher.finish()
}

fn replay_input(bundle: &Path, source: &str, name: &str) -> String {
    if let Err(error) = fs::copy(source, bundle.join(name)) {
        eprintln!("warning: could not snapshot {source}: {error}");
        let absolute = std::path::absolute(source).unwrap_or_else(|_| PathBuf::from(source));
        return shell_quote(&absolute.to_string_lossy());
    }
    format!(r#""$bundle"/{}"#, shell_quote(name))
}

fn write_artifact_bundle(
    root: &Path,
    scenario: &str,
    args: &[String],
    fixture: &str,
    output: &Output,
) {
    let scenario = sanitize_component(scenario);
    let fingerprint = args_fingerprint(args, fixture);
    let prefix = format!("{scenario}-{fingerprint:016x}-");
    let bundle_dir = match fs::create_dir_all(root)
        .and_then(|()| tempfile::Builder::new().prefix(&prefix).tempdir_in(root))
    {
        Ok(directory) => directory.keep(),
        Err(error) => {
            eprintln!(
                "warning: could not create bundle under {}: {error}",
                root.display()
            );
            return;
        }
    };

    let args_rendered = args
        .iter()
        .map(|arg| shell_quote(arg))
        .collect::<Vec<String>>()
        .join(" ");
    let binary = std::env::var("CARGO_BIN_EXE_bvr").unwrap_or_else(|_| "target/debug/bvr".into());
    let binary_path = std::path::absolute(&binary).unwrap_or_else(|_| PathBuf::from(binary));
    let fixture_snapshot_name = Path::new(fixture)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| name.ends_with(".jsonl") && *name != "diff_since.jsonl")
        .unwrap_or("fixture.jsonl");
    let replay_fixture = replay_input(&bundle_dir, fixture, fixture_snapshot_name);
    let replay_args = args
        .iter()
        .enumerate()
        .map(|(index, arg)| {
            if index > 0 && args[index - 1] == "--diff-since" && Path::new(arg).is_file() {
                replay_input(&bundle_dir, arg, "diff_since.jsonl")
            } else if let Some(path) = arg.strip_prefix("--diff-since=")
                && Path::new(path).is_file()
            {
                let input = replay_input(&bundle_dir, path, "diff_since.jsonl");
                format!("--diff-since={input}")
            } else {
                shell_quote(arg)
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let replay = format!(
        r#"#!/usr/bin/env bash
set -euo pipefail
unset BEADS_DB BEADS_DIR BD_DB BV_DATA_SOURCE BVR_ECONOMICS_OVERLAY
unset BV_OUTPUT_FORMAT BV_PRETTY_JSON TOON_DEFAULT_FORMAT TOON_STATS TOON_INDENT TOON_KEY_FOLDING
bundle="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)"
default_bvr={}
BVR_BIN="${{BVR_BIN:-$default_bvr}}"
"$BVR_BIN" {replay_args} --beads-file {replay_fixture}
"#,
        shell_quote(&binary_path.to_string_lossy()),
    );
    let meta = json!({
        "scenario": scenario,
        "fixture": fixture,
        "args": args,
        "args_rendered": args_rendered,
        "cwd": std::env::current_dir().ok().map(|path| path.display().to_string()),
        "binary_path": binary_path,
        "exit_code": output.status.code(),
        "success": output.status.success(),
        "stdout_bytes": output.stdout.len(),
        "stderr_bytes": output.stderr.len(),
    });

    let command = bundle_dir.join("command.sh");
    if let Err(error) = fs::write(&command, replay) {
        eprintln!("warning: could not write replay script: {error}");
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Err(error) = fs::set_permissions(&command, fs::Permissions::from_mode(0o700)) {
                eprintln!("warning: could not mark replay script executable: {error}");
            }
        }
    }
    if let Err(error) = fs::write(bundle_dir.join("stdout.txt"), &output.stdout) {
        eprintln!("warning: could not write stdout artifact: {error}");
    }
    if let Err(error) = fs::write(bundle_dir.join("stderr.txt"), &output.stderr) {
        eprintln!("warning: could not write stderr artifact: {error}");
    }
    if let Err(error) = fs::write(
        bundle_dir.join("meta.json"),
        serde_json::to_vec_pretty(&meta).unwrap_or_default(),
    ) {
        eprintln!("warning: could not write metadata artifact: {error}");
    }
}

fn maybe_write_artifact_bundle(scenario: &str, args: &[String], fixture: &str, output: &Output) {
    let Some(root) = std::env::var_os(E2E_ARTIFACT_DIR_ENV).map(PathBuf::from) else {
        return;
    };
    write_artifact_bundle(&root, scenario, args, fixture, output);
}

fn run_bvr_with_artifacts(args: &[String], fixture: &str, scenario: &str) -> Output {
    let output = bvr()
        .args(args)
        .arg("--beads-file")
        .arg(fixture)
        .output()
        .expect("failed to execute bvr");
    maybe_write_artifact_bundle(scenario, args, fixture, &output);
    output
}

/// Helper: run a robot command and return parsed JSON output.
fn run_robot(args: &[&str], fixture: &str) -> Value {
    let args_owned = args
        .iter()
        .map(|arg| (*arg).to_string())
        .collect::<Vec<_>>();
    let scenario = format!(
        "robot-{}",
        args.first()
            .copied()
            .unwrap_or("unknown")
            .trim_start_matches("--")
    );
    let output = run_bvr_with_artifacts(&args_owned, fixture, &scenario);

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "Command {:?} failed (exit={}).\nstdout: {stdout}\nstderr: {stderr}",
        args,
        output.status.code().unwrap_or(-1)
    );

    serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("Command {args:?} produced invalid JSON: {e}\nOutput: {stdout}"))
}

fn run_robot_raw(args: &[&str], fixture: &str) -> Output {
    bvr()
        .args(args)
        .arg("--beads-file")
        .arg(fixture)
        .output()
        .expect("failed to execute bvr")
}

fn decode_toon(stdout: &[u8]) -> Value {
    let toon = std::str::from_utf8(stdout).expect("utf8 toon payload");
    let json = toon_to_json(toon).expect("decode toon payload");
    serde_json::from_str(&json).expect("decoded toon json")
}

#[test]
fn artifact_bundle_writes_replay_stdout_stderr_and_meta() {
    let temp = tempfile::tempdir().expect("tempdir");
    let args = vec![
        "--robot-triage".to_string(),
        "--robot-max-results".to_string(),
        "1".to_string(),
        "--stats".to_string(),
    ];
    let fixture = "tests/testdata/minimal.jsonl";
    let output = bvr()
        .args(&args)
        .args(["--beads-file", fixture])
        .output()
        .expect("command output");
    assert!(output.status.success());
    assert!(!output.stdout.is_empty() && !output.stderr.is_empty());

    write_artifact_bundle(temp.path(), "artifact smoke", &args, fixture, &output);
    write_artifact_bundle(temp.path(), "artifact smoke", &args, fixture, &output);

    let mut command_file_count = 0usize;
    for entry in fs::read_dir(temp.path()).expect("artifact root listing") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }

        assert!(path.join("command.sh").exists());
        assert!(path.join("stdout.txt").exists());
        assert!(path.join("stderr.txt").exists());
        assert!(path.join("meta.json").exists());

        let replay = fs::read_to_string(path.join("command.sh")).expect("command script");
        assert!(replay.contains("BVR_BIN="));
        assert!(replay.contains("--robot-triage"));
        assert!(path.join("minimal.jsonl").exists());

        let stdout = fs::read_to_string(path.join("stdout.txt")).expect("stdout file");
        let stderr = fs::read_to_string(path.join("stderr.txt")).expect("stderr file");
        assert_eq!(stdout.as_bytes(), output.stdout);
        assert_eq!(stderr.as_bytes(), output.stderr);

        let meta = fs::read_to_string(path.join("meta.json")).expect("meta file");
        let value: Value = serde_json::from_str(&meta).expect("meta json");
        assert_eq!(value["fixture"], fixture);
        assert_eq!(value["success"], true);
        assert!(value["binary_path"].is_string());
        assert!(value["stdout_bytes"].is_number());
        assert!(value["stderr_bytes"].is_number());
        command_file_count += 1;
    }

    assert_eq!(
        command_file_count, 2,
        "identical invocations must have independent artifact directories"
    );
}

// =========================================================================
// Robot Command Matrix
// =========================================================================

#[cfg(unix)]
#[test]
fn shell_replay_finds_relative_binary_from_a_different_directory() {
    let temp = tempfile::tempdir().unwrap();
    let binary = "./bvr ' $literal";
    let artifacts = temp.path().join("saved reports");
    std::os::unix::fs::symlink(
        std::env::var_os("CARGO_BIN_EXE_bvr").unwrap(),
        temp.path().join(binary),
    )
    .unwrap();
    let script = fs::canonicalize("scripts/e2e_robot_cli.sh").unwrap();
    let result = support::fixture_process("bash")
        .current_dir(temp.path())
        .arg(script)
        .arg(binary)
        .env_remove("BVR_BIN")
        .env_remove("E2E_FIXTURE")
        .env_remove("E2E_DIFF_FIXTURE")
        .env("E2E_ARTIFACT_DIR", &artifacts)
        .env("BV_PRETTY_JSON", "1")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    for scenario in [
        "triage_json",
        "next_toon",
        "docs_guide",
        "schema_full",
        "graph_dot",
        "robot_diff",
    ] {
        let bundle = artifacts.join(scenario);
        let original = fs::read_to_string(bundle.join("stdout.txt")).unwrap();
        let mut replay = support::fixture_process("bash");
        replay
            .current_dir(&artifacts)
            .arg(bundle.join("replay.sh"))
            .env_remove("BVR_BIN")
            .env("BV_PRETTY_JSON", "1");
        if scenario == "next_toon" {
            replay
                .env("BV_OUTPUT_FORMAT", "json")
                .env_remove("TOON_STATS");
        } else {
            replay
                .env("BV_OUTPUT_FORMAT", "toon")
                .env("TOON_STATS", "1");
        }
        let output = replay.output().unwrap();
        assert!(output.status.success(), "replaying {scenario}: {output:?}");
        if scenario == "next_toon" {
            let value = decode_toon(&output.stdout);
            assert_eq!(value["output_format"], "toon");
            assert_eq!(
                value["data_hash"],
                decode_toon(original.as_bytes())["data_hash"]
            );
            assert!(String::from_utf8_lossy(&output.stderr).contains("savings"));
        } else {
            assert_eq!(original.lines().count(), 1);
            let saved: Value = serde_json::from_str(&original).unwrap();
            let value: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert!(value.is_object());
            for key in [
                "data_hash",
                "to_data_hash",
                "from_data_hash",
                "topic",
                "commands",
            ] {
                if saved.get(key).is_some() {
                    assert_eq!(value[key], saved[key], "{scenario} {key}");
                }
            }
            assert_eq!(
                std::str::from_utf8(&output.stdout).unwrap().lines().count(),
                1
            );
            assert!(!String::from_utf8_lossy(&output.stderr).contains("[stats]"));
            assert!(!String::from_utf8_lossy(&output.stderr).contains("savings"));
        }
    }
}

#[cfg(unix)]
#[test]
fn shell_captures_preserve_each_concurrent_run_in_a_shared_directory() {
    let temp = tempfile::tempdir().unwrap();
    let artifacts = temp.path().join("shared runs");
    let script = fs::canonicalize("scripts/e2e_robot_cli.sh").unwrap();
    let binary = std::env::var_os("CARGO_BIN_EXE_bvr").unwrap();
    let jobs: Vec<_> = (0..4)
        .map(|_| {
            support::fixture_process("bash")
                .current_dir(temp.path())
                .arg(&script)
                .env("BVR_BIN", &binary)
                .env_remove("E2E_FIXTURE")
                .env_remove("E2E_DIFF_FIXTURE")
                .env("E2E_ARTIFACT_DIR", &artifacts)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let results: Vec<_> = jobs
        .into_iter()
        .map(|job| job.wait_with_output().unwrap())
        .collect();
    for output in results {
        assert!(output.status.success(), "{output:?}");
    }
    let mut roots = vec![artifacts.clone()];
    for item in fs::read_dir(&artifacts).unwrap() {
        let path = item.unwrap().path();
        // The scratch tree has stdout and stderr but no published metadata.
        if path.join("robot_diff/meta.json").is_file() {
            roots.push(path);
        }
    }
    assert_eq!(roots.len(), 4);
    for root in roots {
        let scenarios = fs::read_dir(&root)
            .unwrap()
            .map(|item| item.unwrap().path())
            .filter(|path| path.join("meta.json").is_file() && path.join("replay.sh").is_file())
            .count();
        assert_eq!(scenarios, 6, "in {}", root.display());
    }
}

#[cfg(unix)]
#[test]
fn shell_replay_keeps_a_failed_fixture_relative_diff_instead_of_a_cwd_namesake() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    fs::create_dir_all(project.join(".beads")).unwrap();
    fs::copy(FIXTURE, project.join(".beads/issues.jsonl")).unwrap();
    fs::copy(FIXTURE, temp.path().join("old.jsonl")).unwrap();
    let invalid = "malformed historical data\n";
    fs::write(project.join("old.jsonl"), invalid).unwrap();
    let result = support::fixture_process("bash")
        .current_dir(temp.path())
        .arg(fs::canonicalize("scripts/e2e_robot_cli.sh").unwrap())
        .env("BVR_BIN", std::env::var_os("CARGO_BIN_EXE_bvr").unwrap())
        .env("E2E_FIXTURE", "project/.beads/./issues.jsonl")
        .env("E2E_DIFF_FIXTURE", "old.jsonl")
        .env("E2E_ARTIFACT_DIR", "results")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stdout).contains("5 passed, 1 failed"));
    let bundle = temp.path().join("results/robot_diff");
    assert_eq!(
        fs::read_to_string(bundle.join("diff_since.jsonl")).unwrap(),
        invalid
    );
    fs::rename(project, temp.path().join("moved")).unwrap();
    let replay = support::fixture_process("bash")
        .current_dir(temp.path())
        .arg("results/robot_diff/replay.sh")
        .env_remove("BVR_BIN")
        .output()
        .unwrap();
    assert_eq!(replay.status.code(), Some(1), "{replay:?}");
    assert_eq!(replay.stdout.as_slice(), b"");
    let captured_error = fs::read_to_string(bundle.join("stderr.txt")).unwrap();
    let message = "nonempty historical snapshot contains no valid";
    assert!(captured_error.contains(message), "{captured_error}");
    assert!(String::from_utf8_lossy(&replay.stderr).contains(message));
}

#[cfg(unix)]
#[test]
fn shell_replay_snapshots_a_git_revision_before_the_checkout_moves() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let artifacts = temp.path().join("results");
    fs::create_dir_all(source.join("test data")).unwrap();
    let path = "test data/old $ prices.jsonl";
    fs::copy("tests/testdata/all_closed.jsonl", source.join(path)).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["add", "--", path],
        &["commit", "-q", "-m", "previous snapshot"],
    ] {
        let output = support::git::command("git")
            .current_dir(&source)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
    }
    fs::copy(FIXTURE, source.join(path)).unwrap();
    let capture = |baseline: &str| {
        let result = support::fixture_process("bash")
            .current_dir(&source)
            .arg(fs::canonicalize("scripts/e2e_robot_cli.sh").unwrap())
            .env("BVR_BIN", std::env::var_os("CARGO_BIN_EXE_bvr").unwrap())
            .env("E2E_FIXTURE", path)
            .env("E2E_DIFF_FIXTURE", baseline)
            .env("E2E_ARTIFACT_DIR", &artifacts)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
    };
    capture("HEAD");
    let bundle = artifacts.join("robot_diff");
    let first_output = fs::read(bundle.join("stdout.txt")).unwrap();
    let original: Value = serde_json::from_slice(&first_output).unwrap();
    assert_ne!(original["from_data_hash"], original["to_data_hash"]);
    assert_eq!(
        fs::read(bundle.join("diff_since.jsonl")).unwrap(),
        fs::read("tests/testdata/all_closed.jsonl").unwrap()
    );
    // The CLI prefers a fixture-relative file over a namesake in the current directory.
    // Sharing an output directory must leave the first run reproducible.
    fs::rename(artifacts.join("_tmp"), temp.path().join("scratch")).unwrap();
    fs::copy(FIXTURE, source.join("test data/baseline.jsonl")).unwrap();
    fs::copy(
        "tests/testdata/all_closed.jsonl",
        source.join("baseline.jsonl"),
    )
    .unwrap();
    capture("baseline.jsonl");
    assert_eq!(fs::read(bundle.join("stdout.txt")).unwrap(), first_output);
    let second = fs::read_dir(&artifacts)
        .unwrap()
        .map(|entry| entry.unwrap().path().join("robot_diff/diff_since.jsonl"))
        .find(|path| path.is_file())
        .expect("second run should keep a separate baseline");
    assert_eq!(fs::read(second).unwrap(), fs::read(FIXTURE).unwrap());
    fs::rename(&source, temp.path().join("moved")).unwrap();
    let replay = support::fixture_process("bash")
        .current_dir(temp.path())
        .arg(bundle.join("replay.sh"))
        .env_remove("BVR_BIN")
        .output()
        .unwrap();
    assert!(replay.status.success(), "{replay:?}");
    let data: Value = serde_json::from_slice(&replay.stdout).unwrap();
    assert_eq!(original["from_data_hash"], data["from_data_hash"]);
    assert_eq!(original["to_data_hash"], data["to_data_hash"]);
    assert_eq!(original["diff"]["summary"], data["diff"]["summary"]);
}

#[cfg(unix)]
#[test]
fn rust_replay_snapshots_both_diff_inputs_and_quotes_the_bundle_path() {
    let temp = tempfile::tempdir().unwrap();
    let fixture = temp.path().join("current $data.jsonl");
    let previous = temp.path().join("older '$prices.jsonl");
    fs::copy(FIXTURE, &fixture).unwrap();
    fs::copy("tests/testdata/all_closed.jsonl", &previous).unwrap();
    let path = previous.to_str().unwrap();
    let mut bundles = Vec::new();
    for (index, args) in [
        vec![
            "--robot-diff".into(),
            "--diff-since".into(),
            path.to_owned(),
        ],
        vec!["--robot-diff".into(), format!("--diff-since={path}")],
    ]
    .into_iter()
    .enumerate()
    {
        let root = temp
            .path()
            .join(format!("saved reports ' $literal {index}"));
        let output = bvr()
            .args(&args)
            .arg("--beads-file")
            .arg(&fixture)
            .output()
            .unwrap();
        assert!(output.status.success());
        write_artifact_bundle(&root, "diff", &args, fixture.to_str().unwrap(), &output);
        let bundle = fs::read_dir(root).unwrap().next().unwrap().unwrap().path();
        assert_eq!(
            fs::read(bundle.join("current $data.jsonl")).unwrap(),
            fs::read(&fixture).unwrap()
        );
        assert_eq!(
            fs::read(bundle.join("diff_since.jsonl")).unwrap(),
            fs::read(&previous).unwrap()
        );
        let expected: Value = serde_json::from_slice(&output.stdout).unwrap();
        bundles.push((bundle, expected));
    }
    // Both original paths must be unavailable during replay.
    fs::rename(&fixture, temp.path().join("moved-current")).unwrap();
    fs::rename(&previous, temp.path().join("moved-previous")).unwrap();
    for (bundle, expected) in bundles {
        let replayed = support::fixture_process(bundle.join("command.sh"))
            .current_dir(temp.path())
            .env_remove("BVR_BIN")
            .env("BV_OUTPUT_FORMAT", "toon")
            .output()
            .unwrap();
        assert!(replayed.status.success(), "{replayed:?}");
        let replay: Value = serde_json::from_slice(&replayed.stdout).unwrap();
        for key in ["from_data_hash", "to_data_hash"] {
            assert_eq!(replay[key], expected[key].as_str().unwrap());
        }
    }
}

#[test]
fn e2e_robot_triage() {
    let json = run_robot(&["--robot-triage"], FIXTURE);
    assert_valid_envelope(&json);
    assert!(validate_fields(&json, &["triage"], "").is_empty());
    assert!(validate_type_at(&json, "triage.recommendations", JsonType::Array).is_empty());
    assert_eq!(
        json["triage"]["commands"]["refresh_triage"],
        "bvr --robot-triage"
    );
}

#[test]
fn e2e_robot_triage_toon_options_control_indent_and_key_folding() {
    let triage = |indent: &str, folding: &str| {
        let result = bvr()
            .env("TOON_INDENT", indent)
            .env("TOON_KEY_FOLDING", folding)
            .args([
                "--robot-triage",
                "--format",
                "toon",
                "--beads-file",
                FIXTURE,
            ])
            .assert()
            .success();
        String::from_utf8(result.get_output().stdout.clone()).expect("UTF-8 TOON")
    };

    // Both fixture issues are tasks, so by_type has exactly one key.
    let expanded = triage("4", "off");
    assert!(expanded.lines().any(|line| line == "    quick_ref:"));
    assert!(expanded.contains("            by_type:\n                task: 2\n"));
    let folded = triage("4", "safe");
    assert!(
        folded
            .lines()
            .any(|line| line == "            by_type.task: 2")
    );
    let narrow = triage("1", "safe");
    assert!(narrow.lines().any(|line| line == "   by_type.task: 2"));
}

#[test]
fn e2e_robot_next() {
    let json = run_robot(&["--robot-next"], FIXTURE);
    // robot-next has flat top-level fields, not a nested "recommendation" wrapper
    assert!(validate_fields(&json, &["generated_at", "data_hash"], "").is_empty());
    assert!(validate_fields(&json, &["id", "title", "score"], "").is_empty());
}

#[test]
fn e2e_robot_overview() {
    let json = run_robot(&["--robot-overview"], FIXTURE);
    assert_valid_envelope(&json);
    assert!(validate_fields(&json, &["summary", "commands"], "").is_empty());
    assert!(
        validate_type_at(&json, "summary.open_issues", JsonType::Number).is_empty(),
        "overview summary should expose numeric counts: {json}"
    );
    assert_eq!(json["commands"]["next"], "bvr --robot-next");
}

#[test]
fn e2e_robot_orient_matches_overview_and_keeps_distinct_fronts() {
    // Omit updated_at so elapsed seconds cannot affect staleness scores.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("labels.jsonl");
    fs::write(
        &path,
        r#"{"id":"A","title":"Core","status":"open","priority":0,"issue_type":"task","labels":["core"]}
{"id":"B","title":"Fix","status":"open","priority":2,"issue_type":"bug","labels":["ui"]}
{"id":"C","title":"Guide","status":"open","priority":3,"issue_type":"docs","labels":["docs"]}"#,
    )
    .unwrap();
    let snapshot = |flag: &str| {
        let mut output = run_robot(&[flag], path.to_str().unwrap());
        assert_valid_envelope(&output);
        output.as_object_mut().unwrap().remove("generated_at");
        output
    };
    let orient = snapshot("--robot-orient");
    assert_eq!(orient, snapshot("--robot-overview"));
    assert_eq!(orient["top_pick"]["id"], "A");
    let fronts = orient["fronts"].as_array().expect("two other labels");
    assert_eq!(fronts.len(), 2);
    assert_eq!(fronts[0]["label"], "docs");
    assert_eq!(fronts[0]["representative"]["id"], "C");
    assert_eq!(fronts[1]["label"], "ui");
    assert_eq!(fronts[1]["representative"]["id"], "B");
}

#[test]
fn e2e_robot_delivery_only_open_blockers_delay_milestones() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("blockers.jsonl");
    fs::write(
        &path,
        r#"{"id":"C","title":"Done","status":"closed","priority":2,"issue_type":"task"}
{"id":"T","title":"Removed","status":"tombstone","priority":2,"issue_type":"task"}
{"id":"O","title":"Active","status":"in_progress","priority":2,"issue_type":"task"}
{"id":"P","title":"Status only","status":"blocked","priority":2,"issue_type":"task","due_date":"2000-01-01T00:00:00Z"}
{"id":"I","title":"Blocked parent only","status":"open","priority":2,"issue_type":"task","due_date":"2000-01-01T00:00:00Z","dependencies":[{"issue_id":"I","depends_on_id":"D","type":"parent-child"}]}
{"id":"D","title":"After active","status":"open","priority":2,"issue_type":"task","due_date":"2000-01-01T00:00:00Z","dependencies":[{"issue_id":"D","depends_on_id":"O","type":"blocks"}]}
{"id":"B","title":"After removed","status":"open","priority":2,"issue_type":"task","due_date":"2000-01-01T00:00:00Z","dependencies":[{"issue_id":"B","depends_on_id":"T","type":"blocks"}]}
{"id":"A","title":"After closed","status":"open","priority":2,"issue_type":"task","due_date":"2000-01-01T00:00:00Z","dependencies":[{"issue_id":"A","depends_on_id":"C","type":"blocks"}]}"#,
    )
    .unwrap();
    let output = run_robot(&["--robot-delivery"], path.to_str().unwrap());
    assert_valid_envelope(&output);
    assert_eq!(output["schema_version"], "1");
    assert_eq!(output["open_issues"], 6);
    let pressure: Vec<_> = output["milestone_pressure"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            assert_eq!(m["is_overdue"], true);
            assert!(m["days_until_due"].as_i64().unwrap() < 0);
            (
                m["id"].as_str().unwrap(),
                m["is_blocked"].as_bool().unwrap(),
            )
        })
        .collect();
    // D is blocked directly. Its child I and the status-only issue P are not.
    assert_eq!(
        pressure,
        [
            ("A", false),
            ("B", false),
            ("D", true),
            ("I", false),
            ("P", false),
        ]
    );
}

#[test]
fn e2e_robot_delivery_limit_only_caps_ordered_milestones() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("milestones.jsonl");
    fs::write(
        &path,
        r#"{"id":"A","title":"Later","status":"open","priority":2,"issue_type":"task","due_date":"2002-01-01T00:00:00Z"}
{"id":"B","title":"Sooner","status":"open","priority":2,"issue_type":"task","due_date":"2000-01-01T00:00:00Z"}"#,
    )
    .unwrap();
    let baseline = run_robot(&["--robot-delivery"], path.to_str().unwrap());
    for (flags, ids) in [
        (&["--robot-delivery"][..], vec!["B", "A"]),
        (&["--robot-delivery", "--insight-limit=1"], vec!["B"]),
        (&["--robot-delivery", "--insight-limit", "0"], vec!["B"]),
    ] {
        let out = run_robot(flags, path.to_str().unwrap());
        assert_eq!(out["open_issues"], 2);
        assert_eq!(out["window_days"], 14);
        for field in ["flow_distribution", "urgency_profile"] {
            assert!(baseline[field].as_array().is_some_and(|v| !v.is_empty()));
            assert_eq!(out[field], baseline[field]);
        }
        let actual: Vec<_> = out["milestone_pressure"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(actual, ids);
    }
}

#[test]
fn e2e_robot_delivery_window_only_filters_milestone_pressure() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dates.jsonl");
    // Leave a full day on either side. The library test pins the exact instant.
    let now = chrono::Utc::now();
    let rows = [("later", 15), ("soon", 13)].map(|(id, days)| {
        json!({
            "id": id, "title": id, "status": "open", "priority": 2, "issue_type": "task",
            "due_date": now + chrono::Duration::days(days)
        })
        .to_string()
    });
    fs::write(&path, rows.join("\n")).unwrap();
    let output = run_robot(&["--robot-delivery"], path.to_str().unwrap());
    assert_eq!(output["window_days"], 14);
    let fixed = output["urgency_profile"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["category"] == "fixed_date")
        .unwrap();
    assert_eq!(fixed["count"], 2);
    assert_eq!(fixed["pct"], 100.0);
    let pressure = output["milestone_pressure"].as_array().unwrap();
    assert_eq!(pressure.len(), 1);
    assert_eq!(pressure[0]["id"], "soon");
    assert_eq!(pressure[0]["is_overdue"], false);
    assert_eq!(pressure[0]["is_blocked"], false);
}

#[test]
fn e2e_robot_next_toon_round_trips_via_library_decoder() {
    let output = run_robot_raw(&["--robot-next", "--format", "toon"], FIXTURE);
    assert!(
        output.status.success(),
        "toon command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.trim_start().starts_with('{'),
        "expected TOON output, got JSON-like payload: {stdout}"
    );

    let decoded = decode_toon(&output.stdout);
    assert!(validate_fields(&decoded, &["generated_at", "data_hash"], "").is_empty());
    assert!(validate_fields(&decoded, &["id", "title", "score"], "").is_empty());
}

#[test]
fn e2e_robot_next_honors_output_format_env_and_cli_override() {
    let fallback = bvr()
        .env("TOON_DEFAULT_FORMAT", "toon")
        .args(["--robot-next", "--beads-file", FIXTURE])
        .assert()
        .success();
    let decoded_fallback = decode_toon(&fallback.get_output().stdout);
    assert_eq!(decoded_fallback["output_format"], "toon");

    let env_output = bvr()
        .env("TOON_DEFAULT_FORMAT", "json")
        .env("BV_OUTPUT_FORMAT", "toon")
        .args(["--robot-next", "--beads-file", FIXTURE])
        .output()
        .expect("run env-driven toon");
    assert!(
        env_output.status.success(),
        "env-driven toon failed: {}",
        String::from_utf8_lossy(&env_output.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&env_output.stdout)
            .trim_start()
            .starts_with('{'),
        "expected BV_OUTPUT_FORMAT=toon to emit TOON"
    );
    let decoded_env = decode_toon(&env_output.stdout);
    assert_eq!(decoded_env["output_format"], "toon");
    assert_eq!(decoded_env["id"], decoded_fallback["id"]);
    assert!(validate_fields(&decoded_env, &["generated_at", "data_hash"], "").is_empty());
    assert!(validate_fields(&decoded_env, &["id", "title", "score"], "").is_empty());

    let json_env = bvr()
        .env("TOON_DEFAULT_FORMAT", "toon")
        .env("BV_OUTPUT_FORMAT", "json")
        .args(["--robot-next", "--beads-file", FIXTURE])
        .assert()
        .success();
    let preferred: Value =
        serde_json::from_slice(&json_env.get_output().stdout).expect("BV_OUTPUT_FORMAT wins");
    assert_eq!(preferred["output_format"], "json");
    assert_eq!(preferred["id"], decoded_env["id"]);

    let override_output = bvr()
        .env("BV_OUTPUT_FORMAT", "toon")
        .env("TOON_DEFAULT_FORMAT", "toon")
        .args(["--robot-next", "--format", "json", "--beads-file", FIXTURE])
        .output()
        .expect("run explicit json override");
    assert!(
        override_output.status.success(),
        "json override failed: {}",
        String::from_utf8_lossy(&override_output.stderr)
    );
    let override_json: Value =
        serde_json::from_slice(&override_output.stdout).expect("override json payload");
    assert_eq!(override_json["output_format"], "json");
    assert_eq!(override_json["id"], decoded_env["id"]);
    assert!(validate_fields(&override_json, &["generated_at", "data_hash"], "").is_empty());
    assert!(validate_fields(&override_json, &["id", "title", "score"], "").is_empty());
}

#[test]
fn e2e_robot_next_pretty_json_changes_layout() {
    let run = |pretty: &str| {
        let output = bvr()
            .env("BV_PRETTY_JSON", pretty)
            .args(["--robot-next", "--beads-file", FIXTURE])
            .assert()
            .success();
        let text = std::str::from_utf8(&output.get_output().stdout).unwrap();
        let json: Value = serde_json::from_str(text).expect("valid JSON");
        assert_eq!(json["output_format"], "json");
        assert_valid_envelope(&json);
        (text.trim_end().to_owned(), json)
    };
    let (compact, plain) = run("0");
    let (pretty, indented) = run("1");
    assert!(
        !compact.contains('\n'),
        "compact JSON should be single line"
    );
    assert!(pretty.starts_with("{\n  \""), "expected indented fields");
    assert_eq!(plain["data_hash"], indented["data_hash"]);
    assert_eq!(plain["id"].as_str().unwrap(), indented["id"]);
}

#[test]
fn e2e_robot_next_json_stats_match_compact_output() {
    let output = bvr()
        .env_remove("TOON_STATS")
        .env("BV_PRETTY_JSON", "0")
        .args(["--robot-next", "--stats", "--beads-file", FIXTURE])
        .assert()
        .success();
    let stdout = std::str::from_utf8(&output.get_output().stdout).unwrap();
    let json: Value = serde_json::from_str(stdout).expect("JSON on stdout");
    assert_eq!(json["output_format"], "json");
    let bytes = stdout.trim().len();
    let expected = format!("JSON: ~{} tokens ({bytes} bytes)", bytes.div_ceil(4));
    let stderr = String::from_utf8_lossy(&output.get_output().stderr);
    assert!(
        stderr.contains(&expected),
        "expected {expected}, got {stderr}"
    );
}

#[test]
fn e2e_robot_next_toon_stats_can_be_enabled_via_env() {
    let output = bvr()
        .env("TOON_STATS", "1")
        .args(["--robot-next", "--format", "toon", "--beads-file", FIXTURE])
        .output()
        .expect("run toon stats env");
    assert!(
        output.status.success(),
        "toon stats env failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let decoded = decode_toon(&output.stdout);
    assert_eq!(decoded["output_format"], "toon");
    assert_eq!(decoded["id"], "A");

    // Re-encoding TOON as JSON can change number formatting. Use this
    // invocation's reported JSON count and measure its actual TOON bytes.
    let stderr = String::from_utf8_lossy(&output.stderr);
    let json_tokens: usize = stderr
        .lines()
        .find_map(|line| line.strip_prefix("[stats] JSON~")?.split_once(' '))
        .expect("JSON token estimate")
        .0
        .parse()
        .unwrap();
    assert!(json_tokens > 0);
    let toon = std::str::from_utf8(&output.stdout).unwrap().trim();
    let toon_tokens = toon.len().div_ceil(4);
    let savings = json_tokens.saturating_sub(toon_tokens) * 100 / json_tokens;
    let expected = format!("JSON~{json_tokens} tok, TOON~{toon_tokens} tok ({savings}% savings)");
    assert!(
        stderr.contains(&expected),
        "expected {expected}, got {stderr}"
    );
}

#[test]
fn e2e_robot_next_toon_does_not_require_external_tru_binary() {
    let output = bvr()
        .env("PATH", "")
        .args(["--robot-next", "--format", "toon", "--beads-file", FIXTURE])
        .output()
        .expect("run toon without PATH");
    assert!(
        output.status.success(),
        "toon without PATH failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let decoded = decode_toon(&output.stdout);
    assert!(validate_fields(&decoded, &["generated_at", "data_hash"], "").is_empty());
    assert!(validate_fields(&decoded, &["id", "title", "score"], "").is_empty());
}

#[test]
fn e2e_robot_plan() {
    let json = run_robot(&["--robot-plan"], FIXTURE);
    assert_valid_envelope(&json);
    assert!(validate_fields(&json, &["plan"], "").is_empty());
}

#[test]
fn e2e_robot_insights() {
    let json = run_robot(&["--robot-insights"], COMPLEX_FIXTURE);
    assert_valid_envelope(&json);
    assert!(validate_fields(&json, &["Bottlenecks"], "").is_empty());
    assert!(validate_type_at(&json, "Bottlenecks", JsonType::Array).is_empty());
}

mod advanced_planning {
    use super::{Value, fs, json, run_robot};

    #[derive(Clone)]
    struct Fixture {
        ids: Vec<String>,
        closed: Vec<bool>,
        edges: Vec<Vec<bool>>,
        nonblocking: Vec<(usize, usize, &'static str)>,
    }

    impl Fixture {
        fn new(ids: &[&str], edges: &[(usize, usize)]) -> Self {
            let mut graph = Self {
                ids: ids.iter().map(|id| (*id).to_string()).collect(),
                closed: vec![false; ids.len()],
                edges: vec![vec![false; ids.len()]; ids.len()],
                nonblocking: Vec::new(),
            };
            for &(from, to) in edges {
                graph.edges[from][to] = true;
            }
            graph
        }

        fn run(&self, reverse: bool) -> Value {
            let temp = tempfile::tempdir().expect("advanced planning fixture directory");
            let path = temp.path().join("issues.jsonl");
            let mut records = Vec::new();
            for (to, id) in self.ids.iter().enumerate() {
                let mut dependencies = Vec::new();
                for (from, blocker) in self.ids.iter().enumerate() {
                    if self.edges[from][to] {
                        // Every accepted blocking type must retain the same
                        // direction: the suggested `from` blocks `to`.
                        let kind =
                            ["blocks", "waits-for", "conditional-blocks", ""][(from + to) % 4];
                        dependencies.push(json!({
                            "issue_id": id, "depends_on_id": blocker, "type": kind
                        }));
                    }
                }
                for &(from, target, kind) in &self.nonblocking {
                    if target == to {
                        dependencies.push(json!({
                            "issue_id": id, "depends_on_id": self.ids[from], "type": kind
                        }));
                    }
                }
                if reverse {
                    dependencies.reverse();
                }
                records.push(json!({
                    "id": id,
                    "title": id,
                    "status": if self.closed[to] { "closed" } else { "open" },
                    "issue_type": "task",
                    "priority": 2,
                    "dependencies": dependencies
                }));
            }
            if reverse {
                records.reverse();
            }
            let contents = records
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            fs::write(&path, format!("{contents}\n")).expect("write advanced planning fixture");
            let output = run_robot(&["--robot-insights"], path.to_str().expect("fixture path"));
            output["advanced_insights"].clone()
        }

        // These small-fixture oracles deliberately use matrix transitive
        // closure and exhaustive DAG paths, independent of production SCC and
        // topological algorithms. No reflexive edges are added: a true diagonal
        // means the input actually contains a cycle through that vertex.
        fn reachability(&self, open_only: bool) -> Vec<Vec<bool>> {
            let mut reachable = self.edges.clone();
            for from in 0..self.ids.len() {
                for to in 0..self.ids.len() {
                    if open_only && (self.closed[from] || self.closed[to]) {
                        reachable[from][to] = false;
                    }
                }
            }
            for via in 0..self.ids.len() {
                for from in 0..self.ids.len() {
                    for to in 0..self.ids.len() {
                        if reachable[from][via] && reachable[via][to] {
                            reachable[from][to] = true;
                        }
                    }
                }
            }
            reachable
        }

        fn cyclic_components(&self) -> usize {
            let reachable = self.reachability(false);
            (0..self.ids.len())
                .filter(|&node| {
                    reachable[node][node]
                        && (0..node).all(|other| !reachable[node][other] || !reachable[other][node])
                })
                .count()
        }

        fn open_components(&self) -> usize {
            let mut visited = self.closed.clone();
            let mut count = 0;
            for start in 0..self.ids.len() {
                if visited[start] {
                    continue;
                }
                count += 1;
                visited[start] = true;
                let mut pending = vec![start];
                while let Some(node) = pending.pop() {
                    for neighbor in 0..self.ids.len() {
                        if !visited[neighbor]
                            && (self.edges[node][neighbor] || self.edges[neighbor][node])
                        {
                            visited[neighbor] = true;
                            pending.push(neighbor);
                        }
                    }
                }
            }
            count
        }

        fn open_depth(&self) -> Option<usize> {
            fn longest_from(graph: &Fixture, node: usize) -> usize {
                1 + (0..graph.ids.len())
                    .filter(|&next| !graph.closed[next] && graph.edges[node][next])
                    .map(|next| longest_from(graph, next))
                    .max()
                    .unwrap_or(0)
            }

            let reachable = self.reachability(true);
            if (0..self.ids.len()).any(|node| reachable[node][node]) {
                return None;
            }
            Some(
                (0..self.ids.len())
                    .filter(|&node| !self.closed[node])
                    .map(|node| longest_from(self, node))
                    .max()
                    .unwrap_or(0),
            )
        }

        fn edge_indices(&self, item: &Value, from: &str, to: &str) -> (usize, usize) {
            let lookup = |field: &str| {
                let id = item[field].as_str().expect("edge endpoint is a string");
                self.ids
                    .iter()
                    .position(|known| known == id)
                    .expect("known endpoint")
            };
            let edge = (lookup(from), lookup(to));
            assert!(
                self.edges[edge.0][edge.1],
                "suggestion must name a real remaining edge: {item}"
            );
            edge
        }

        fn assert_cycle_replay(&self, advanced: &Value) {
            let result = &advanced["cycle_break"];
            let mut residual = self.clone();
            assert_eq!(result["cycles_before"], residual.cyclic_components());
            for cut in result["suggestions"].as_array().expect("cycle suggestions") {
                let before = residual.cyclic_components();
                let (from, to) = residual.edge_indices(cut, "from", "to");
                assert!(
                    residual.reachability(false)[to][from],
                    "cut must lie on a remaining cycle"
                );
                residual.edges[from][to] = false;
                assert_eq!(
                    cut["cycles_broken"],
                    before.saturating_sub(residual.cyclic_components()),
                    "{cut}"
                );
            }
            assert_eq!(
                result["estimated_cycles_after"],
                residual.cyclic_components()
            );
        }

        fn assert_parallel_replay(&self, advanced: &Value) {
            let cuts = &advanced["parallel_cut"];
            let gains = &advanced["parallel_gain"];
            let before = self.open_depth().unwrap_or(0);
            assert_eq!(cuts["current_serial_depth"], before);
            assert_eq!(gains["current_max_chain"], before);
            assert_eq!(gains["current_components"], self.open_components());

            let mut residual = self.clone();
            for cut in cuts["cuts"].as_array().expect("parallel cuts") {
                let previous = residual.open_depth().expect("parallel cuts require a DAG");
                let (from, to) = residual.edge_indices(cut, "from", "to");
                assert!(!self.closed[from] && !self.closed[to]);
                residual.edges[from][to] = false;
                let after = residual
                    .open_depth()
                    .expect("deleting edges preserves acyclicity");
                assert_eq!(cut["depth_reduction"], previous - after, "{cut}");
            }
            assert_eq!(
                cuts["estimated_depth_after"],
                residual.open_depth().unwrap_or(0)
            );

            for gain in gains["gains"].as_array().expect("parallel gains") {
                let mut single = self.clone();
                let (from, to) = single.edge_indices(gain, "edge_from", "edge_to");
                assert!(!self.closed[from] && !self.closed[to]);
                single.edges[from][to] = false;
                let after = single.open_depth().expect("parallel gains require a DAG");
                assert_eq!(gain["new_max_chain"], after, "{gain}");
                assert_eq!(gain["new_components"], single.open_components(), "{gain}");
                let expected = f64::from(u32::try_from(before - after).unwrap())
                    / f64::from(u32::try_from(before).unwrap());
                assert!(
                    (gain["parallelism_delta"].as_f64().unwrap() - expected).abs() < 1e-12,
                    "{gain}"
                );
            }
        }
    }

    #[test]
    fn e2e_advanced_cycle_break_replays_overlapping_cycles() {
        let graph = Fixture::new(
            &["A", "B", "C"],
            &[(0, 1), (1, 0), (0, 2), (2, 0), (1, 2), (2, 1)],
        );
        let advanced = graph.run(false);
        graph.assert_cycle_replay(&advanced);
        assert_eq!(advanced["cycle_break"]["estimated_cycles_after"], 0);
        assert!(
            advanced["cycle_break"]["suggestions"]
                .as_array()
                .unwrap()
                .len()
                > 1
        );
    }

    #[test]
    fn e2e_advanced_cycle_break_budget_reports_actual_remaining_cycles() {
        let edges = (0..7)
            .flat_map(|from| {
                (0..7)
                    .filter(move |&to| from != to)
                    .map(move |to| (from, to))
            })
            .collect::<Vec<_>>();
        let graph = Fixture::new(&["A", "B", "C", "D", "E", "F", "G"], &edges);
        let advanced = graph.run(false);
        graph.assert_cycle_replay(&advanced);
        assert_eq!(
            advanced["cycle_break"]["suggestions"]
                .as_array()
                .unwrap()
                .len(),
            10
        );
        // Every pair has both directions, requiring at least 21 removals.
        assert!(
            advanced["cycle_break"]["estimated_cycles_after"]
                .as_u64()
                .unwrap()
                > 0
        );
    }

    #[test]
    fn e2e_advanced_diamond_does_not_claim_single_edge_parallel_gain() {
        let graph = Fixture::new(&["A", "B", "C", "D"], &[(0, 1), (0, 2), (1, 3), (2, 3)]);
        let advanced = graph.run(false);
        graph.assert_parallel_replay(&advanced);
        assert_eq!(advanced["parallel_gain"]["current_max_chain"], 3);
        let gains = advanced["parallel_gain"]["gains"].as_array().unwrap();
        assert_eq!(gains.len(), 4);
        for gain in gains {
            assert_eq!(gain["new_max_chain"], 3);
            assert_eq!(gain["parallelism_delta"], 0.0);
        }
    }

    #[test]
    fn e2e_advanced_parallel_cut_reports_cumulative_residual_depth() {
        let graph = Fixture::new(&["A", "B", "C", "D"], &[(0, 1), (1, 2), (2, 3)]);
        let advanced = graph.run(false);
        graph.assert_parallel_replay(&advanced);
        assert_eq!(advanced["parallel_cut"]["current_serial_depth"], 4);
        assert_eq!(advanced["parallel_cut"]["cuts"][0]["from"], "B");
        assert_eq!(advanced["parallel_cut"]["cuts"][0]["to"], "C");
        assert_eq!(advanced["parallel_cut"]["cuts"][0]["depth_reduction"], 2);
        assert_eq!(advanced["parallel_cut"]["estimated_depth_after"], 1);
    }

    #[test]
    fn e2e_advanced_parallel_scope_excludes_closed_and_nonblocking_edges() {
        let mut graph = Fixture::new(
            &["A", "B", "X1", "X2", "X3", "X4", "X5"],
            &[(0, 1), (2, 3), (3, 4), (4, 5), (5, 6)],
        );
        graph.closed[2..].fill(true);
        graph.nonblocking = vec![(1, 0, "related"), (1, 0, "parent-child")];
        let advanced = graph.run(false);
        graph.assert_parallel_replay(&advanced);
        assert_eq!(advanced["parallel_cut"]["current_serial_depth"], 2);
        assert_eq!(
            advanced["parallel_cut"]["cuts"].as_array().unwrap().len(),
            1
        );
        assert_eq!(advanced["parallel_cut"]["estimated_depth_after"], 1);
    }

    #[test]
    fn e2e_advanced_closed_cycles_do_not_hide_open_parallel_work() {
        let mut graph = Fixture::new(&["A", "B", "X", "Y"], &[(0, 1), (2, 3), (3, 2)]);
        graph.closed[2..].fill(true);
        let advanced = graph.run(false);
        graph.assert_cycle_replay(&advanced);
        graph.assert_parallel_replay(&advanced);
        assert_eq!(advanced["cycle_break"]["cycles_before"], 1);
        assert_eq!(advanced["parallel_cut"]["current_serial_depth"], 2);
        assert_eq!(advanced["parallel_cut"]["estimated_depth_after"], 1);
    }

    #[test]
    fn e2e_advanced_suggestions_are_stable_under_input_reordering() {
        for graph in [
            Fixture::new(&["A", "B", "C", "D"], &[(0, 1), (0, 2), (1, 3), (2, 3)]),
            Fixture::new(
                &["A", "B", "C"],
                &[(0, 1), (1, 0), (0, 2), (2, 0), (1, 2), (2, 1)],
            ),
        ] {
            let forward = graph.run(false);
            let reverse = graph.run(true);
            for field in ["cycle_break", "parallel_cut", "parallel_gain"] {
                assert_eq!(forward[field], reverse[field], "{field}");
            }
        }
    }
}

#[test]
fn e2e_robot_priority() {
    let json = run_robot(&["--robot-priority"], FIXTURE);
    // robot-priority has flat top-level fields
    assert!(validate_fields(&json, &["generated_at", "data_hash"], "").is_empty());
    assert!(validate_fields(&json, &["recommendations", "status", "summary"], "").is_empty());
    assert!(validate_type_at(&json, "recommendations", JsonType::Array).is_empty());
}

#[test]
fn e2e_robot_graph_json() {
    let json = run_robot(&["--robot-graph"], FIXTURE);
    // robot-graph has data_hash but no generated_at; has nodes, edges, format
    assert!(validate_fields(&json, &["data_hash", "nodes", "edges", "format"], "").is_empty());
}

#[test]
fn e2e_robot_graph_dot() {
    let output = bvr()
        .args(["--robot-graph", "--graph-format", "dot"])
        .arg("--beads-file")
        .arg(FIXTURE)
        .output()
        .expect("failed to execute");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("digraph"),
        "DOT output should contain 'digraph'"
    );
}

#[test]
fn e2e_robot_graph_mermaid() {
    let output = bvr()
        .args(["--robot-graph", "--graph-format", "mermaid"])
        .arg("--beads-file")
        .arg(FIXTURE)
        .output()
        .expect("failed to execute");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("graph"),
        "Mermaid output should contain 'graph'"
    );
}

#[test]
fn e2e_robot_diff() {
    // robot-diff requires --diff-since; uses from_data_hash/to_data_hash instead of data_hash
    let json = run_robot(
        &[
            "--robot-diff",
            "--diff-since",
            "tests/testdata/all_closed.jsonl",
        ],
        FIXTURE,
    );
    assert!(
        validate_fields(
            &json,
            &["generated_at", "from_data_hash", "to_data_hash", "diff"],
            ""
        )
        .is_empty()
    );
}

#[test]
fn e2e_robot_suggest() {
    let json = run_robot(&["--robot-suggest"], COMPLEX_FIXTURE);
    assert_valid_envelope(&json);
    assert!(validate_fields(&json, &["suggestions"], "").is_empty());
}

#[test]
fn e2e_robot_alerts() {
    let json = run_robot(&["--robot-alerts"], COMPLEX_FIXTURE);
    assert_valid_envelope(&json);
    assert!(validate_fields(&json, &["alerts"], "").is_empty());
}

#[test]
fn e2e_robot_history() {
    let json = run_robot(&["--robot-history"], FIXTURE);
    // robot-history has flat top-level fields
    assert!(validate_fields(&json, &["generated_at", "data_hash"], "").is_empty());
    assert!(
        validate_fields(
            &json,
            &["histories", "commit_index", "stats", "git_range"],
            ""
        )
        .is_empty()
    );
}

#[test]
fn e2e_robot_forecast() {
    // robot-forecast requires a days argument
    let json = run_robot(&["--robot-forecast", "7"], FIXTURE);
    assert!(validate_fields(&json, &["generated_at", "data_hash"], "").is_empty());
    assert!(validate_fields(&json, &["forecasts", "forecast_count", "agents"], "").is_empty());
    assert!(validate_type_at(&json, "forecasts", JsonType::Array).is_empty());
}

#[test]
fn e2e_robot_capacity() {
    let json = run_robot(&["--robot-capacity"], FIXTURE);
    // robot-capacity has flat top-level fields
    assert!(validate_fields(&json, &["generated_at", "data_hash"], "").is_empty());
    assert!(validate_fields(&json, &["total_minutes", "estimated_days", "agents"], "").is_empty());
}

#[test]
fn e2e_robot_burndown() {
    // robot-burndown requires a sprint id; standard fixtures lack sprint data.
    // Validate the command correctly errors for a nonexistent sprint.
    let output = bvr()
        .args(["--robot-burndown", "nonexistent"])
        .arg("--beads-file")
        .arg(FIXTURE)
        .output()
        .expect("failed to execute");
    assert!(
        !output.status.success(),
        "burndown should fail for nonexistent sprint"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let combined = format!("{stderr}{stdout}");
    assert!(
        combined.contains("sprint not found")
            || combined.contains("invalid argument")
            || combined.contains("not found"),
        "output should mention error: stderr={stderr} stdout={stdout}"
    );
}

#[test]
fn e2e_robot_metrics() {
    let json = run_robot(&["--robot-metrics"], FIXTURE);
    assert!(validate_fields(&json, &["timing"], "").is_empty());
}

#[test]
fn e2e_robot_search() {
    let json = run_robot(
        &[
            "--robot-search",
            "--search",
            "parity",
            "--search-limit",
            "5",
        ],
        COMPLEX_FIXTURE,
    );
    assert_valid_envelope(&json);
    assert!(
        validate_fields(
            &json,
            &["query", "limit", "mode", "results", "usage_hints"],
            ""
        )
        .is_empty()
    );
    assert!(validate_type_at(&json, "results", JsonType::Array).is_empty());
}

#[test]
fn e2e_robot_search_min_score_filters_and_echoes_threshold() {
    let all = run_robot(
        &[
            "--robot-search",
            "--search",
            "github database",
            "--search-limit",
            "50",
        ],
        COMPLEX_FIXTURE,
    );
    assert!(
        all.get("min_score").is_none(),
        "min_score only appears when set: {all}"
    );
    let all_count = all["results"].as_array().expect("results array").len();
    assert!(
        all_count > 0,
        "fixture should partially match the query: {all}"
    );

    let strict = run_robot(
        &[
            "--robot-search",
            "--search",
            "github database",
            "--search-limit",
            "50",
            "--search-min-score",
            "0.9",
        ],
        COMPLEX_FIXTURE,
    );
    assert_eq!(strict["min_score"], 0.9);
    let strict_count = strict["results"].as_array().expect("results array").len();
    assert!(
        strict_count < all_count,
        "a high similarity floor must drop partial matches ({strict_count} vs {all_count})"
    );
}

#[test]
fn e2e_robot_search_min_score_rejects_out_of_range_values() {
    for bad in ["1.5", "-2", "nan", "abc"] {
        let output = bvr()
            .args([
                "--robot-search",
                "--search",
                "parity",
                "--search-min-score",
                bad,
            ])
            .arg("--beads-file")
            .arg(COMPLEX_FIXTURE)
            .output()
            .expect("run bvr");
        assert_eq!(output.status.code(), Some(2), "{bad} should be rejected");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("invalid --search-min-score"),
            "stderr should explain the rejection for {bad}"
        );
    }
}

#[test]
fn e2e_invalid_id_pattern_exits_with_usage_error() {
    let output = bvr()
        .args(["--robot-history", "--id-pattern", "bh-("])
        .arg("--beads-file")
        .arg(FIXTURE)
        .output()
        .expect("run bvr");
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("Invalid --id-pattern"));
}

#[test]
fn e2e_robot_search_hybrid_without_lexical_match_returns_no_results() {
    let json = run_robot(
        &[
            "--robot-search",
            "--search",
            "zzzznotfound",
            "--search-mode",
            "hybrid",
            "--search-limit",
            "5",
        ],
        FIXTURE,
    );
    assert_valid_envelope(&json);
    let results = json["results"].as_array().expect("results array");
    assert!(
        results.is_empty(),
        "hybrid search should not return unrelated issues when the query has no lexical matches: {json}"
    );
}

#[test]
fn e2e_robot_search_honors_search_preset_env() {
    let output = bvr()
        .env("BV_SEARCH_PRESET", "text-only")
        .args([
            "--robot-search",
            "--search",
            "parity",
            "--search-mode",
            "hybrid",
            "--beads-file",
            COMPLEX_FIXTURE,
        ])
        .output()
        .expect("failed to execute bvr");
    assert!(
        output.status.success(),
        "env-driven search preset failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let json: Value = serde_json::from_slice(&output.stdout).expect("search json payload");
    assert_valid_envelope(&json);
    assert_eq!(json["preset"], "text-only");
    assert_eq!(json["weights"]["text"], 1.0);
    assert_eq!(json["weights"]["pagerank"], 0.0);
}

#[test]
fn e2e_robot_label_health() {
    let json = run_robot(&["--robot-label-health"], COMPLEX_FIXTURE);
    assert_valid_envelope(&json);
    assert!(validate_fields(&json, &["analysis_config", "results", "usage_hints"], "").is_empty());
}

#[test]
fn e2e_robot_label_flow() {
    let json = run_robot(&["--robot-label-flow"], COMPLEX_FIXTURE);
    assert_valid_envelope(&json);
    assert!(validate_fields(&json, &["analysis_config", "flow", "usage_hints"], "").is_empty());
}

#[test]
fn e2e_robot_label_attention() {
    let json = run_robot(
        &["--robot-label-attention", "--attention-limit", "3"],
        COMPLEX_FIXTURE,
    );
    assert_valid_envelope(&json);
    assert!(
        validate_fields(
            &json,
            &["limit", "labels", "total_labels", "usage_hints"],
            ""
        )
        .is_empty()
    );
}

#[test]
fn e2e_robot_recipes() {
    let json = run_robot(&["--robot-recipes"], FIXTURE);
    assert!(validate_fields(&json, &["generated_at", "output_format", "version"], "").is_empty());
    assert!(validate_fields(&json, &["recipes"], "").is_empty());
    assert!(validate_type_at(&json, "recipes", JsonType::Array).is_empty());
}

#[test]
fn e2e_profile_startup_human() {
    let output = bvr()
        .args(["--profile-startup"])
        .arg("--beads-file")
        .arg(FIXTURE)
        .output()
        .expect("failed to execute");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Startup Profile"),
        "human profile should contain header"
    );
    assert!(
        stdout.contains("Load JSONL"),
        "human profile should contain timing phases"
    );
}

#[test]
fn e2e_profile_startup_json() {
    let json = run_robot(&["--profile-startup", "--profile-json"], FIXTURE);
    assert!(validate_fields(&json, &["generated_at", "data_hash", "profile"], "").is_empty());
    let profile = &json["profile"];
    assert!(
        validate_fields(
            profile,
            &[
                "node_count",
                "edge_count",
                "density",
                "load_jsonl",
                "build_graph",
                "total"
            ],
            "profile"
        )
        .is_empty()
    );
    assert!(validate_type_at(&json, "recommendations", JsonType::Array).is_empty());
}

#[test]
fn e2e_robot_help() {
    let output = bvr()
        .arg("--robot-help")
        .arg("--beads-file")
        .arg(FIXTURE)
        .output()
        .expect("failed to execute");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.is_empty(), "robot-help should produce output");
}

#[test]
fn e2e_robot_docs() {
    // robot-docs requires a valid topic argument
    let json = run_robot(&["--robot-docs", "guide"], FIXTURE);
    assert!(validate_fields(&json, &["generated_at", "topic", "guide"], "").is_empty());
}

#[test]
fn e2e_robot_schema() {
    let json = run_robot(&["--robot-schema"], FIXTURE);
    assert!(validate_fields(&json, &["schema_version", "commands"], "").is_empty());
}

// =========================================================================
// Robot commands: causal / file-intel / blocker-chain / correlation
// =========================================================================

#[test]
fn e2e_robot_blocker_chain() {
    let json = run_robot(&["--robot-blocker-chain", "bd-101"], COMPLEX_FIXTURE);
    assert_valid_envelope(&json);
    assert!(
        validate_fields(
            &json,
            &[
                "target_id",
                "chain_length",
                "is_blocked",
                "has_cycle",
                "root_blockers"
            ],
            ""
        )
        .is_empty()
    );
}

#[test]
fn e2e_robot_causality() {
    let json = run_robot(&["--robot-causality", "bd-101"], COMPLEX_FIXTURE);
    assert_valid_envelope(&json);
    assert!(validate_fields(&json, &["chain", "insights"], "").is_empty());
    // chain and insights are objects, not arrays
    assert!(validate_type_at(&json, "chain", JsonType::Object).is_empty());
    assert!(validate_type_at(&json, "insights", JsonType::Object).is_empty());
}

#[test]
fn e2e_robot_file_beads() {
    let json = run_robot(&["--robot-file-beads", "src/main.rs"], COMPLEX_FIXTURE);
    assert_valid_envelope(&json);
    assert!(
        validate_fields(
            &json,
            &["file_path", "total_beads", "open_beads", "closed_beads"],
            ""
        )
        .is_empty()
    );
}

#[test]
fn e2e_robot_impact() {
    let json = run_robot(&["--robot-impact", "bd-101"], COMPLEX_FIXTURE);
    assert_valid_envelope(&json);
    assert!(
        validate_fields(
            &json,
            &[
                "risk_level",
                "risk_score",
                "summary",
                "files",
                "affected_beads"
            ],
            ""
        )
        .is_empty()
    );
}

#[test]
fn e2e_robot_file_relations() {
    let json = run_robot(&["--robot-file-relations", "src/main.rs"], COMPLEX_FIXTURE);
    assert_valid_envelope(&json);
    assert!(
        validate_fields(
            &json,
            &["source_file", "related_files", "total_commits_for_source"],
            ""
        )
        .is_empty()
    );
}

#[test]
fn e2e_robot_explain_correlation_rejects_invalid_format() {
    let output = bvr()
        .args(["--robot-explain-correlation", "INVALID"])
        .arg("--beads-file")
        .arg(COMPLEX_FIXTURE)
        .output()
        .expect("failed to execute");
    assert!(
        !output.status.success(),
        "explain-correlation should reject arguments without SHA:beadID format"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let combined = format!("{stderr}{stdout}");
    assert!(
        combined.contains("SHA:beadID") || combined.contains("Expected format"),
        "should mention expected format: stderr={stderr} stdout={stdout}"
    );
}

#[test]
fn e2e_robot_confirm_correlation_rejects_invalid_format() {
    let output = bvr()
        .args(["--robot-confirm-correlation", "INVALID"])
        .arg("--beads-file")
        .arg(COMPLEX_FIXTURE)
        .output()
        .expect("failed to execute");
    assert!(
        !output.status.success(),
        "confirm-correlation should reject arguments without SHA:beadID format"
    );
}

#[test]
fn e2e_robot_reject_correlation_rejects_invalid_format() {
    let output = bvr()
        .args(["--robot-reject-correlation", "INVALID"])
        .arg("--beads-file")
        .arg(COMPLEX_FIXTURE)
        .output()
        .expect("failed to execute");
    assert!(
        !output.status.success(),
        "reject-correlation should reject arguments without SHA:beadID format"
    );
}

// =========================================================================
// Debug-render TUI e2e
// =========================================================================

#[test]
fn e2e_debug_render_all_views() {
    for view in ["main", "board", "insights", "graph", "history"] {
        let args = vec![
            "--debug-render".to_string(),
            view.to_string(),
            "--debug-width".to_string(),
            "100".to_string(),
            "--debug-height".to_string(),
            "30".to_string(),
        ];
        let output = run_bvr_with_artifacts(
            &args,
            FIXTURE,
            &format!("debug-render-view-{view}-w100-h30"),
        );
        assert!(
            output.status.success(),
            "debug-render {view} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            !stdout.trim().is_empty(),
            "debug-render {view} should produce output"
        );
    }
}

#[test]
fn e2e_debug_render_narrow_and_wide() {
    for width in [40, 80, 120, 180] {
        let args = vec![
            "--debug-render".to_string(),
            "main".to_string(),
            "--debug-width".to_string(),
            width.to_string(),
            "--debug-height".to_string(),
            "20".to_string(),
        ];
        let output =
            run_bvr_with_artifacts(&args, FIXTURE, &format!("debug-render-main-width-{width}"));
        assert!(
            output.status.success(),
            "debug-render at width {width} failed"
        );
    }
}

// =========================================================================
// Export e2e
// =========================================================================

#[test]
fn e2e_export_md() {
    let tmp = tempfile::tempdir().unwrap();
    let md_path = tmp.path().join("export.md");
    let output = bvr()
        .args(["--export-md", md_path.to_str().unwrap(), "--no-hooks"])
        .arg("--beads-file")
        .arg(FIXTURE)
        .output()
        .expect("failed to execute");
    assert!(output.status.success());
    assert!(md_path.exists(), "export-md should create the file");
    let content = std::fs::read_to_string(&md_path).unwrap();
    assert!(
        content.contains("# "),
        "md export should contain markdown headers"
    );
}

#[test]
fn e2e_priority_brief() {
    let tmp = tempfile::tempdir().unwrap();
    let brief_path = tmp.path().join("brief.md");
    let output = bvr()
        .args(["--priority-brief", brief_path.to_str().unwrap()])
        .arg("--beads-file")
        .arg(FIXTURE)
        .output()
        .expect("failed to execute");
    assert!(output.status.success());
    assert!(brief_path.exists(), "priority-brief should create the file");
    let content = std::fs::read_to_string(&brief_path).unwrap();
    assert!(content.contains("Priority Brief"));
}

#[test]
fn e2e_agent_brief() {
    let tmp = tempfile::tempdir().unwrap();
    let output = bvr()
        .args(["--agent-brief", tmp.path().to_str().unwrap()])
        .arg("--beads-file")
        .arg(FIXTURE)
        .output()
        .expect("failed to execute");
    assert!(output.status.success());
    assert!(tmp.path().join("brief.md").exists());
    assert!(tmp.path().join("triage.json").exists());
    assert!(tmp.path().join("meta.json").exists());
}

// =========================================================================
// Error handling e2e
// =========================================================================

#[test]
fn e2e_missing_beads_file_errors_gracefully() {
    let output = bvr()
        .arg("--robot-triage")
        .arg("--beads-file")
        .arg("/nonexistent/path.jsonl")
        .output()
        .expect("failed to execute");
    assert!(!output.status.success(), "should fail for missing file");
}

#[test]
fn e2e_debug_render_unknown_view_errors() {
    let output = bvr()
        .args(["--debug-render", "nonexistent"])
        .arg("--beads-file")
        .arg(FIXTURE)
        .output()
        .expect("failed to execute");
    assert!(!output.status.success());
}

// =========================================================================
// Cross-fixture consistency
// =========================================================================

#[test]
fn e2e_all_fixtures_produce_valid_triage() {
    let fixtures = [
        "tests/testdata/minimal.jsonl",
        "tests/testdata/single_issue.jsonl",
        "tests/testdata/all_closed.jsonl",
        "tests/testdata/synthetic_complex.jsonl",
    ];
    for fixture in &fixtures {
        let json = run_robot(&["--robot-triage"], fixture);
        assert_valid_envelope(&json);
        assert!(
            validate_fields(&json, &["triage"], "").is_empty(),
            "fixture {fixture} failed triage validation"
        );
    }
}

#[test]
fn e2e_empty_fixture_returns_zero_open() {
    let json = run_robot(&["--robot-triage"], "tests/testdata/empty.jsonl");
    assert_valid_envelope(&json);
    let total = json["triage"]["quick_ref"]["total_open"]
        .as_i64()
        .unwrap_or(-1);
    assert_eq!(total, 0, "empty fixture should have 0 open issues");
    assert!(
        json["triage"]["commands"].get("claim_top").is_none(),
        "empty fixture should omit claim_top when there is no recommendation: {json}"
    );
    assert!(
        json["triage"]["commands"].get("show_top").is_none(),
        "empty fixture should omit show_top when there is no recommendation: {json}"
    );
}
