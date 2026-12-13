use std::fs;
use std::path::Path;

use toktop::cli::{summary_at, write_table, Summary};
use toktop::pricing::{builtin_price, CostEstimate, Prices};
use toktop::sources::Roots;
use toktop::usage::{UsageTotals, Window};

const NOW_MS: i64 = 1_767_225_600_000; // 2026-01-01T00:00:00Z
const TS_2H_AGO: &str = "2025-12-31T22:00:00.000Z";
const TS_10D_AGO: &str = "2025-12-22T00:00:00.000Z";
const TS_40D_AGO: &str = "2025-11-22T00:00:00.000Z";

fn tokens(input: u64, output: u64, cache_read: u64, cache_write: u64) -> UsageTotals {
    UsageTotals {
        input,
        output,
        cache_read,
        cache_write,
    }
}

fn claude_line(id: &str, ts: &str, model: &str, t: UsageTotals) -> String {
    serde_json::json!({
        "type": "assistant",
        "timestamp": ts,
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
    // opus is inside every window, haiku only from 30d, the unpriced model only in `all`.
    let lines = [
        claude_line(
            "1",
            TS_2H_AGO,
            "claude-opus-5-5",
            tokens(1_000_000, 2_000_000, 3_000_000, 4_000_000),
        ),
        claude_line(
            "2",
            TS_10D_AGO,
            "claude-haiku-4-5",
            tokens(1_000_000, 0, 0, 0),
        ),
        claude_line("3", TS_40D_AGO, "mystery-model-1", tokens(500, 500, 0, 0)),
    ];
    fs::write(dir.join("s-1.jsonl"), lines.join("\n") + "\n").unwrap();
}

fn report(window: Option<Window>) -> Summary {
    let home = tempfile::tempdir().unwrap();
    write_fixture(home.path());
    summary_at(
        &Roots {
            home: home.path().to_path_buf(),
        },
        window,
        NOW_MS,
    )
}

fn report_text(window: Option<Window>) -> String {
    let report = report(window);
    let mut out = Vec::new();
    write_table(&mut out, &report, &Prices::builtin()).unwrap();
    String::from_utf8(out).unwrap()
}

fn line_with<'a>(text: &'a str, needle: &str) -> &'a str {
    text.lines()
        .find(|l| l.trim_start().starts_with(needle))
        .unwrap_or_else(|| panic!("no line starting with {needle:?} in:\n{text}"))
}

/// The `est. cost` and `saved` cells of the row labelled `label`, plus any `*` marker.
fn cost_cells(text: &str, label: &str) -> Vec<String> {
    let line = line_with(text, &format!("{label} "));
    line.split_whitespace()
        .skip(6)
        .map(str::to_string)
        .collect()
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
    let priced = estimate.add(
        &Prices::builtin(),
        "claude-sonnet-4-6",
        &tokens(1_000_000, 0, 0, 0),
    );
    let unpriced = estimate.add(
        &Prices::builtin(),
        "zai-coding-plan/glm-4.5",
        &tokens(1_000_000, 0, 0, 0),
    );
    assert_eq!(priced, Some(3.0));
    assert_eq!(unpriced, None);
    assert_eq!(estimate.usd, 3.0);
    assert!(estimate.unpriced.contains("zai-coding-plan/glm-4.5"));
}

#[test]
fn report_shows_estimated_cost_per_model_and_window() {
    let text = report_text(Some(Window::All));

    assert_eq!(cost_cells(&text, "claude-opus-5-5"), ["$64.60", "$11.40"]);
    assert_eq!(cost_cells(&text, "mystery-model-1"), ["n/a", "n/a"]);
    assert_eq!(cost_cells(&text, "all"), ["$65.60", "$11.40", "*"]);

    let note = line_with(&text, "note:");
    assert!(note.contains("API-equivalent estimate"), "{note}");
    assert!(note.contains("n/a"), "{note}");
    assert!(note.ends_with("mystery-model-1"), "{note}");
    assert!(
        !line_with(&text, "mystery-model-1").contains("$0.00"),
        "unpriced must never show $0:\n{text}"
    );
}

#[test]
fn default_report_prices_every_window_from_its_own_usage() {
    let text = report_text(None);
    for (window, cost) in [
        ("5h", vec!["$64.60", "$11.40"]),
        ("24h", vec!["$64.60", "$11.40"]),
        ("7d", vec!["$64.60", "$11.40"]),
        ("30d", vec!["$65.60", "$11.40"]),
        ("all", vec!["$65.60", "$11.40", "*"]),
    ] {
        assert_eq!(cost_cells(&text, window), cost, "{window}");
    }
    assert!(
        line_with(&text, "note:").ends_with("mystery-model-1"),
        "{text}"
    );
}

#[test]
fn json_window_usage_is_scoped_to_its_window() {
    let json = serde_json::to_value(report(None)).unwrap();
    assert_eq!(json["schema_version"], 1);
    let models = |window: &str| -> Vec<String> {
        let w = json["windows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["window"] == window)
            .unwrap_or_else(|| panic!("no window {window}"));
        w["usage"]
            .as_array()
            .unwrap()
            .iter()
            .map(|u| u["model"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(models("5h"), ["claude-opus-5-5"]);
    assert_eq!(models("30d"), ["claude-haiku-4-5", "claude-opus-5-5"]);
    assert_eq!(
        models("all"),
        ["claude-haiku-4-5", "claude-opus-5-5", "mystery-model-1"]
    );

    let five_h = &json["windows"][0];
    assert_eq!(five_h["window"], "5h");
    assert_eq!(
        five_h["usage"][0],
        serde_json::json!({
            "model": "claude-opus-5-5",
            "input": 1_000_000,
            "output": 2_000_000,
            "cache_read": 3_000_000,
            "cache_write": 4_000_000,
            "cost_usd": 64.6,
            "cache_hit_ratio": 0.75
        })
    );
}

#[test]
fn no_note_when_every_model_is_priced() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".claude/projects/demo-app");
    fs::create_dir_all(&dir).unwrap();
    let line = claude_line(
        "1",
        TS_2H_AGO,
        "claude-haiku-4-5-20251001",
        tokens(1_000_000, 0, 0, 0),
    );
    fs::write(dir.join("s-1.jsonl"), line + "\n").unwrap();
    let report = summary_at(
        &Roots {
            home: home.path().to_path_buf(),
        },
        Some(Window::All),
        NOW_MS,
    );
    let mut out = Vec::new();
    write_table(&mut out, &report, &Prices::builtin()).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(cost_cells(&text, "all"), ["$1.00", "$0.00"]);
    assert!(!text.contains("note:"), "{text}");
}
