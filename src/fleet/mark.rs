//! Shell runner for `fleet-route mark`. toktop never writes `fleet-route.json` itself (ADR 0003).

use std::ffi::OsString;
use std::fmt;
use std::io;
use std::process::{Command, Stdio};

/// Target state passed to `fleet-route mark <target> <state>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkState {
    Exhausted,
    Ok,
}

impl MarkState {
    pub const fn as_arg(self) -> &'static str {
        match self {
            Self::Exhausted => "exhausted",
            Self::Ok => "ok",
        }
    }
}

impl fmt::Display for MarkState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_arg())
    }
}

/// A `fleet-route mark <target> <state>` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkCommand {
    /// Harness (`opencode`) or harness pool (`agy:gemini`).
    pub target: String,
    pub state: MarkState,
}

impl MarkCommand {
    pub fn args(&self) -> [&str; 3] {
        ["mark", &self.target, self.state.as_arg()]
    }

    pub fn display_command(&self) -> String {
        format!("fleet-route mark {} {}", self.target, self.state)
    }
}

/// Failure running `fleet-route mark`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkError {
    NotFound,
    Spawn(String),
    Failed { code: Option<i32>, detail: String },
}

impl fmt::Display for MarkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("fleet-route not found on PATH"),
            Self::Spawn(err) => write!(f, "could not run fleet-route: {err}"),
            Self::Failed { code, detail } => {
                if !detail.is_empty() {
                    f.write_str(detail)
                } else if let Some(code) = code {
                    write!(f, "fleet-route mark exited with status {code}")
                } else {
                    f.write_str("fleet-route mark terminated by signal")
                }
            }
        }
    }
}

impl std::error::Error for MarkError {}

/// Executes a `fleet-route mark` command. Injectable so tests never invoke the real binary.
pub trait MarkRunner {
    fn run(&self, cmd: &MarkCommand) -> Result<String, MarkError>;
}

/// Runs `fleet-route` (or a configured executable path) via `std::process::Command`.
#[derive(Debug, Clone)]
pub struct SystemMarkRunner {
    program: OsString,
}

impl Default for SystemMarkRunner {
    fn default() -> Self {
        Self::new("fleet-route")
    }
}

impl SystemMarkRunner {
    pub fn new(program: impl Into<OsString>) -> Self {
        Self {
            program: program.into(),
        }
    }
}

impl MarkRunner for SystemMarkRunner {
    fn run(&self, cmd: &MarkCommand) -> Result<String, MarkError> {
        let output = Command::new(&self.program)
            .args(cmd.args())
            .stdin(Stdio::null())
            .output()
            .map_err(|err| {
                if err.kind() == io::ErrorKind::NotFound {
                    MarkError::NotFound
                } else {
                    MarkError::Spawn(err.to_string())
                }
            })?;

        if output.status.success() {
            let stdout = first_non_empty_line(&output.stdout);
            Ok(stdout.unwrap_or_else(|| format!("{}: {}", cmd.target, cmd.state)))
        } else {
            let detail = first_non_empty_line(&output.stderr)
                .or_else(|| first_non_empty_line(&output.stdout))
                .unwrap_or_default();
            Err(MarkError::Failed {
                code: output.status.code(),
                detail,
            })
        }
    }
}

fn first_non_empty_line(bytes: &[u8]) -> Option<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}
