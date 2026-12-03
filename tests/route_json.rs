use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{json, Value};
use toktop::cli::route_with_fleet;
use toktop::fleet::FleetPaths;
use toktop::sources::Roots;
use toktop::usage::parse_timestamp_ms;

const MODELS_FIXTURE: &str = "tests/fixtures/fleet/fleet-models.json";

fn now() -> i64 {
    parse_timestamp_ms("2026-12-01T12:00:00Z").unwrap()
}

fn setup_models(home: &Path) -> (Roots, FleetPaths) {
    let roots = Roots {
        home: home.to_path_buf(),
    };
    let paths = FleetPaths::resolve(&roots, None, None);
    fs::create_dir_all(paths.models.parent().unwrap()).unwrap();
    fs::copy(MODELS_FIXTURE, &paths.models).unwrap();
    (roots, paths)
}

fn write_state(paths: &FleetPaths, state: &str) {
    fs::create_dir_all(paths.state.parent().unwrap()).unwrap();
    fs::write(&paths.state, state).unwrap();
}

fn run_cli(home: &Path, args: &[&str], fleet_models: Option<&Path>) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_toktop"));
    cmd.args(args)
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

fn find_role<'a>(report: &'a Value, role: &str) -> &'a Value {
    report["roles"]
        .as_array()
        .expect("roles is an array")
        .iter()
        .find(|r| r["role"] == role)
        .unwrap_or_else(|| panic!("missing role {role} in {}", report["roles"]))
}

#[test]
fn route_json_returns_chosen_model_and_fallback_chain_for_each_role() {
    let home = tempfile::tempdir().unwrap();
    let (roots, paths) = setup_models(home.path());
    write_state(
        &paths,
        r#"{
          "marks": {
            "agy:gemini": {
              "at": "2026-12-01T11:00:00Z",
              "until": "2026-12-01T15:00:00Z",
              "reason": "quota"
            },
            "opencode": {
              "at": "2026-12-01T11:30:00Z",
              "until": "2026-12-01T16:00:00Z",
              "reason": "5h limit"
            }
          }
        }"#,
    );

    let report = serde_json::to_value(route_with_fleet(&roots, now(), &paths)).unwrap();

    assert_eq!(report["schema_version"], toktop::JSON_SCHEMA_VERSION);
    assert_eq!(report["warnings"], json!([]));

    let roles = report["roles"].as_array().unwrap();
    let names: Vec<&str> = roles.iter().map(|r| r["role"].as_str().unwrap()).collect();
    assert_eq!(names, ["plan", "implement", "review", "scout"]);

    let plan = find_role(&report, "plan");
    assert_eq!(plan["agents"], json!(["product-owner", "tech-lead"]));
    assert_eq!(plan["harness"], "claude-code");
    assert_eq!(plan["model"], "opus");
    assert_eq!(plan["effort"], "high");
    assert!(plan.get("reason").is_none());

    let skipped = plan["skipped"].as_array().unwrap();
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0]["harness"], "agy");
    assert_eq!(skipped[0]["model"], "gemini-4-neon-high");
    assert!(skipped[0]["reason"]
        .as_str()
        .unwrap()
        .contains("gemini pool"));

    let fallback = plan["fallback"].as_array().unwrap();
    assert_eq!(fallback.len(), 3);
    assert_eq!(fallback[0]["harness"], "agy");
    assert_eq!(fallback[0]["model"], "claude-opus-5-5-high");
    assert_eq!(fallback[0]["eligible"], true);
    assert!(fallback[0].get("reason").is_none());

    assert_eq!(fallback[1]["harness"], "copilot");
    assert_eq!(fallback[1]["model"], "auto");
    assert!(fallback[1].get("effort").is_none());
    assert_eq!(fallback[1]["eligible"], true);

    assert_eq!(fallback[2]["harness"], "opencode");
    assert_eq!(fallback[2]["model"], "zai-coding-plan/glm-5.3");
    assert_eq!(fallback[2]["eligible"], false);
    assert!(fallback[2]["reason"].as_str().unwrap().contains("5h limit"));
}

#[test]
fn route_json_sets_model_null_with_reason_when_no_candidate_is_eligible() {
    let home = tempfile::tempdir().unwrap();
    let (roots, paths) = setup_models(home.path());
    write_state(
        &paths,
        r#"{
          "marks": {
            "agy": { "at": "2026-12-01T11:00:00Z", "until": "2026-12-01T15:00:00Z", "reason": "agy down" },
            "claude-code": { "at": "2026-12-01T11:00:00Z", "until": "2026-12-01T15:00:00Z", "reason": "claude limit" },
            "copilot": { "at": "2026-12-01T11:00:00Z", "until": "2026-12-01T15:00:00Z", "reason": "copilot limit" },
            "opencode": { "at": "2026-12-01T11:00:00Z", "until": "2026-12-01T15:00:00Z", "reason": "opencode limit" }
          }
        }"#,
    );

    let report = serde_json::to_value(route_with_fleet(&roots, now(), &paths)).unwrap();
    assert_eq!(report["warnings"], json!([]));

    for role_name in ["plan", "implement", "review", "scout"] {
        let role = find_role(&report, role_name);
        assert!(role["harness"].is_null(), "{role_name} harness");
        assert!(role["model"].is_null(), "{role_name} model");
        assert!(role.get("effort").is_none());
        let reason = role["reason"]
            .as_str()
            .expect("reason must explain why no model is eligible");
        assert!(
            reason.contains("no eligible model"),
            "{role_name}: {reason}"
        );
        assert!(reason.contains("agy down"), "{role_name}: {reason}");
        assert!(role["fallback"].as_array().unwrap().is_empty());
        assert!(!role["skipped"].as_array().unwrap().is_empty());
    }
}

#[test]
fn route_json_sets_model_null_with_reason_when_role_has_no_candidates() {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let paths = FleetPaths::resolve(&roots, None, None);
    fs::create_dir_all(paths.models.parent().unwrap()).unwrap();
    fs::write(
        &paths.models,
        r#"{
          "allowed": {},
          "harnesses": {},
          "roles": {
            "empty": { "agents": [], "candidates": [] }
          }
        }"#,
    )
    .unwrap();

    let report = serde_json::to_value(route_with_fleet(&roots, now(), &paths)).unwrap();
    let empty = find_role(&report, "empty");
    assert!(empty["harness"].is_null());
    assert!(empty["model"].is_null());
    assert_eq!(empty["reason"], "no candidates configured");
    assert_eq!(empty["fallback"], json!([]));
    assert_eq!(empty["skipped"], json!([]));
}

#[test]
fn route_json_skips_harness_over_output_token_limit() {
    let home = tempfile::tempdir().unwrap();
    let (roots, paths) = setup_models(home.path());
    write_state(
        &paths,
        r#"{
          "marks": {
            "agy:gemini": { "at": "2026-12-01T11:00:00Z", "until": "2026-12-01T15:00:00Z" }
          }
        }"#,
    );

    let claude_dir = home.path().join(".claude/projects/demo");
    fs::create_dir_all(&claude_dir).unwrap();
    let event = json!({
        "type": "assistant",
        "timestamp": "2026-12-01T11:30:00Z",
        "cwd": "/workspace/demo",
        "sessionId": "s-1",
        "requestId": "req-1",
        "message": {
            "id": "msg-1",
            "model": "claude-opus-5-5",
            "usage": {
                "input_tokens": 100,
                "output_tokens": 85000,
                "cache_read_input_tokens": 0,
                "cache_creation_input_tokens": 0
            }
        }
    });
    fs::write(claude_dir.join("session.jsonl"), format!("{event}\n")).unwrap();

    let report = serde_json::to_value(route_with_fleet(&roots, now(), &paths)).unwrap();
    let plan = find_role(&report, "plan");
    assert_eq!(plan["harness"], "agy");
    assert_eq!(plan["model"], "claude-opus-5-5-high");

    let skipped = plan["skipped"].as_array().unwrap();
    assert_eq!(skipped.len(), 2);
    assert_eq!(skipped[1]["harness"], "claude-code");
    assert!(skipped[1]["reason"]
        .as_str()
        .unwrap()
        .contains("5h output at 85% of its limit"));
}

#[test]
fn cli_route_json_handles_missing_and_invalid_fleet_files() {
    let home = tempfile::tempdir().unwrap();
    let missing = parse_stdout(&run_cli(home.path(), &["route", "--json"], None));
    assert_eq!(missing["schema_version"], toktop::JSON_SCHEMA_VERSION);
    assert!(missing["roles"].is_null());
    let warnings = missing["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].as_str().unwrap().contains("fleet-models.json"));

    let bad_models = home.path().join("bad-models.json");
    fs::write(&bad_models, "{broken").unwrap();
    let invalid = parse_stdout(&run_cli(
        home.path(),
        &["route", "--json"],
        Some(&bad_models),
    ));
    assert!(invalid["roles"].is_null());
    assert_eq!(invalid["warnings"].as_array().unwrap().len(), 1);

    let (_roots, paths) = setup_models(home.path());
    write_state(&paths, "{corrupt");
    let corrupt_state = parse_stdout(&run_cli(home.path(), &["route", "--json"], None));
    assert!(corrupt_state["roles"].is_array());
    assert_eq!(
        find_role(&corrupt_state, "plan")["model"],
        "gemini-4-neon-high"
    );
    let warnings = corrupt_state["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].as_str().unwrap().contains("fleet-route.json"));
}

#[test]
fn cli_route_json_and_text_end_to_end() {
    let home = tempfile::tempdir().unwrap();
    let (_roots, paths) = setup_models(home.path());
    write_state(
        &paths,
        r#"{
          "marks": {
            "agy": { "at": "2026-12-01T11:00:00Z", "until": null, "reason": "manual" },
            "claude-code": { "at": "2026-12-01T11:00:00Z", "until": null },
            "copilot": { "at": "2026-12-01T11:00:00Z", "until": null },
            "opencode": { "at": "2026-12-01T11:00:00Z", "until": null }
          }
        }"#,
    );

    let json_report = parse_stdout(&run_cli(home.path(), &["route", "--json"], None));
    assert_eq!(json_report["schema_version"], toktop::JSON_SCHEMA_VERSION);
    let plan = find_role(&json_report, "plan");
    assert!(plan["model"].is_null());
    assert!(plan["reason"].as_str().unwrap().contains("manual"));

    let text_out = run_cli(home.path(), &["route"], None);
    assert!(text_out.status.success());
    let text = String::from_utf8(text_out.stdout).unwrap();
    assert!(
        text.contains("plan") && text.contains("no eligible model"),
        "{text}"
    );
}
