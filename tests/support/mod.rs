use std::process::Command;

/// A fixture, not the developer's tracker or output settings, supplies the
/// defaults. Tests of precedence set their overrides on this child afterwards.
pub fn bvr_process() -> Command {
    let binary = std::env::var_os("CARGO_BIN_EXE_bvr").expect("CARGO_BIN_EXE_bvr");
    let mut command = Command::new(binary);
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

pub fn bvr() -> assert_cmd::Command {
    assert_cmd::Command::from_std(bvr_process())
}
