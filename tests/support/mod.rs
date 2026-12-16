use assert_cmd::Command;

/// Start with bvr's default output format. Individual tests can still opt into
/// either environment variable or pass an explicit --format to the child.
pub fn bvr() -> Command {
    let binary = std::env::var_os("CARGO_BIN_EXE_bvr").expect("CARGO_BIN_EXE_bvr");
    let mut command = Command::new(binary);
    command
        .env_remove("BV_OUTPUT_FORMAT")
        .env_remove("TOON_DEFAULT_FORMAT");
    command
}
