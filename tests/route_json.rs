#[path = "common/toktop_bin.rs"]
mod toktop_bin;

use std::fs;
use std::path::Path;
use std::process::Output;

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

fn run_cli_with_env(
    home: &Path,
    args: &[&str],
    fleet_models: Option<&Path>,
    fleet_route: Option<&Path>,
    extra_env: &[(&str, &str)],
) -> Output {
    let mut cmd = toktop_bin::toktop();
    cmd.args(args)
        .env("HOME", home)
        .env_remove("XDG_STATE_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("FLEET_ROUTE_TOKTOP");
    match fleet_models {
        Some(p) => cmd.env("TOKTOP_FLEET_MODELS", p),
        None => cmd.env_remove("TOKTOP_FLEET_MODELS"),
    };
    match fleet_route {
        Some(p) => cmd.env("TOKTOP_FLEET_ROUTE", p),
        None => cmd.env_remove("TOKTOP_FLEET_ROUTE"),
    };
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

fn run_cli(home: &Path, args: &[&str], fleet_models: Option<&Path>) -> Output {
    let missing = home.join("no-fleet-route");
    run_cli_with_env(home, args, fleet_models, Some(&missing), &[])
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
    assert!(
        text.contains("estimate (fleet-route unavailable)"),
        "{text}"
    );
}

fn write_executable(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn cli_route_uses_fleet_route_json_for_balanced_picks_warnings_skipped_and_exit_3() {
    let home = tempfile::tempdir().unwrap();
    let (_roots, _paths) = setup_models(home.path());
    let env_log = home.path().join("env.log");
    let script = home.path().join("fake-fleet-route");
    write_executable(
        &script,
        &format!(
            r#"#!/bin/sh
PATH=/usr/bin:/bin
if [ "$1" != "pick" ] || [ "$3" != "--json" ] || [ "$4" != "--no-sync" ]; then
  echo "unexpected args: $*" >&2
  exit 9
fi
echo "FLEET_ROUTE_TOKTOP=$FLEET_ROUTE_TOKTOP" >> "{}"
case "$2" in
  plan)
    cat <<'EOF'
{{
  "role": "plan",
  "harness": "agy",
  "model": "claude-opus-5-5-high",
  "warnings": ["toktop: weekly quota 74% used, resets 2026-12-14T19:59:00Z"],
  "balanced": {{
    "from": {{ "harness": "claude-code", "model": "opus", "pace": 1.4 }},
    "reason": "claude-code opus pace 1.40; agy claude-opus-5-5-high pace 0.80"
  }},
  "skipped": [
    {{ "harness": "agy", "model": "gemini-4-neon-high", "skipped": "gemini pool marked exhausted" }}
  ]
}}
EOF
    ;;
  implement)
    cat <<'EOF'
{{
  "role": "implement",
  "harness": "agy",
  "model": "claude-opus-5-5-medium",
  "balanced": {{
    "from": {{ "harness": "claude-code", "model": "sonnet", "used_pct": 74 }},
    "reason": "claude-code sonnet is 74% used (soft limit 60%); agy claude-opus-5-5-medium is 58% used"
  }},
  "skipped": [
    {{ "harness": "agy", "model": "gemini-4-neon-medium", "skipped": "gemini pool exhausted" }}
  ]
}}
EOF
    ;;
  review)
    cat <<'EOF'
{{
  "role": "review",
  "harness": "claude-code",
  "model": "opus",
  "effort": "high",
  "skipped": []
}}
EOF
    ;;
  scout)
    cat <<'EOF'
{{
  "role": "scout",
  "available": false,
  "skipped": [
    {{ "harness": "agy", "model": "gemini-4-neon-low", "skipped": "quota 100% used" }},
    {{ "harness": "claude-code", "model": "sonnet", "effort": "low", "skipped": "marked exhausted" }}
  ]
}}
EOF
    exit 3
    ;;
  *)
    exit 1
    ;;
esac
"#,
            env_log.display()
        ),
    );

    let json_report = parse_stdout(&run_cli_with_env(
        home.path(),
        &["route", "--json"],
        None,
        Some(&script),
        &[],
    ));
    assert_eq!(json_report["schema_version"], toktop::JSON_SCHEMA_VERSION);
    assert_eq!(json_report["source"], "fleet-route");
    assert!(json_report.get("note").is_none());
    assert_eq!(json_report["warnings"], json!([]));

    let implement = find_role(&json_report, "implement");
    assert_eq!(implement["harness"], "agy");
    assert_eq!(implement["model"], "claude-opus-5-5-medium");
    assert_eq!(
        implement["balanced"]["reason"],
        "claude-code sonnet is 74% used (soft limit 60%); agy claude-opus-5-5-medium is 58% used"
    );
    assert_eq!(implement["balanced"]["from"]["harness"], "claude-code");
    assert_eq!(implement["balanced"]["from"]["model"], "sonnet");
    assert_eq!(implement["skipped"].as_array().unwrap().len(), 1);
    assert_eq!(implement["skipped"][0]["reason"], "gemini pool exhausted");
    let fallback_models: Vec<&str> = implement["fallback"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["model"].as_str().unwrap())
        .collect();
    assert!(fallback_models.contains(&"sonnet"), "{fallback_models:?}");
    assert!(fallback_models.contains(&"auto"), "{fallback_models:?}");

    let plan = find_role(&json_report, "plan");
    assert_eq!(plan["harness"], "agy");
    assert_eq!(plan["model"], "claude-opus-5-5-high");
    assert_eq!(
        plan["warnings"],
        json!(["toktop: weekly quota 74% used, resets 2026-12-14T19:59:00Z"])
    );

    let scout = find_role(&json_report, "scout");
    assert!(scout["harness"].is_null());
    assert!(scout["model"].is_null());
    assert_eq!(scout["skipped"].as_array().unwrap().len(), 2);

    let text_out = run_cli_with_env(
        home.path(),
        &["--offline", "route"],
        None,
        Some(&script),
        &[],
    );
    assert!(text_out.status.success());
    let text = String::from_utf8(text_out.stdout).unwrap();
    assert!(
        !text.contains("estimate (fleet-route unavailable)"),
        "{text}"
    );
    assert!(text.contains("agy claude-opus-5-5-medium"), "{text}");
    assert!(
        text.contains("balanced: claude-code sonnet is 74% used (soft limit 60%); agy claude-opus-5-5-medium is 58% used"),
        "{text}"
    );
    assert!(
        text.contains("warning: toktop: weekly quota 74% used, resets 2026-12-14T19:59:00Z"),
        "{text}"
    );
    assert!(
        text.contains("skipped agy gemini-4-neon-medium: gemini pool exhausted"),
        "{text}"
    );
    assert!(
        text.contains("scout") && text.contains("no eligible model"),
        "{text}"
    );
    let logged = fs::read_to_string(&env_log).unwrap();
    assert!(logged.contains("FLEET_ROUTE_TOKTOP=offline"), "{logged}");
}

#[test]
fn cli_route_falls_back_with_estimate_label_when_fleet_route_fails_or_missing() {
    let home = tempfile::tempdir().unwrap();
    let (_roots, _paths) = setup_models(home.path());

    let failing = home.path().join("broken-fleet-route");
    write_executable(&failing, "#!/bin/sh\necho boom >&2\nexit 1\n");
    let failed_json = parse_stdout(&run_cli_with_env(
        home.path(),
        &["route", "--json"],
        None,
        Some(&failing),
        &[],
    ));
    assert_eq!(failed_json["source"], "estimate");
    assert!(
        failed_json["note"]
            .as_str()
            .unwrap()
            .contains("estimate (fleet-route unavailable)"),
        "{failed_json}"
    );
    assert_eq!(
        find_role(&failed_json, "plan")["model"],
        "gemini-4-neon-high"
    );

    let bad_json_bin = home.path().join("garbage-fleet-route");
    write_executable(&bad_json_bin, "#!/bin/sh\necho '{not-json'\n");
    let bad_text_out = run_cli_with_env(home.path(), &["route"], None, Some(&bad_json_bin), &[]);
    assert!(bad_text_out.status.success());
    let bad_text = String::from_utf8(bad_text_out.stdout).unwrap();
    assert!(
        bad_text.contains("estimate (fleet-route unavailable)"),
        "{bad_text}"
    );
    assert!(bad_text.contains("gemini-4-neon-high"), "{bad_text}");

    let empty_bin = home.path().join("empty-bin");
    fs::create_dir_all(&empty_bin).unwrap();
    let missing_json = parse_stdout(&run_cli_with_env(
        home.path(),
        &["route", "--json"],
        None,
        None,
        &[("PATH", empty_bin.to_str().unwrap())],
    ));
    assert_eq!(missing_json["source"], "estimate");
    assert!(missing_json["note"]
        .as_str()
        .unwrap()
        .contains("estimate (fleet-route unavailable)"));
}

#[test]
fn binary_discovery_respects_env_then_path_then_aiglobal() {
    use std::ffi::OsString;
    use toktop::fleet::resolve_fleet_route_binary;

    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let path_dir = home.path().join("bin");
    let path_bin = path_dir.join("fleet-route");
    let aiglobal_bin = home.path().join(".aiglobal/bin/fleet-route");

    assert_eq!(
        resolve_fleet_route_binary(&roots, None, Some(OsString::from(&path_dir))),
        None
    );

    write_executable(&aiglobal_bin, "#!/bin/sh\n");
    assert_eq!(
        resolve_fleet_route_binary(&roots, None, Some(OsString::from(&path_dir))),
        Some(aiglobal_bin.to_string_lossy().into_owned())
    );

    write_executable(&path_bin, "#!/bin/sh\n");
    assert_eq!(
        resolve_fleet_route_binary(&roots, None, Some(OsString::from(&path_dir))),
        Some(path_bin.to_string_lossy().into_owned())
    );

    assert_eq!(
        resolve_fleet_route_binary(
            &roots,
            Some(OsString::from("/custom/fleet-route")),
            Some(OsString::from(&path_dir)),
        ),
        Some("/custom/fleet-route".to_owned())
    );
}
