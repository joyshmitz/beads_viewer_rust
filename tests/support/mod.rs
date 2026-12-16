use std::process::Command;

pub mod git;

/// Start with fixture defaults. Tests of precedence set overrides afterwards.
pub fn fixture_process(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = git::command(program);
    for key in [
        "BEADS_DB",
        "BEADS_DIR",
        "BD_DB",
        "BV_DATA_SOURCE",
        "BV_OUTPUT_FORMAT",
        "BV_PRETTY_JSON",
        "TOON_DEFAULT_FORMAT",
        "TOON_INDENT",
        "TOON_KEY_FOLDING",
        "TOON_STATS",
        "BVR_ECONOMICS_OVERLAY",
    ] {
        command.env_remove(key);
    }
    command
}

pub fn bvr_process() -> Command {
    fixture_process(std::env::var_os("CARGO_BIN_EXE_bvr").expect("CARGO_BIN_EXE_bvr"))
}

pub fn bvr() -> assert_cmd::Command {
    assert_cmd::Command::from_std(bvr_process())
}
