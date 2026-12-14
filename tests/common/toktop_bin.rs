use std::process::Command;

pub fn toktop() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_toktop"));
    command.env("PATH", "/nonexistent-toktop-test-path");
    command
}
