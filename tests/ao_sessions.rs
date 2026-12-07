use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tempfile::TempDir;
use toktop::ao::{collect_report, write_table, AoConfig, AoOptions, AoReport, ValueSource};
use toktop::fleet::FleetPaths;
use toktop::pricing::Prices;
use toktop::quota::runner::{CommandOutput, CommandRunner, RunError};
use toktop::sources::Roots;
use toktop::usage::{parse_timestamp_ms, Window};

struct FakeRunner {
    responses: BTreeMap<Vec<String>, Result<CommandOutput, RunError>>,
    calls: AtomicUsize,
}

impl FakeRunner {
    fn new() -> Self {
        Self {
            responses: BTreeMap::new(),
            calls: AtomicUsize::new(0),
        }
    }

    fn ok(mut self, args: &[&str], stdout: &str) -> Self {
        let key: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        self.responses.insert(
            key,
            Ok(CommandOutput {
                status: Some(0),
                stdout: stdout.to_owned(),
                stderr: String::new(),
            }),
        );
        self
    }

    fn err(mut self, args: &[&str], err: RunError) -> Self {
        let key: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        self.responses.insert(key, Err(err));
        self
    }

    fn exit(mut self, args: &[&str], code: i32, stderr: &str) -> Self {
        let key: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        self.responses.insert(
            key,
            Ok(CommandOutput {
                status: Some(code),
                stdout: String::new(),
                stderr: stderr.to_owned(),
            }),
        );
        self
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl CommandRunner for FakeRunner {
    fn run(
        &self,
        program: &str,
        args: &[&str],
        _timeout: Duration,
    ) -> Result<CommandOutput, RunError> {
        assert_eq!(program, "ao", "tests must only invoke ao via fake runner");
        self.calls.fetch_add(1, Ordering::SeqCst);
        let key: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        self.responses.get(&key).cloned().unwrap_or_else(|| {
            Ok(CommandOutput {
                status: Some(1),
                stdout: String::new(),
                stderr: format!("unexpected args: {key:?}"),
            })
        })
    }
}

fn setup_fleet(dir: &TempDir) -> FleetPaths {
    let models = dir.path().join("fleet-models.json");
    fs::write(
        &models,
        r#"{
          "allowed": {
            "agy": ["gemini-*", "claude-*"],
            "claude-code": ["claude-*"]
          },
          "harnesses": {
            "agy": {
              "pools": {
                "gemini": ["gemini-*"],
                "claude": ["claude-*"]
              }
            },
            "claude-code": {}
          },
          "roles": {
            "implement": {
              "agents": ["developer"],
              "candidates": [
                { "harness": "claude-code", "model": "claude-opus-*", "effort": "medium" }
              ]
            }
          }
        }"#,
    )
    .unwrap();
    FleetPaths {
        models,
        state: dir.path().join("fleet-route.json"),
    }
}

fn write_agy_log(roots: &Roots, filename: &str, content: &str) {
    let dir = roots.home.join(".gemini/antigravity-acp/log");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(filename), content).unwrap();
}

fn write_claude_transcript(roots: &Roots, slug: &str, content: &str) {
    let dir = roots.home.join(".claude/projects").join(slug);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("session.jsonl"), content).unwrap();
}

fn now() -> i64 {
    parse_timestamp_ms("2026-12-07T06:30:00Z").unwrap()
}

#[test]
fn joins_agy_switches_claude_transcripts_history_and_never_reports_agy_default() {
    let tmp = TempDir::new().unwrap();
    let roots = Roots {
        home: tmp.path().to_path_buf(),
    };
    let fleet_paths = setup_fleet(&tmp);
    let config = AoConfig {
        cache_path: tmp.path().join("cache/ao.json"),
        offline: false,
        timeout: Duration::from_secs(10),
        interval: Duration::from_secs(300),
    };

    // agy log for toktop-74: startup default is High, actual switch is Medium, then switches to Claude Opus 5.5 (High).
    write_agy_log(
        &roots,
        "acp-server-20261207-1001.log",
        "\
I1207 05:00:00.001 10 server.go:1] workspace=/home/test/.ao/data/worktrees/toktop/toktop-74
I1207 05:00:00.002 10 config_options.go:217] Setting default model override: Gemini 4 Neon (High)
I1207 05:00:01.003 10 config_options.go:51] Switching model in session u1 to: Gemini 4 Neon (Medium) (enum: MODEL_G4M)
I1207 05:10:01.004 10 config_options.go:51] Switching model in session u1 to: Claude Opus 5.5 (High) (enum: MODEL_C5H)
",
    );

    // agy log for toktop-76: ONLY startup default, NO switch -> must report unknown (empty models).
    write_agy_log(
        &roots,
        "acp-server-20261207-1002.log",
        "\
I1207 05:20:00.001 11 server.go:1] workspace=/home/test/.ao/data/worktrees/toktop/toktop-76
I1207 05:20:00.002 11 config_options.go:217] Setting default model override: Gemini 4 Neon (High)
",
    );

    // Claude Code transcript for comecuenta-3 (with a malformed line that should be tolerated).
    write_claude_transcript(
        &roots,
        "-home-test--ao-data-worktrees-comecuenta-comecuenta-3",
        &format!(
            "{}\n{}\n",
            "{not valid json",
            r#"{"type":"assistant","timestamp":"2026-12-07T06:00:00Z","sessionId":"s-cc-1","requestId":"req-1","cwd":"/home/test/.ao/data/worktrees/comecuenta/comecuenta-3","message":{"id":"msg-1","model":"claude-opus-5-5","usage":{"input_tokens":10000,"output_tokens":2000,"cache_creation_input_tokens":0,"cache_read_input_tokens":5000}}}"#
        ),
    );

    let ls_json = r#"{
      "data": [
        {
          "id": "toktop-74",
          "projectId": "toktop",
          "role": "worker",
          "harness": "agy",
          "displayName": "toktop: list models",
          "status": "working",
          "branch": "feat/88-models-list",
          "prs": [{"number": 90, "ci": "passing", "review": "approved"}],
          "isTerminated": false,
          "lastActivityAt": "2026-12-07T06:10:00Z"
        },
        {
          "id": "toktop-76",
          "projectId": "toktop",
          "role": "worker",
          "harness": "agy",
          "displayName": "toktop: idle session",
          "status": "idle",
          "branch": "ao/idle/root",
          "prs": [],
          "isTerminated": false,
          "lastActivityAt": "2026-12-07T06:12:00Z"
        },
        {
          "id": "comecuenta-3",
          "projectId": "comecuenta",
          "role": "worker",
          "harness": "claude-code",
          "displayName": "comecuenta: receipts",
          "status": "idle",
          "branch": "feat/14-receipts",
          "prs": [],
          "isTerminated": false,
          "lastActivityAt": "2026-12-07T06:05:00Z"
        },
        {
          "id": "toktop-10",
          "projectId": "toktop",
          "role": "orchestrator",
          "harness": "claude-code",
          "displayName": "toktop orchestrator",
          "status": "idle",
          "branch": "main",
          "prs": [],
          "isTerminated": false,
          "lastActivityAt": "2026-12-07T06:15:00Z"
        }
      ]
    }"#;

    let runner = FakeRunner::new()
        .ok(&["session", "ls", "--json"], ls_json)
        .ok(
            &["session", "get", "toktop-74", "--json"],
            r#"{"session":{"branch":"feat/88-models-list","mode":"chat"}}"#,
        )
        .ok(
            &["session", "get", "toktop-76", "--json"],
            r#"{"session":{"branch":"ao/idle/root","mode":"chat"}}"#,
        )
        .ok(
            &["session", "get", "comecuenta-3", "--json"],
            r#"{"session":{"branch":"feat/14-receipts","mode":"chat"}}"#,
        )
        .ok(
            &["session", "get", "toktop-10", "--json"],
            r#"{"session":{"branch":"main","kind":"orchestrator"}}"#,
        )
        // Multi-turn history for toktop-74: page 1 is turn 3 of 3, offset 2 is turn 1 of 3.
        .ok(
            &["session", "history", "toktop-74", "--limit", "1"],
            "## Turn 3 of 3  2026-12-07T06:09:00Z\nUser:\nPush now.\n",
        )
        .ok(
            &[
                "session",
                "history",
                "toktop-74",
                "--offset",
                "2",
                "--limit",
                "1",
            ],
            "## Turn 1 of 3  2026-12-07T05:00:00Z\nUser:\nAct directly as the developer agent.\n",
        )
        .ok(
            &["session", "history", "toktop-76", "--limit", "1"],
            "## Turn 1 of 1  2026-12-07T05:20:00Z\nUser:\nHello without fleet header.\n",
        )
        .ok(
            &["session", "history", "comecuenta-3", "--limit", "1"],
            "## Turn 1 of 1  2026-12-07T05:30:00Z\nUser:\nAct directly as the tech-lead agent.\n",
        )
        .ok(
            &["project", "get", "toktop", "--json"],
            r#"{"project":{"config":{"worker":{"agent":"agy","agentConfig":{"model":"gemini-4-neon-medium"}},"orchestrator":{"agent":"claude-code","agentConfig":{"model":"sonnet","effort":"low"}}}}}"#,
        )
        .ok(
            &["project", "get", "comecuenta", "--json"],
            r#"{"project":{"config":{"worker":{"agent":"claude-code","agentConfig":{"model":"claude-opus-5-5","effort":"high"}}}}}"#,
        );

    let report = collect_report(
        &roots,
        &fleet_paths,
        &Prices::builtin(),
        &config,
        &runner,
        &AoOptions::default(),
        now(),
    );

    assert!(!report.stale);
    assert!(report.error.is_none());
    assert_eq!(report.sessions.len(), 4);

    // toktop-74: agy with 2 switches, never default High alone.
    let s74 = report
        .sessions
        .iter()
        .find(|s| s.id == "toktop-74")
        .unwrap();
    assert_eq!(s74.agent.as_deref(), Some("developer"));
    assert_eq!(s74.plan.as_deref(), Some("agy / claude, gemini"));
    assert_eq!(s74.feature.issue, Some(88));
    assert_eq!(s74.feature.prs.len(), 1);
    assert_eq!(s74.feature.prs[0].number, 90);
    assert_eq!(s74.models.len(), 2);
    assert_eq!(s74.models[0].model, "Gemini 4 Neon");
    assert_eq!(s74.models[0].effort.as_deref(), Some("medium"));
    assert_eq!(s74.models[0].model_source, ValueSource::Log);
    assert_eq!(s74.models[1].model, "Claude Opus 5.5");
    assert_eq!(s74.models[1].effort.as_deref(), Some("high"));

    // toktop-76: agy startup default ONLY -> models must be empty, agent unknown.
    let s76 = report
        .sessions
        .iter()
        .find(|s| s.id == "toktop-76")
        .unwrap();
    assert!(
        s76.models.is_empty(),
        "startup default must never be reported"
    );
    assert!(s76.agent.is_none());
    assert_eq!(s76.plan.as_deref(), Some("agy"));
    assert_eq!(s76.feature.issue, None);

    // Unknown fields must serialize as explicit JSON null rather than being omitted.
    let s76_json = serde_json::to_value(s76).unwrap();
    assert_eq!(s76_json.get("agent"), Some(&serde_json::Value::Null));
    assert_eq!(
        s76_json.get("feature").and_then(|f| f.get("issue")),
        Some(&serde_json::Value::Null)
    );
    assert_eq!(s76_json.get("cost_usd"), Some(&serde_json::Value::Null));

    // comecuenta-3: Claude transcript model + project config effort + tokens/cost.
    let s3 = report
        .sessions
        .iter()
        .find(|s| s.id == "comecuenta-3")
        .unwrap();
    assert_eq!(s3.agent.as_deref(), Some("tech-lead"));
    assert_eq!(s3.feature.issue, Some(14));
    assert_eq!(s3.models.len(), 1);
    assert_eq!(s3.models[0].model, "claude-opus-5-5");
    assert_eq!(s3.models[0].model_source, ValueSource::Transcript);
    assert_eq!(s3.models[0].effort.as_deref(), Some("high"));
    assert_eq!(s3.models[0].effort_source, Some(ValueSource::Config));
    assert_eq!(s3.totals.total(), 17_000);
    assert!(s3.cost_usd.is_some());

    // toktop-10: orchestrator role -> agent = orchestrator.
    let s10 = report
        .sessions
        .iter()
        .find(|s| s.id == "toktop-10")
        .unwrap();
    assert_eq!(s10.agent.as_deref(), Some("orchestrator"));

    // --project filter
    let filtered = collect_report(
        &roots,
        &fleet_paths,
        &Prices::builtin(),
        &AoConfig {
            offline: true,
            ..config.clone()
        },
        &FakeRunner::new(),
        &AoOptions {
            project: Some("comecuenta".to_owned()),
            include_terminated: false,
            window: Window::All,
        },
        now(),
    );
    assert_eq!(filtered.sessions.len(), 1);
    assert_eq!(filtered.sessions[0].id, "comecuenta-3");
}

#[test]
fn secret_env_tokens_never_appear_in_json_table_or_cache() {
    let tmp = TempDir::new().unwrap();
    let roots = Roots {
        home: tmp.path().to_path_buf(),
    };
    let fleet_paths = setup_fleet(&tmp);
    let cache_path = tmp.path().join("cache/ao.json");
    let config = AoConfig {
        cache_path: cache_path.clone(),
        offline: false,
        timeout: Duration::from_secs(10),
        interval: Duration::from_secs(300),
    };

    const FAKE_GH_TOKEN: &str = "ghp_FAKE_SECRET_TOKEN_DO_NOT_LEAK_987654321";
    const FAKE_API_KEY: &str = "sk-fake-secret-do-not-leak-000";

    let project_json = format!(
        r#"{{
          "project": {{
            "id": "toktop",
            "config": {{
              "env": {{
                "GH_TOKEN": "{FAKE_GH_TOKEN}",
                "OPENAI_API_KEY": "{FAKE_API_KEY}"
              }},
              "worker": {{
                "agent": "claude-code",
                "agentConfig": {{ "model": "claude-opus-5-5", "effort": "high" }}
              }}
            }}
          }}
        }}"#
    );

    let runner = FakeRunner::new()
        .ok(
            &["session", "ls", "--json"],
            r#"{"data":[{"id":"toktop-99","projectId":"toktop","role":"worker","harness":"claude-code","status":"idle","isTerminated":false}]}"#,
        )
        .ok(&["session", "get", "toktop-99", "--json"], r#"{"session":{}}"#)
        .ok(&["session", "history", "toktop-99", "--limit", "1"], "")
        .ok(&["project", "get", "toktop", "--json"], &project_json);

    let report: AoReport = collect_report(
        &roots,
        &fleet_paths,
        &Prices::builtin(),
        &config,
        &runner,
        &AoOptions::default(),
        now(),
    );

    let json_out = serde_json::to_string_pretty(&report).unwrap();
    let mut table_buf = Vec::new();
    write_table(&mut table_buf, &report, now()).unwrap();
    let table_out = String::from_utf8(table_buf).unwrap();
    let cache_out = fs::read_to_string(&cache_path).unwrap();

    for (label, text) in [
        ("json", &json_out),
        ("table", &table_out),
        ("cache", &cache_out),
    ] {
        assert!(
            !text.contains(FAKE_GH_TOKEN),
            "GH_TOKEN leaked into {label}"
        );
        assert!(!text.contains(FAKE_API_KEY), "API_KEY leaked into {label}");
    }
}

#[test]
fn offline_never_spawns_and_errors_preserve_cached_sessions_as_stale() {
    let tmp = TempDir::new().unwrap();
    let roots = Roots {
        home: tmp.path().to_path_buf(),
    };
    let fleet_paths = setup_fleet(&tmp);
    let cache_path = tmp.path().join("cache/ao.json");
    let config = AoConfig {
        cache_path,
        offline: false,
        timeout: Duration::from_secs(10),
        interval: Duration::from_secs(300),
    };

    // Populate cache once.
    let runner_ok = FakeRunner::new()
        .ok(
            &["session", "ls", "--json"],
            r#"{"data":[{"id":"toktop-1","projectId":"toktop","role":"worker","harness":"agy","status":"idle","isTerminated":false}]}"#,
        )
        .ok(&["session", "get", "toktop-1", "--json"], r#"{"session":{}}"#)
        .ok(&["session", "history", "toktop-1", "--limit", "1"], "")
        .ok(&["project", "get", "toktop", "--json"], r#"{"project":{"config":{}}}"#);
    let first = collect_report(
        &roots,
        &fleet_paths,
        &Prices::builtin(),
        &config,
        &runner_ok,
        &AoOptions::default(),
        now(),
    );
    assert_eq!(first.sessions.len(), 1);
    assert!(!first.stale);

    // Offline must never invoke runner and still returns cached session.
    let runner_offline = FakeRunner::new();
    let offline_report = collect_report(
        &roots,
        &fleet_paths,
        &Prices::builtin(),
        &AoConfig {
            offline: true,
            ..config.clone()
        },
        &runner_offline,
        &AoOptions::default(),
        now() + 60_000,
    );
    assert_eq!(runner_offline.call_count(), 0);
    assert_eq!(offline_report.sessions.len(), 1);
    assert!(!offline_report.stale);

    // Repeat online call within interval must skip spawning and reuse cache (ADR 0004 rule 7).
    let runner_within_interval = FakeRunner::new();
    let cached_again = collect_report(
        &roots,
        &fleet_paths,
        &Prices::builtin(),
        &config,
        &runner_within_interval,
        &AoOptions::default(),
        now() + 60_000,
    );
    assert_eq!(runner_within_interval.call_count(), 0);
    assert_eq!(cached_again.sessions.len(), 1);
    assert!(!cached_again.stale);

    // Timeout / NotFound / non-zero exit (past interval) preserve cached sessions and mark stale.
    for (idx, runner_fail) in [
        FakeRunner::new().err(&["session", "ls", "--json"], RunError::NotFound),
        FakeRunner::new().err(
            &["session", "ls", "--json"],
            RunError::Timeout(Duration::from_secs(10)),
        ),
        FakeRunner::new().exit(&["session", "ls", "--json"], 2, "daemon unavailable"),
        FakeRunner::new().ok(&["session", "ls", "--json"], "{not json"),
    ]
    .into_iter()
    .enumerate()
    {
        let attempt_time = now() + (idx as i64 + 1) * 301_000;
        let failed = collect_report(
            &roots,
            &fleet_paths,
            &Prices::builtin(),
            &config,
            &runner_fail,
            &AoOptions::default(),
            attempt_time,
        );
        assert_eq!(runner_fail.call_count(), 1);
        assert_eq!(failed.sessions.len(), 1);
        assert!(failed.stale);
        assert!(failed.error.is_some());
    }
}

#[test]
fn claude_effort_falls_back_to_fleet_models_role_when_project_config_has_none() {
    let tmp = TempDir::new().unwrap();
    let roots = Roots {
        home: tmp.path().to_path_buf(),
    };
    let fleet_paths = setup_fleet(&tmp);
    let config = AoConfig {
        cache_path: tmp.path().join("cache/ao.json"),
        offline: false,
        timeout: Duration::from_secs(10),
        interval: Duration::from_secs(300),
    };

    write_claude_transcript(
        &roots,
        "-home-test--ao-data-worktrees-toktop-toktop-55",
        r#"{"type":"assistant","timestamp":"2026-12-07T06:00:00Z","sessionId":"s-55","requestId":"r-55","cwd":"/home/test/.ao/data/worktrees/toktop/toktop-55","message":{"id":"m-55","model":"claude-opus-5-5","usage":{"input_tokens":1000,"output_tokens":500,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}}"#,
    );

    let runner = FakeRunner::new()
        .ok(
            &["session", "ls", "--json"],
            r#"{"data":[{"id":"toktop-55","projectId":"toktop","role":"worker","harness":"claude-code","status":"working","isTerminated":false}]}"#,
        )
        .ok(&["session", "get", "toktop-55", "--json"], r#"{"session":{}}"#)
        .ok(
            &["session", "history", "toktop-55", "--limit", "1"],
            "## Turn 1 of 1\nUser:\nAct directly as the developer agent.\n",
        )
        .ok(
            &["project", "get", "toktop", "--json"],
            r#"{"project":{"config":{}}}"#,
        );

    let report = collect_report(
        &roots,
        &fleet_paths,
        &Prices::builtin(),
        &config,
        &runner,
        &AoOptions::default(),
        now(),
    );
    let s = &report.sessions[0];
    assert_eq!(s.models.len(), 1);
    assert_eq!(s.models[0].effort.as_deref(), Some("medium"));
    assert_eq!(s.models[0].effort_source, Some(ValueSource::FleetConfig));
    let _ = PathBuf::from(&config.cache_path);
}
