use std::path::PathBuf;

const SOURCE_ENV: [&str; 4] = ["BEADS_DB", "BEADS_DIR", "BD_DB", "BV_DATA_SOURCE"];

pub fn has_source_override() -> bool {
    SOURCE_ENV.iter().any(|key| std::env::var_os(key).is_some())
}

/// Library and binary unit tests run in-process, so changing their environment
/// would affect unrelated parallel tests. When an override is present, run
/// this one test body in a fresh libtest child before creating any fixtures.
#[track_caller]
pub fn run_with_default_sources() {
    let current = std::thread::current();
    let name = current.name().expect("named libtest test thread");
    let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
    for key in SOURCE_ENV {
        command.env_remove(key);
    }
    let output = command
        .env_remove("RUST_TEST_NOCAPTURE")
        .args(["--exact", name, "--color=never", "--format=pretty"])
        .output()
        .expect("run test without external Beads settings");
    // A name mismatch also exits successfully, with zero tests executed.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success()
            && stdout.contains(&format!("test {name} ... ok"))
            && stdout.contains("test result: ok. 1 passed;"),
        "isolated {name} failed or did not run: {}\n{stdout}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Ancestor discovery must not see a checkout surrounding the worker's TMPDIR.
/// Use a real directory outside that tree or fail before reporting a pass.
pub fn isolated_tempdir() -> tempfile::TempDir {
    let candidates = [
        Some(std::env::temp_dir()),
        std::env::var_os("RUNNER_TEMP").map(PathBuf::from),
        #[cfg(unix)]
        Some(PathBuf::from("/tmp")),
        #[cfg(unix)]
        Some(PathBuf::from("/var/tmp")),
        #[cfg(windows)]
        std::env::var_os("LOCALAPPDATA").map(|dir| PathBuf::from(dir).join("Temp")),
    ];
    for candidate in candidates.into_iter().flatten() {
        if !candidate.is_absolute() {
            continue;
        }
        let Ok(root) = candidate.canonicalize() else {
            continue;
        };
        // Check both sides of any symlink. Keep the original path for git
        // and child processes since canonicalize adds a prefix on Windows.
        let mut ancestors = candidate.ancestors().chain(root.ancestors());
        if ancestors.any(|ancestor| {
            ancestor.join(".beads").is_dir()
                || ancestor.join(".bv").join("workspace.yaml").is_file()
                || ancestor.join(".git").exists()
        }) {
            continue;
        }
        if let Ok(dir) = tempfile::tempdir_in(candidate) {
            return dir;
        }
    }
    panic!("set RUNNER_TEMP to a writable directory outside any Beads workspace or worktree");
}
