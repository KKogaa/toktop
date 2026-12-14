#[path = "common/toktop_bin.rs"]
mod toktop_bin;

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use ratatui::backend::TestBackend;
use ratatui::Terminal;
use toktop::pricing::{builtin_price, resolve_config_path, Prices};
use toktop::sources::Roots;
use toktop::tui::models;
use toktop::usage::Window;

const NEON: &str = r#"
# Override a subscription plan alias.
[[price]]
model = "gemini-4-neon-*"
input = 1.25
output = 10
cache_read = 0.125
cache_write = 1.5

[[price]]
model = "claude-opus-5-5"
input = 9.0
output = 20.0
cache_read = 0.2
cache_write = 5.0
"#;

const BROKEN: &str = "[[price]]\nmodel = \"gemini-4-neon-*\"\ninput = 1.25\noutput = = 10\n";

fn write(dir: &Path, text: &str) -> PathBuf {
    let path = dir.join("pricing.toml");
    fs::write(&path, text).unwrap();
    path
}

#[test]
fn missing_file_means_builtin_prices_and_no_notice() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pricing.toml");
    assert_eq!(Prices::load(&path), Ok(Prices::builtin()));
    assert_eq!(Prices::load_or_builtin(&path), (Prices::builtin(), None));
}

#[test]
fn valid_file_prices_aliases_and_overrides_builtins() {
    let dir = tempfile::tempdir().unwrap();
    let prices = Prices::load(&write(dir.path(), NEON)).unwrap();

    let neon = prices.price("gemini-4-neon-preview").unwrap();
    assert_eq!(
        (neon.input, neon.output, neon.cache_read, neon.cache_write),
        (1.25, 10.0, 0.125, 1.5)
    );
    assert_eq!(prices.price("claude-opus-5-5-high").unwrap().input, 9.0);
    assert_eq!(
        prices.price("claude-sonnet-4-6"),
        builtin_price("claude-sonnet-4-6")
    );
    assert_eq!(
        prices.price("gemini-4-hydrogen-low"),
        builtin_price("gemini-4-hydrogen")
    );
}

#[test]
fn syntax_error_reports_path_and_line_and_falls_back_to_builtins() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), BROKEN);

    let err = Prices::load(&path).unwrap_err();
    assert_eq!(err.line, Some(4));
    let text = err.to_string();
    assert!(!text.contains('\n'), "one line: {text}");
    assert!(
        text.starts_with(&format!("{}:4: ", path.display())),
        "{text}"
    );

    let (prices, notice) = Prices::load_or_builtin(&path);
    assert_eq!(prices, Prices::builtin());
    assert_eq!(
        prices.price("gemini-4-neon-preview"),
        builtin_price("gemini-4-neon")
    );
    let notice = notice.unwrap();
    assert!(notice.starts_with(&text), "{notice}");
    assert!(notice.ends_with("using built-in prices"), "{notice}");
}

#[test]
fn invalid_entries_are_rejected_on_their_line() {
    let dir = tempfile::tempdir().unwrap();
    let cases = [
        // A missing rate points at the entry.
        (
            "[[price]]\nmodel = \"x-*\"\ninput = 1\noutput = 1\ncache_read = 1\n",
            1,
            "cache_write",
        ),
        (
            "[[price]]\nmodel = \"x-*\"\ninput = 1\noutput = -2\ncache_read = 1\ncache_write = 1\n",
            4,
            "output must be a non-negative number",
        ),
        (
            "[[price]]\nmodel = \"\"\ninput = 1\noutput = 1\ncache_read = 1\ncache_write = 1\n",
            2,
            "empty model pattern",
        ),
        (
            "[[price]]\nmodel = \"x-*\"\ninput = 1\noutput = 1\ncache_read = 1\ncache_write = 1\ncache = 2\n",
            7,
            "cache",
        ),
        ("[[prices]]\nmodel = \"x-*\"\n", 1, "prices"),
        (
            "[[price]]\nmodel = \"x-*\"\ninput = nan\noutput = 1\ncache_read = 1\ncache_write = 1\n",
            3,
            "input must be a non-negative number",
        ),
        (
            "[[price]]\nmodel = \"x-*\"\ninput = 1\noutput = 1\ncache_read = 1\ncache_write = inf\n",
            6,
            "cache_write must be a non-negative number",
        ),
    ];
    for (text, line, message) in cases {
        let err = Prices::load(&write(dir.path(), text)).unwrap_err();
        assert_eq!(err.line, Some(line), "{err}");
        assert!(err.message.contains(message), "{err}");
    }
}

#[test]
fn config_path_is_xdg_aware_and_resolved_from_roots() {
    let roots = Roots {
        home: PathBuf::from("/synthetic-home"),
    };
    assert_eq!(
        resolve_config_path(&roots, None),
        PathBuf::from("/synthetic-home/.config/toktop/pricing.toml")
    );
    assert_eq!(
        resolve_config_path(&roots, Some(OsString::new())),
        PathBuf::from("/synthetic-home/.config/toktop/pricing.toml")
    );
    assert_eq!(
        resolve_config_path(&roots, Some(OsString::from("/xdg"))),
        PathBuf::from("/xdg/toktop/pricing.toml")
    );
}

/// One agy-free Claude Code session using a plan alias and a built-in model.
fn write_home(home: &Path) {
    let dir = home.join(".claude/projects/demo-app");
    fs::create_dir_all(&dir).unwrap();
    let line = |id: &str, model: &str| {
        serde_json::json!({
            "type": "assistant",
            "timestamp": "2020-01-01T00:00:00Z",
            "cwd": "/workspace/demo",
            "sessionId": "s-1",
            "requestId": format!("req-{id}"),
            "message": {
                "id": format!("msg-{id}"),
                "model": model,
                "usage": {
                    "input_tokens": 1_000_000,
                    "output_tokens": 0,
                    "cache_read_input_tokens": 2_000_000,
                    "cache_creation_input_tokens": 0
                }
            }
        })
    };
    let lines = format!(
        "{}\n{}\n",
        line("1", "gemini-4-neon-preview"),
        line("2", "claude-sonnet-4-6")
    );
    fs::write(dir.join("session.jsonl"), lines).unwrap();
}

fn run_summary(home: &Path, args: &[&str]) -> Output {
    toktop_bin::toktop()
        .arg("summary")
        .args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("xdg"))
        .output()
        .unwrap()
}

#[test]
fn cli_uses_override_prices_in_the_text_report() {
    let home = tempfile::tempdir().unwrap();
    write_home(home.path());
    fs::create_dir_all(home.path().join("xdg/toktop")).unwrap();
    write(&home.path().join("xdg/toktop"), NEON);

    let output = run_summary(home.path(), &[]);
    assert!(output.status.success());
    assert!(output.stderr.is_empty(), "{:?}", output.stderr);
    let text = String::from_utf8(output.stdout).unwrap();
    let neon = text
        .lines()
        .find(|l| l.trim_start().starts_with("gemini-4-neon-preview"))
        .unwrap();
    // 1M input at $1.25 + 2M cache reads at $0.125; saved 2M x ($1.25 - $0.125).
    assert!(neon.contains("$1.50"), "{text}");
    assert!(neon.contains("$2.25"), "{text}");
    assert!(!text.contains("total excludes"), "{text}");
}

#[test]
fn cli_broken_file_warns_on_stderr_and_keeps_json_stdout_valid() {
    let home = tempfile::tempdir().unwrap();
    write_home(home.path());
    let dir = home.path().join("xdg/toktop");
    fs::create_dir_all(&dir).unwrap();
    let path = write(&dir, BROKEN);

    let output = run_summary(home.path(), &["--json"]);
    assert!(output.status.success());
    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("stdout is one valid JSON document");
    assert_eq!(report["schema_version"], 1);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains(&format!("{}:4: ", path.display())),
        "{stderr}"
    );
    assert!(stderr.contains("using built-in prices"), "{stderr}");

    // The table falls back to the built-in API-equivalent alias price.
    let text = String::from_utf8(run_summary(home.path(), &[]).stdout).unwrap();
    assert!(text.contains("gemini-4-neon-preview"), "{text}");
    assert!(text.contains("$3.30"), "{text}");
    assert!(!text.contains("total excludes"), "{text}");
}

#[test]
fn models_shows_the_pricing_notice() {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let path = write(home.path(), BROKEN);

    // The minimum terminal width: the notice wraps onto a second line instead of clipping.
    let (width, height) = (72, 12);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            models::render_with_pricing(
                frame,
                frame.area(),
                Window::All,
                None,
                &models::ModelsState::default(),
                false,
                &roots,
                &path,
                0,
            )
        })
        .unwrap();
    let screen: String = terminal
        .backend()
        .buffer()
        .content()
        .chunks(usize::from(width))
        .map(|line| {
            let line: String = line.iter().map(|cell| cell.symbol()).collect();
            line.trim_matches(|c: char| c == '│' || c.is_whitespace())
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join(" ");
    assert!(screen.contains("pricing.toml:4: "), "{screen}");
    assert!(screen.contains("using built-in prices"), "{screen}");
    assert!(screen.contains("collecting usage..."), "{screen}");
}
