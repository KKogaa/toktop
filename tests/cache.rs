use std::fs;
use std::path::Path;

use toktop::cli::{summary_at, write_table};
use toktop::pricing::Prices;
use toktop::sources::Roots;
use toktop::usage::Window;

const NOW_MS: i64 = 1_767_225_600_000; // 2026-01-01T00:00:00Z
const TS: &str = "2025-12-31T22:00:00.000Z";

fn write_claude(home: &Path) {
    let dir = home.join(".claude/projects/demo-app");
    fs::create_dir_all(&dir).unwrap();
    let line = serde_json::json!({
        "type": "assistant",
        "timestamp": TS,
        "cwd": "/workspace/demo",
        "sessionId": "s-1",
        "requestId": "req-1",
        "message": {
            "id": "msg-1",
            "model": "claude-opus-5-5",
            "usage": {
                "input_tokens": 1_000_000,
                "output_tokens": 10,
                "cache_read_input_tokens": 3_000_000,
                "cache_creation_input_tokens": 20
            }
        }
    });
    fs::write(dir.join("s-1.jsonl"), format!("{line}\n")).unwrap();
}

fn write_agy(home: &Path) {
    let dir = home.join(".gemini/antigravity-cli/brain/conv-1/.system_generated/logs");
    fs::create_dir_all(&dir).unwrap();
    let response = |model: &str, input: u64, cache_read: u64| {
        serde_json::json!({
            "type": "PLANNER_RESPONSE",
            "created_at": TS,
            "model": model,
            "input_tokens": input,
            "output_tokens": 5,
            "cache_read_tokens": cache_read
        })
        .to_string()
    };
    let lines = [
        response("claude-opus-5-5-high", 1_000_000, 1_000_000),
        response("gemini-3-pro", 300, 100),
    ];
    fs::write(dir.join("transcript.jsonl"), lines.join("\n") + "\n").unwrap();
}

fn report_text() -> String {
    let home = tempfile::tempdir().unwrap();
    write_claude(home.path());
    write_agy(home.path());
    let report = summary_at(
        &Roots {
            home: home.path().to_path_buf(),
        },
        Some(Window::All),
        NOW_MS,
    );
    let mut out = Vec::new();
    write_table(&mut out, &report, &Prices::builtin()).unwrap();
    String::from_utf8(out).unwrap()
}

/// Cells of the row labelled `label` inside the section that starts with `section`:
/// label, input, output, cache-r, cache-w, cache %, est. cost, saved, then an optional `*`.
fn cells<'a>(text: &'a str, section: &str, label: &str) -> Vec<&'a str> {
    text.lines()
        .skip_while(|l| !l.starts_with(section))
        .skip(1)
        .take_while(|l| l.starts_with(' '))
        .find(|l| l.trim_start().starts_with(&format!("{label} ")))
        .unwrap_or_else(|| panic!("no {label:?} row under {section:?} in:\n{text}"))
        .split_whitespace()
        .collect()
}

#[test]
fn header_names_the_cache_columns() {
    let text = report_text();
    let header = text.lines().next().unwrap();
    assert!(header.starts_with("window"), "{header}");
    assert!(header.contains("cache %"), "{header}");
    assert!(header.trim_end().ends_with("saved"), "{header}");
}

#[test]
fn cache_hit_ratio_and_savings_per_model() {
    let text = report_text();
    // 3M of 4M prompt tokens from cache; 3M x ($4 - $0.20) per million saved.
    assert_eq!(
        cells(&text, "claude-code", "claude-opus-5-5")[3..],
        ["3000000", "20", "75.0%", "$4.60", "$11.40"]
    );
    assert_eq!(
        cells(&text, "agy", "claude-opus-5-5-high")[5..],
        ["50.0%", "$4.20", "$3.80"]
    );
}

#[test]
fn agy_cache_write_is_not_reported_instead_of_zero() {
    let text = report_text();
    for label in ["claude-opus-5-5-high", "gemini-3-pro", "total"] {
        assert_eq!(cells(&text, "agy", label)[4], "n/a", "{label}");
    }
    assert!(text.contains("note: cache n/a = the harness does not report that field"));
}

#[test]
fn unpriced_model_has_a_ratio_but_no_savings() {
    let text = report_text();
    assert_eq!(
        cells(&text, "agy", "gemini-3-pro")[5..],
        ["25.0%", "n/a", "n/a"]
    );
}

#[test]
fn totals_carry_ratio_and_priced_savings() {
    let text = report_text();
    // agy: 1_000_100 cache reads over 2_000_400 prompt tokens; gemini-3-pro is unpriced.
    assert_eq!(
        cells(&text, "agy", "total")[5..],
        ["50.0%", "$4.20", "$3.80", "*"]
    );
    assert_eq!(
        cells(&text, "claude-code", "total")[5..],
        ["75.0%", "$4.60", "$11.40"]
    );
    // Window: 4_000_100 cache reads over 6_000_400 prompt tokens.
    assert_eq!(
        cells(&text, "window", "all")[5..],
        ["66.7%", "$8.80", "$15.20", "*"]
    );
}
