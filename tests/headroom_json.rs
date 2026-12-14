#[path = "common/toktop_bin.rs"]
mod toktop_bin;

use std::fs;
use std::path::Path;
use std::process::Output;

use serde_json::{json, Value};
use toktop::cli::summary_with_fleet;
use toktop::fleet::FleetPaths;
use toktop::sources::Roots;
use toktop::usage::{parse_timestamp_ms, Window};

const MODELS: &str = r#"{
  "allowed": {
    "claude-code": ["claude-opus-*", "claude-sonnet-*"],
    "agy": ["gemini-4-neon-*", "claude-opus-5-5-*"],
    "opencode": ["zai-coding-plan/glm-*"]
  },
  "harnesses": {
    "claude-code": {
      "limits": {"5h": {"output_tokens": 250000}, "7d": {"output_tokens": null}},
      "threshold": 0.8
    },
    "agy": {
      "limits": {},
      "pools": {"gemini": ["gemini-*"], "claude": ["claude-*"]}
    },
    "opencode": {}
  }
}"#;

const STATE: &str = r#"{
  "marks": {
    "opencode": {
      "at": "2026-11-30T11:00:00Z",
      "until": "2026-11-30T15:00:00Z",
      "reason": "5h limit"
    },
    "agy:gemini": {
      "at": "2026-11-30T11:30:00Z",
      "until": null,
      "reason": "quota"
    },
    "claude-code": {
      "at": "2026-11-30T08:00:00Z",
      "until": "2026-11-30T10:00:00Z",
      "reason": "expired"
    }
  }
}"#;

fn now() -> i64 {
    parse_timestamp_ms("2026-11-30T12:00:00Z").unwrap()
}

fn write_usage(home: &Path) {
    let claude_dir = home.join(".claude/projects/demo-app");
    fs::create_dir_all(&claude_dir).unwrap();
    let claude_event = |id: &str, model: &str, ts: &str, output: u64| {
        json!({
            "type": "assistant",
            "timestamp": ts,
            "cwd": "/workspace/demo",
            "sessionId": "s-1",
            "requestId": format!("req-{id}"),
            "message": {
                "id": format!("msg-{id}"),
                "model": model,
                "usage": {
                    "input_tokens": 10,
                    "output_tokens": output,
                    "cache_read_input_tokens": 0,
                    "cache_creation_input_tokens": 0
                }
            }
        })
    };
    let lines = format!(
        "{}\n{}\n{}\n",
        claude_event("1", "claude-opus-5-5-x", "2026-11-30T11:00:00Z", 200_000),
        claude_event("2", "claude-sonnet-5-5", "2026-11-30T11:00:00Z", 30_000),
        claude_event("3", "claude-opus-5-5-x", "2026-11-30T04:00:00Z", 500_000),
    );
    fs::write(claude_dir.join("session.jsonl"), lines).unwrap();

    let agy_dir = home.join(".gemini/antigravity-cli/brain/conv-1/.system_generated/logs");
    fs::create_dir_all(&agy_dir).unwrap();
    let agy_event = json!({
        "type": "PLANNER_RESPONSE",
        "created_at": "2026-11-30T11:00:00Z",
        "model": "gemini-4-neon-medium",
        "input_tokens": 100,
        "output_tokens": 7_000,
        "cache_read_tokens": 0
    });
    fs::write(agy_dir.join("transcript.jsonl"), format!("{agy_event}\n")).unwrap();
}

fn write_fleet(paths: &FleetPaths, models: Option<&str>, state: Option<&str>) {
    if let Some(m) = models {
        fs::create_dir_all(paths.models.parent().unwrap()).unwrap();
        fs::write(&paths.models, m).unwrap();
    }
    if let Some(s) = state {
        fs::create_dir_all(paths.state.parent().unwrap()).unwrap();
        fs::write(&paths.state, s).unwrap();
    }
}

fn find_model<'a>(report: &'a Value, harness: &str, model: &str) -> &'a Value {
    report["headroom"]
        .as_array()
        .expect("headroom is an array")
        .iter()
        .find(|m| m["harness"] == harness && m["model"] == model)
        .unwrap_or_else(|| panic!("missing {harness}/{model} in {}", report["headroom"]))
}

fn run_json(home: &Path, args: &[&str], fleet_models: Option<&Path>) -> Output {
    let mut cmd = toktop_bin::toktop();
    cmd.args(["summary", "--json"])
        .args(args)
        .env("HOME", home)
        .env_remove("XDG_STATE_HOME")
        .env_remove("XDG_CONFIG_HOME");
    match fleet_models {
        Some(p) => cmd.env("TOKTOP_FLEET_MODELS", p),
        None => cmd.env_remove("TOKTOP_FLEET_MODELS"),
    };
    cmd.output().unwrap()
}

fn parse_stdout(output: &Output) -> Value {
    assert!(output.status.success(), "exit: {:?}", output.status);
    assert!(
        output.stderr.is_empty(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("stdout is valid JSON")
}

#[test]
fn summary_json_includes_used_limit_percent_and_state_per_model() {
    let home = tempfile::tempdir().unwrap();
    write_usage(home.path());
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let paths = FleetPaths::resolve(&roots, None, None);
    write_fleet(&paths, Some(MODELS), Some(STATE));

    let report = serde_json::to_value(summary_with_fleet(&roots, None, now(), &paths)).unwrap();

    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["warnings"], json!([]));

    let opus = find_model(&report, "claude-code", "claude-opus-*");
    assert_eq!(opus["window"], "5h");
    assert_eq!(opus["used"], 200_000);
    assert_eq!(opus["limit"], 250_000);
    assert_eq!(opus["percent"], 80.0);
    assert_eq!(opus["warning"], true);
    assert_eq!(opus["state"], "ok");
    assert!(opus.get("mark_key").is_none());

    let sonnet = find_model(&report, "claude-code", "claude-sonnet-*");
    assert_eq!(sonnet["window"], "5h");
    assert_eq!(sonnet["used"], 30_000);
    assert_eq!(sonnet["limit"], 250_000);
    assert_eq!(sonnet["percent"], 12.0);
    assert_eq!(sonnet["warning"], false);
    assert_eq!(sonnet["state"], "ok");

    let neon = find_model(&report, "agy", "gemini-4-neon-*");
    assert_eq!(neon["window"], "all");
    assert_eq!(neon["used"], 7_000);
    assert!(neon["limit"].is_null());
    assert!(neon["percent"].is_null());
    assert_eq!(neon["warning"], false);
    assert_eq!(neon["state"], "exhausted");
    assert_eq!(neon["mark_key"], "agy:gemini");
    assert!(neon.get("until").is_none());

    let agy_claude = find_model(&report, "agy", "claude-opus-5-5-*");
    assert_eq!(agy_claude["used"], 0);
    assert_eq!(agy_claude["state"], "ok");

    let glm = find_model(&report, "opencode", "zai-coding-plan/glm-*");
    assert_eq!(glm["used"], 0);
    assert!(glm["limit"].is_null());
    assert!(glm["percent"].is_null());
    assert_eq!(glm["state"], "exhausted");
    assert_eq!(glm["mark_key"], "opencode");
    assert_eq!(glm["marked_at"], "2026-11-30T11:00:00Z");
    assert_eq!(glm["until"], "2026-11-30T15:00:00Z");
    assert_eq!(glm["reason"], "5h limit");
}

#[test]
fn explicit_window_scopes_headroom_to_that_window() {
    let home = tempfile::tempdir().unwrap();
    write_usage(home.path());
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let paths = FleetPaths::resolve(&roots, None, None);
    write_fleet(&paths, Some(MODELS), Some(STATE));

    let report =
        serde_json::to_value(summary_with_fleet(&roots, Some(Window::D7), now(), &paths)).unwrap();

    let opus = find_model(&report, "claude-code", "claude-opus-*");
    assert_eq!(opus["window"], "7d");
    assert_eq!(opus["used"], 700_000);
    assert!(opus["limit"].is_null());
    assert!(opus["percent"].is_null());
    assert_eq!(opus["warning"], false);
}

#[test]
fn default_window_picks_tightest_configured_limit_window() {
    let home = tempfile::tempdir().unwrap();
    write_usage(home.path());
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let paths = FleetPaths::resolve(&roots, None, None);
    let both_limits = r#"{
      "allowed": {"claude-code": ["claude-opus-*"]},
      "harnesses": {
        "claude-code": {
          "limits": {
            "5h": {"output_tokens": 1000000},
            "7d": {"output_tokens": 800000}
          },
          "threshold": 0.8
        }
      }
    }"#;
    write_fleet(&paths, Some(both_limits), None);

    let report = serde_json::to_value(summary_with_fleet(&roots, None, now(), &paths)).unwrap();
    let opus = find_model(&report, "claude-code", "claude-opus-*");
    // 5h harness usage is 230k/1M (23%), 7d harness usage is 730k/800k (91.25%): 7d is tighter.
    assert_eq!(opus["window"], "7d");
    assert_eq!(opus["used"], 700_000);
    assert_eq!(opus["limit"], 800_000);
    assert_eq!(opus["percent"], 87.5);
    assert_eq!(opus["warning"], true);
}

#[test]
fn missing_fleet_models_sets_headroom_null_and_reports_warning() {
    let home = tempfile::tempdir().unwrap();
    write_usage(home.path());

    let report = parse_stdout(&run_json(home.path(), &[], None));

    assert!(report["headroom"].is_null());
    let warnings = report["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1);
    assert!(
        warnings[0].as_str().unwrap().contains("fleet-models.json"),
        "warnings: {warnings:?}"
    );
}

#[test]
fn invalid_fleet_models_sets_headroom_null_and_reports_parse_error_in_warnings() {
    let home = tempfile::tempdir().unwrap();
    write_usage(home.path());
    let bad_path = home.path().join("broken-fleet-models.json");
    fs::write(&bad_path, "{not valid json").unwrap();

    let report = parse_stdout(&run_json(home.path(), &[], Some(&bad_path)));

    assert!(report["headroom"].is_null());
    let warnings = report["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1);
    let msg = warnings[0].as_str().unwrap();
    assert!(msg.contains("broken-fleet-models.json"), "{msg}");
    assert!(msg.contains("parsing"), "{msg}");
}

#[test]
fn invalid_fleet_route_state_keeps_headroom_and_reports_warning() {
    let home = tempfile::tempdir().unwrap();
    write_usage(home.path());
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let paths = FleetPaths::resolve(&roots, None, None);
    write_fleet(&paths, Some(MODELS), Some("{corrupt"));

    let report = parse_stdout(&run_json(home.path(), &["--window", "5h"], None));

    assert!(report["headroom"].is_array());
    let glm = find_model(&report, "opencode", "zai-coding-plan/glm-*");
    assert_eq!(glm["state"], "ok");
    let warnings = report["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1);
    assert!(
        warnings[0].as_str().unwrap().contains("fleet-route.json"),
        "warnings: {warnings:?}"
    );
}

#[test]
fn cli_json_with_fleet_models_and_state_exits_cleanly() {
    let home = tempfile::tempdir().unwrap();
    write_usage(home.path());
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let paths = FleetPaths::resolve(&roots, None, None);
    write_fleet(&paths, Some(MODELS), Some(STATE));

    let report = parse_stdout(&run_json(home.path(), &["--window", "5h"], None));

    assert_eq!(report["warnings"], json!([]));
    let opus = find_model(&report, "claude-code", "claude-opus-*");
    assert_eq!(opus["limit"], 250_000);
    assert_eq!(opus["state"], "ok");
    let neon = find_model(&report, "agy", "gemini-4-neon-*");
    assert_eq!(neon["state"], "exhausted");
}
