//! Spawning vendor CLIs under ADR 0004: null stdin, captured output, hard timeout then kill.

use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Captured result of a finished command.
#[derive(Debug, Clone)]
pub struct CommandOutput {
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunError {
    NotFound,
    Timeout(Duration),
    Spawn(String),
}

/// Runs a program to completion. Injectable so tests never start the real `claude`/`agy`.
pub trait CommandRunner: Send + Sync {
    fn run(
        &self,
        program: &str,
        args: &[&str],
        timeout: Duration,
    ) -> Result<CommandOutput, RunError>;

    fn run_with_env(
        &self,
        program: &str,
        args: &[&str],
        _env: &[(&str, &str)],
        timeout: Duration,
    ) -> Result<CommandOutput, RunError> {
        self.run(program, args, timeout)
    }

    fn run_with_stdin(
        &self,
        program: &str,
        args: &[&str],
        stdin: &[u8],
        timeout: Duration,
    ) -> Result<CommandOutput, RunError> {
        let _ = stdin;
        self.run(program, args, timeout)
    }
}

/// Runner that really spawns the process.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemRunner;

fn drain<R: Read + Send + 'static>(pipe: Option<R>) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    })
}

/// A vendor CLI that thinks it is signed out tries to open a browser. Without a display, with a
/// no-op `BROWSER` and a generic desktop (so `xdg-open` honours `BROWSER`), it can't.
const NO_BROWSER_ENV: [(&str, &str); 2] =
    [("BROWSER", "true"), ("XDG_CURRENT_DESKTOP", "X-Generic")];
const DISPLAY_ENV: [&str; 2] = ["DISPLAY", "WAYLAND_DISPLAY"];

/// Start the child in its own process group, so a timeout can kill everything it spawned, and
/// have the kernel kill it if toktop dies first.
fn isolate(command: &mut Command) {
    command.process_group(0);
    // SAFETY: `prctl` is async-signal-safe and touches no memory of the forked process.
    unsafe {
        command.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
}

fn kill_group(child: &mut Child) {
    if let Ok(group) = libc::pid_t::try_from(child.id()) {
        // SAFETY: plain syscall; the group is the one `isolate` created for this child.
        unsafe { libc::killpg(group, libc::SIGKILL) };
    }
    let _ = child.wait();
}

/// A sign-in link in the output: the command was waiting for someone to log in.
fn has_sign_in_link(text: &str) -> bool {
    text.contains("https://") && text.contains("/oauth")
}

/// What a killed command had printed. A process that left the group can keep a pipe open, so
/// the wait for the readers is bounded.
fn drained(
    stdout: thread::JoinHandle<String>,
    stderr: thread::JoinHandle<String>,
) -> CommandOutput {
    for _ in 0..25 {
        if stdout.is_finished() && stderr.is_finished() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let collect = |handle: thread::JoinHandle<String>| {
        if handle.is_finished() {
            handle.join().unwrap_or_default()
        } else {
            String::new()
        }
    };
    CommandOutput {
        status: None,
        stdout: collect(stdout),
        stderr: collect(stderr),
    }
}

fn run_process(
    program: &str,
    args: &[&str],
    env: &[(&str, &str)],
    stdin: Option<&[u8]>,
    timeout: Duration,
) -> Result<CommandOutput, RunError> {
    let mut command = Command::new(program);
    command
        .args(args)
        .envs(env.iter().copied())
        .envs(NO_BROWSER_ENV)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in DISPLAY_ENV {
        command.env_remove(name);
    }
    isolate(&mut command);
    let mut child = command.spawn().map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => RunError::NotFound,
        _ => RunError::Spawn(err.to_string()),
    })?;
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    if let Some(bytes) = stdin {
        if let Some(mut pipe) = child.stdin.take() {
            let _ = pipe.write_all(bytes);
        }
    }

    let deadline = Instant::now() + timeout;
    let status: ExitStatus = loop {
        match child.try_wait() {
            Ok(Some(status)) if stdout.is_finished() && stderr.is_finished() => break status,
            Ok(_) if Instant::now() >= deadline => {
                kill_group(&mut child);
                let output = drained(stdout, stderr);
                return if has_sign_in_link(&output.stdout) || has_sign_in_link(&output.stderr) {
                    Ok(output)
                } else {
                    Err(RunError::Timeout(timeout))
                };
            }
            Ok(_) => thread::sleep(Duration::from_millis(20)),
            Err(err) => {
                kill_group(&mut child);
                return Err(RunError::Spawn(err.to_string()));
            }
        }
    };
    Ok(CommandOutput {
        status: status.code(),
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

impl CommandRunner for SystemRunner {
    fn run(
        &self,
        program: &str,
        args: &[&str],
        timeout: Duration,
    ) -> Result<CommandOutput, RunError> {
        run_process(program, args, &[], None, timeout)
    }

    fn run_with_env(
        &self,
        program: &str,
        args: &[&str],
        env: &[(&str, &str)],
        timeout: Duration,
    ) -> Result<CommandOutput, RunError> {
        run_process(program, args, env, None, timeout)
    }

    fn run_with_stdin(
        &self,
        program: &str,
        args: &[&str],
        stdin: &[u8],
        timeout: Duration,
    ) -> Result<CommandOutput, RunError> {
        run_process(program, args, &[], Some(stdin), timeout)
    }
}
