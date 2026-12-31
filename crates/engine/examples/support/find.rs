//! Where the stand-ins (`examples/fake-*.rs`) are, for the tests that run them. `cargo test` builds
//! them; asking cargo again costs little and means that `--test one` or `--lib` never runs a missing or
//! an old one, and that no target folder has to be guessed.

use std::process::{Command, Stdio};
use std::sync::OnceLock;

use serde_json::Value;

const FAKES: [&str; 3] = ["fake-acp-agent", "fake-claude", "fake-claude-login"];

pub fn fake(name: &str) -> String {
    static BUILT: OnceLock<Vec<(String, String)>> = OnceLock::new();
    let built = BUILT.get_or_init(build);
    let found = built.iter().find(|(built, _)| built == name);
    found.unwrap_or_else(|| panic!("no fake {name}")).1.clone()
}

fn build() -> Vec<(String, String)> {
    let mut cargo = Command::new(env!("CARGO"));
    // What cargo told this test about its package: passed on, build scripts that watch these
    // (ring's) would be rebuilt, and again by the next command outside.
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy();
        let ours = [
            "CARGO_PKG_",
            "CARGO_MANIFEST_",
            "CARGO_CRATE_",
            "CARGO_BIN_",
        ];
        if ours.iter().any(|prefix| name.starts_with(prefix)) || name == "OUT_DIR" {
            cargo.env_remove(&*name);
        }
    }
    cargo.args(["build", "--message-format=json-render-diagnostics"]);
    cargo.args([
        "--manifest-path",
        concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"),
    ]);
    for name in FAKES {
        cargo.args(["--example", name]);
    }
    if !cfg!(debug_assertions) {
        cargo.arg("--release");
    }
    let done = cargo.stderr(Stdio::inherit()).output().expect("cargo");
    assert!(done.status.success(), "the fakes did not build");
    String::from_utf8_lossy(&done.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|message| message["reason"] == "compiler-artifact")
        .filter_map(|message| {
            let name = message["target"]["name"].as_str()?.to_owned();
            Some((name, message["executable"].as_str()?.to_owned()))
        })
        .collect()
}
