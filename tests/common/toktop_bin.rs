//! The only way tests start the `toktop` binary: with a `PATH` that holds no vendor CLI, so a
//! regression that spawns one fails instead of reaching the real `agy`, `claude` or `gh`.

use std::process::Command;

pub fn toktop() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_toktop"));
    command.env("PATH", "/nonexistent-toktop-test-path");
    command
}
