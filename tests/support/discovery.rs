use std::path::PathBuf;

/// Ancestor discovery must not see a checkout surrounding the worker's TMPDIR.
/// Use a real directory outside that tree or fail before reporting a pass.
pub(crate) fn isolated_tempdir() -> tempfile::TempDir {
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
                || ancestor.join(".git").is_file()
        }) {
            continue;
        }
        if let Ok(dir) = tempfile::tempdir_in(candidate) {
            return dir;
        }
    }
    panic!("set RUNNER_TEMP to a writable directory outside any Beads workspace or worktree");
}
