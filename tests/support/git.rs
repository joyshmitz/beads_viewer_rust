use std::ffi::OsStr;
use std::process::Command;

/// Keep fixture writes and reads in the repository selected by the test.
/// A Git hook can pass its own index, object store and worktree to children.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    let mut child = Command::new(program);
    for key in [
        "GIT_DIR",
        "GIT_COMMON_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
        "GIT_PREFIX",
        "GIT_CONFIG",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CEILING_DIRECTORIES",
        "GIT_TEMPLATE_DIR",
    ] {
        child.env_remove(key);
    }
    let empty_config = if cfg!(windows) { "NUL" } else { "/dev/null" };
    child
        .env("GIT_CONFIG_GLOBAL", empty_config)
        .env("GIT_CONFIG_NOSYSTEM", "1");
    child
}
