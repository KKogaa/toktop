use std::fs;
use std::path::Path;

use toktop::cli::{summary_at, write_table};
use toktop::pricing::{builtin_price, CostEstimate};
use toktop::sources::Roots;
use toktop::usage::{UsageTotals, Window};

const NOW_MS: i64 = 1_767_225_600_000; // 2026-01-01T00:00:00Z
const TS: &str = "2025-12-31T22:00:00.000Z";

fn tokens(input: u64, output: u64, cache_read: u64, cache_write: u64) -> UsageTotals {
    UsageTotals {
        input,
        output,
        cache_read,
        cache_write,
    }
}

fn claude_line(id: &str, model: &str, t: UsageTotals) -> String {
    serde_json::json!({
        "type": "assistant",
        "timestamp": TS,
        "cwd": "/workspace/demo",
        "sessionId": "s-1",
        "requestId": format!("req-{id}"),
        "message": {
            "id": format!("msg-{id}"),
            "model": model,
            "usage": {
                "input_tokens": t.input,
                "output_tokens": t.output,
                "cache_read_input_tokens": t.cache_read,
                "cache_creation_input_tokens": t.cache_write
            }
        }
    })
    .to_string()
}

fn write_fixture(home: &Path) {
    let dir = home.join(".claude/projects/demo-app");
    fs::create_dir_all(&dir).unwrap();
    let lines = [
        claude_line(
            "1",
            "claude-opus-5-5",
            tokens(1_000_000, 2_000_000, 3_000_000, 4_000_000),
        ),
        claude_line("2", "mystery-model-1", tokens(500, 500, 0, 0)),
    ];
    fs::write(dir.join("s-1.jsonl"), lines.join("\n") + "\n").unwrap();
}

fn report_text(window: Option<Window>) -> String {
    let home = tempfile::tempdir().unwrap();
    write_fixture(home.path());
    let report = summary_at(
        &Roots {
            home: home.path().to_path_buf(),
        },
        window,
        NOW_MS,
    );
    let mut out = Vec::new();
    write_table(&mut out, &report).unwrap();
    String::from_utf8(out).unwrap()
}

fn line_with<'a>(text: &'a str, needle: &str) -> &'a str {
    text.lines()
        .find(|l| l.trim_start().starts_with(needle))
        .unwrap_or_else(|| panic!("no line starting with {needle:?} in:\n{text}"))
}

#[test]
fn each_token_kind_is_charged_at_its_own_rate() {
    let opus = builtin_price("claude-opus-5-5").unwrap();
    // $4 in, $20 out, $0.20 cache read, $5 cache write per million tokens.
    let cost = opus.cost_usd(&tokens(1_000_000, 2_000_000, 3_000_000, 4_000_000));
    assert!((cost - (4.0 + 40.0 + 0.6 + 20.0)).abs() < 1e-9, "{cost}");
    assert_eq!(opus.cost_usd(&tokens(0, 0, 0, 1_000_000)), 5.0);
    assert_eq!(opus.cost_usd(&tokens(0, 0, 1_000_000, 0)), 0.2);
}

#[test]
fn unpriced_models_are_left_out_of_the_estimate() {
    let mut estimate = CostEstimate::default();
    let priced = estimate.add("claude-sonnet-4-6", &tokens(1_000_000, 0, 0, 0));
    let unpriced = estimate.add("zai-coding-plan/glm-4.5", &tokens(1_000_000, 0, 0, 0));
    assert_eq!(priced, Some(3.0));
    assert_eq!(unpriced, None);
    assert_eq!(estimate.usd, 3.0);
    assert!(estimate.unpriced.contains("zai-coding-plan/glm-4.5"));
}

#[test]
fn report_shows_estimated_cost_per_model_and_window() {
    let text = report_text(Some(Window::H5));

    let opus = line_with(&text, "claude-opus-5-5");
    assert!(opus.ends_with("est. cost     $64.60"), "{opus}");
    let mystery = line_with(&text, "mystery-model-1");
    assert!(mystery.ends_with("est. cost        n/a"), "{mystery}");

    let window = line_with(&text, "5h");
    assert!(
        window.ends_with("est. cost     $64.60 (excludes 1 unpriced)"),
        "{window}"
    );

    let note = line_with(&text, "note:");
    assert!(note.contains("estimate"), "{note}");
    assert!(note.contains("n/a"), "{note}");
    assert!(note.ends_with("mystery-model-1"), "{note}");
    assert!(
        !text.contains("$0.00"),
        "unpriced must never show $0:\n{text}"
    );
}

#[test]
fn default_report_prices_the_window_the_model_rows_cover() {
    let text = report_text(None);
    assert!(
        line_with(&text, "all ").contains("est. cost     $64.60"),
        "{text}"
    );
    assert!(!line_with(&text, "5h").contains("est. cost"), "{text}");
}

#[test]
fn no_note_when_every_model_is_priced() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".claude/projects/demo-app");
    fs::create_dir_all(&dir).unwrap();
    let line = claude_line("1", "claude-haiku-4-5-20251001", tokens(1_000_000, 0, 0, 0));
    fs::write(dir.join("s-1.jsonl"), line + "\n").unwrap();
    let report = summary_at(
        &Roots {
            home: home.path().to_path_buf(),
        },
        Some(Window::All),
        NOW_MS,
    );
    let mut out = Vec::new();
    write_table(&mut out, &report).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(
        line_with(&text, "all").ends_with("est. cost      $1.00"),
        "{text}"
    );
    assert!(!text.contains("note:"), "{text}");
}
