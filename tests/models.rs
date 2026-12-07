use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use tempfile::TempDir;

use toktop::fleet::FleetPaths;
use toktop::models::report::write_table;
use toktop::models::{build_report, ModelSource, ModelsConfig, DEFAULT_MAX_AGE};
use toktop::pricing::Prices;
use toktop::quota::{CommandOutput, CommandRunner, RunError};
use toktop::sources::Roots;
use toktop::usage::Window;
use toktop::JSON_SCHEMA_VERSION;

const NOW_MS: i64 = 1_765_000_000_000;

struct FakeRunner {
    responses: BTreeMap<(String, Vec<String>), Result<CommandOutput, RunError>>,
    calls: Mutex<Vec<(String, Vec<String>)>>,
}

impl FakeRunner {
    fn new() -> Self {
        Self {
            responses: BTreeMap::new(),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn with_ok(mut self, program: &str, args: &[&str], stdout: &str) -> Self {
        self.responses.insert(
            (
                program.to_owned(),
                args.iter().map(|s| (*s).to_owned()).collect(),
            ),
            Ok(CommandOutput {
                status: Some(0),
                stdout: stdout.to_owned(),
                stderr: String::new(),
            }),
        );
        self
    }

    fn with_result(
        mut self,
        program: &str,
        args: &[&str],
        result: Result<CommandOutput, RunError>,
    ) -> Self {
        self.responses.insert(
            (
                program.to_owned(),
                args.iter().map(|s| (*s).to_owned()).collect(),
            ),
            result,
        );
        self
    }

    fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    fn calls(&self) -> Vec<(String, Vec<String>)> {
        self.calls.lock().unwrap().clone()
    }
}

impl CommandRunner for FakeRunner {
    fn run(
        &self,
        program: &str,
        args: &[&str],
        _timeout: Duration,
    ) -> Result<CommandOutput, RunError> {
        let key = (
            program.to_owned(),
            args.iter().map(|s| (*s).to_owned()).collect(),
        );
        self.calls.lock().unwrap().push(key.clone());
        self.responses
            .get(&key)
            .cloned()
            .unwrap_or(Err(RunError::NotFound))
    }
}

fn fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/models")
        .join(name);
    fs::read_to_string(path).unwrap()
}

fn setup_env() -> (TempDir, Roots, FleetPaths) {
    let dir = TempDir::new().unwrap();
    let home = dir.path().to_path_buf();
    let roots = Roots { home: home.clone() };

    let fleet_models_path = home.join("fleet-models.json");
    fs::write(
        &fleet_models_path,
        r#"{
  "allowed": {
    "claude-code": ["opus", "sonnet"],
    "agy": ["gemini-4-neon-*", "claude-opus-5-5-*"],
    "copilot": ["auto"],
    "opencode": ["zai-coding-plan/glm-*"]
  },
  "harnesses": {
    "agy": {
      "pools": {
        "gemini": ["gemini-*"],
        "claude": ["claude-*"]
      }
    }
  },
  "roles": {
    "plan": {
      "candidates": [
        { "harness": "agy", "model": "gemini-4-neon-high" },
        { "harness": "claude-code", "model": "opus" },
        { "harness": "copilot", "model": "auto" },
        { "harness": "opencode", "model": "zai-coding-plan/glm-5.3" }
      ]
    },
    "implement": {
      "candidates": [
        { "harness": "agy", "model": "gemini-4-neon-medium" },
        { "harness": "claude-code", "model": "sonnet" }
      ]
    }
  }
}"#,
    )
    .unwrap();

    // Synthetic Claude Code transcript inside the 7d window.
    let claude_dir = home.join(".claude/projects/demo");
    fs::create_dir_all(&claude_dir).unwrap();
    fs::write(
        claude_dir.join("session.jsonl"),
        r#"{"type":"assistant","timestamp":"2025-12-06T00:00:00Z","cwd":"/tmp/demo","sessionId":"s1","requestId":"r1","message":{"id":"m1","model":"claude-sonnet-4-5-20250929","usage":{"input_tokens":1000,"output_tokens":500,"cache_read_input_tokens":200,"cache_creation_input_tokens":0}}}
"#,
    )
    .unwrap();

    let fleet_paths = FleetPaths {
        models: fleet_models_path,
        state: home.join("fleet-route.json"),
    };
    (dir, roots, fleet_paths)
}

#[test]
fn discovers_cli_and_passive_harnesses_with_fleet_and_usage() {
    let (_dir, roots, fleet_paths) = setup_env();
    let runner = FakeRunner::new()
        .with_ok("agy", &["models"], &fixture("agy_models.txt"))
        .with_ok(
            "opencode",
            &["models", "zai-coding-plan"],
            &fixture("opencode_zai.txt"),
        );

    let report = build_report(
        &roots,
        &fleet_paths,
        &Prices::builtin(),
        ModelsConfig::default(),
        &runner,
        NOW_MS,
    );

    assert_eq!(report.schema_version, JSON_SCHEMA_VERSION);
    assert!(!report.offline);
    assert_eq!(report.window, Window::D7);
    assert_eq!(runner.call_count(), 2);

    // Malformed lines from both synthetic fixtures were warned about.
    assert_eq!(report.warnings.len(), 2);

    let agy = report
        .harnesses
        .iter()
        .find(|h| h.harness == "agy")
        .unwrap();
    assert!(!agy.stale);
    assert!(agy.error.is_none());
    assert_eq!(agy.models.len(), 3);
    let neon_high = agy
        .models
        .iter()
        .find(|m| m.id == "gemini-4-neon-high")
        .unwrap();
    assert_eq!(neon_high.pool.as_deref(), Some("gemini"));
    assert!(neon_high.allowed);
    assert_eq!(neon_high.roles, vec!["plan"]);
    assert_eq!(
        neon_high.sources,
        vec![ModelSource::Cli, ModelSource::FleetConfig]
    );
    let opus = agy
        .models
        .iter()
        .find(|m| m.id == "claude-opus-5-5-high")
        .unwrap();
    assert_eq!(opus.pool.as_deref(), Some("claude"));
    assert!(opus.allowed);
    assert!(opus.roles.is_empty());

    let oc = report
        .harnesses
        .iter()
        .find(|h| h.harness == "opencode")
        .unwrap();
    assert_eq!(oc.models.len(), 2);
    assert_eq!(oc.models[0].id, "zai-coding-plan/glm-5.3");
    assert_eq!(oc.models[0].roles, vec!["plan"]);

    let claude = report
        .harnesses
        .iter()
        .find(|h| h.harness == "claude-code")
        .unwrap();
    assert!(claude.list_command.is_none());
    let claude_ids: Vec<&str> = claude.models.iter().map(|m| m.id.as_str()).collect();
    assert!(claude_ids.contains(&"opus"));
    assert!(claude_ids.contains(&"sonnet"));
    assert!(claude_ids.contains(&"claude-sonnet-4-5-20250929"));
    assert!(!claude_ids.contains(&"haiku"));
    let seen = claude
        .models
        .iter()
        .find(|m| m.id == "claude-sonnet-4-5-20250929")
        .unwrap();
    assert_eq!(seen.sources, vec![ModelSource::LocalUsage]);
    assert_eq!(seen.usage.as_ref().unwrap().total, 1700);

    let copilot = report
        .harnesses
        .iter()
        .find(|h| h.harness == "copilot")
        .unwrap();
    assert!(copilot.list_command.is_none());
    assert_eq!(copilot.models.len(), 1);
    assert_eq!(copilot.models[0].id, "auto");
    assert_eq!(copilot.models[0].sources, vec![ModelSource::FleetConfig]);

    // Verify table rendering and JSON serialization both succeed cleanly.
    let mut table = Vec::new();
    write_table(&mut table, &report).unwrap();
    let rendered = String::from_utf8(table).unwrap();
    assert!(rendered.contains("agy — Antigravity"));
    assert!(rendered.contains("gemini-4-neon-high"));
    assert!(rendered.contains("claude-code — Claude Code (no list command"));

    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["schema_version"], JSON_SCHEMA_VERSION);
    assert_eq!(json["harnesses"].as_array().unwrap().len(), 4);
}

#[test]
fn cache_prevents_respawn_within_24h_and_refresh_forces_it() {
    let (_dir, roots, fleet_paths) = setup_env();
    let runner = FakeRunner::new()
        .with_ok("agy", &["models"], &fixture("agy_models.txt"))
        .with_ok(
            "opencode",
            &["models", "zai-coding-plan"],
            &fixture("opencode_zai.txt"),
        );

    let _ = build_report(
        &roots,
        &fleet_paths,
        &Prices::builtin(),
        ModelsConfig::default(),
        &runner,
        NOW_MS,
    );
    assert_eq!(runner.call_count(), 2);

    // 1 hour later: cache is fresh, no CLI spawned.
    let later = NOW_MS + 3_600_000;
    let cached = build_report(
        &roots,
        &fleet_paths,
        &Prices::builtin(),
        ModelsConfig::default(),
        &runner,
        later,
    );
    assert_eq!(runner.call_count(), 2);
    let agy = cached
        .harnesses
        .iter()
        .find(|h| h.harness == "agy")
        .unwrap();
    assert_eq!(agy.age_secs, Some(3600));
    assert!(!agy.stale);

    // Explicit --refresh forces a fresh fetch even while cache is young.
    let _ = build_report(
        &roots,
        &fleet_paths,
        &Prices::builtin(),
        ModelsConfig {
            refresh: true,
            ..ModelsConfig::default()
        },
        &runner,
        later,
    );
    assert_eq!(runner.call_count(), 4);
}

#[test]
fn offline_never_spawns_and_uses_cached_lists() {
    let (_dir, roots, fleet_paths) = setup_env();
    let runner = FakeRunner::new()
        .with_ok("agy", &["models"], &fixture("agy_models.txt"))
        .with_ok(
            "opencode",
            &["models", "zai-coding-plan"],
            &fixture("opencode_zai.txt"),
        );

    // Prime the cache online.
    let _ = build_report(
        &roots,
        &fleet_paths,
        &Prices::builtin(),
        ModelsConfig::default(),
        &runner,
        NOW_MS,
    );
    assert_eq!(runner.call_count(), 2);

    // Two days later with --offline and --refresh: still zero spawns, cached list kept and marked stale.
    let two_days_later = NOW_MS + (DEFAULT_MAX_AGE.as_millis() as i64) * 2;
    let report = build_report(
        &roots,
        &fleet_paths,
        &Prices::builtin(),
        ModelsConfig {
            offline: true,
            refresh: true,
            ..ModelsConfig::default()
        },
        &runner,
        two_days_later,
    );
    assert_eq!(runner.call_count(), 2);
    assert!(report.offline);
    let agy = report
        .harnesses
        .iter()
        .find(|h| h.harness == "agy")
        .unwrap();
    assert!(agy.stale);
    assert_eq!(agy.models.len(), 3);
}

#[test]
fn missing_cli_timeout_and_nonzero_exit_preserve_last_good_cache() {
    let (_dir, roots, fleet_paths) = setup_env();
    let ok_runner = FakeRunner::new()
        .with_ok("agy", &["models"], &fixture("agy_models.txt"))
        .with_ok(
            "opencode",
            &["models", "zai-coding-plan"],
            &fixture("opencode_zai.txt"),
        );
    let _ = build_report(
        &roots,
        &fleet_paths,
        &Prices::builtin(),
        ModelsConfig::default(),
        &ok_runner,
        NOW_MS,
    );

    // Next day: agy missing from PATH, opencode times out.
    let next_day = NOW_MS + DEFAULT_MAX_AGE.as_millis() as i64 + 1000;
    let failing_runner = FakeRunner::new()
        .with_result("agy", &["models"], Err(RunError::NotFound))
        .with_result(
            "opencode",
            &["models", "zai-coding-plan"],
            Err(RunError::Timeout(Duration::from_secs(10))),
        );

    let report = build_report(
        &roots,
        &fleet_paths,
        &Prices::builtin(),
        ModelsConfig::default(),
        &failing_runner,
        next_day,
    );

    let agy = report
        .harnesses
        .iter()
        .find(|h| h.harness == "agy")
        .unwrap();
    assert!(agy.stale);
    assert!(agy.error.as_deref().unwrap().contains("not found on PATH"));
    assert_eq!(agy.models.len(), 3);

    let oc = report
        .harnesses
        .iter()
        .find(|h| h.harness == "opencode")
        .unwrap();
    assert!(oc.stale);
    assert!(oc.error.as_deref().unwrap().contains("timed out"));
    assert_eq!(oc.models.len(), 2);

    // Non-zero exit also preserves cache.
    let err_runner = FakeRunner::new()
        .with_result(
            "agy",
            &["models"],
            Ok(CommandOutput {
                status: Some(1),
                stdout: String::new(),
                stderr: "auth expired".to_owned(),
            }),
        )
        .with_ok(
            "opencode",
            &["models", "zai-coding-plan"],
            &fixture("opencode_zai.txt"),
        );
    let report2 = build_report(
        &roots,
        &fleet_paths,
        &Prices::builtin(),
        ModelsConfig {
            refresh: true,
            ..ModelsConfig::default()
        },
        &err_runner,
        next_day + 5000,
    );
    let agy2 = report2
        .harnesses
        .iter()
        .find(|h| h.harness == "agy")
        .unwrap();
    assert!(agy2.stale);
    assert!(agy2.error.as_deref().unwrap().contains("auth expired"));
    assert_eq!(agy2.models.len(), 3);
}

#[test]
fn all_providers_flag_queries_all_opencode_providers() {
    let (_dir, roots, fleet_paths) = setup_env();
    let runner = FakeRunner::new()
        .with_ok("agy", &["models"], &fixture("agy_models.txt"))
        .with_ok("opencode", &["models"], &fixture("opencode_all.txt"));

    let report = build_report(
        &roots,
        &fleet_paths,
        &Prices::builtin(),
        ModelsConfig {
            all_providers: true,
            ..ModelsConfig::default()
        },
        &runner,
        NOW_MS,
    );

    assert!(report.all_providers);
    assert!(runner
        .calls()
        .contains(&("opencode".to_owned(), vec!["models".to_owned()])));
    let oc = report
        .harnesses
        .iter()
        .find(|h| h.harness == "opencode")
        .unwrap();
    let ids: Vec<&str> = oc.models.iter().map(|m| m.id.as_str()).collect();
    assert!(ids.contains(&"openai/gemma-local"));
    assert!(ids.contains(&"opencode/mini-free"));
    assert!(ids.contains(&"zai-coding-plan/glm-5.3"));
}
