use std::path::PathBuf;

use crossterm::event::KeyCode;
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use toktop::fleet::FleetPaths;
use toktop::sources::{CollectedSource, Harness, Roots, Status};
use toktop::tui::projects::{
    agy_unattributed_share, format_agy_unattributed_share, format_cache, format_cost, format_share,
    shorten_left, AgyUnattributedShare,
};
use toktop::tui::{self, action_for, Action, App, Outcome, View};
use toktop::usage::{
    parse_timestamp_ms, usage_by_project, usage_by_project_in_window, UsageEvent, UsageTotals,
    Window,
};

fn now() -> i64 {
    parse_timestamp_ms("2026-01-20T00:00:00Z").unwrap()
}

fn ts(hours_ago: i64) -> String {
    let hours_into_month = 20 * 24 - hours_ago;
    let (day, hour) = (hours_into_month / 24, hours_into_month % 24);
    format!("2026-01-{day:02}T{hour:02}:00:00Z")
}

fn event(harness: Harness, project: &str, model: &str, hours_ago: i64, input: u64) -> UsageEvent {
    event_with_totals(
        harness,
        project,
        model,
        hours_ago,
        UsageTotals {
            input,
            ..UsageTotals::default()
        },
    )
}

fn event_with_totals(
    harness: Harness,
    project: &str,
    model: &str,
    hours_ago: i64,
    totals: UsageTotals,
) -> UsageEvent {
    UsageEvent {
        harness,
        model: model.to_owned(),
        project: project.to_owned(),
        cwd: None,
        subagent: None,
        session: "sess-1".to_owned(),
        timestamp: ts(hours_ago),
        input: totals.input,
        output: totals.output,
        cache_read: totals.cache_read,
        cache_write: totals.cache_write,
    }
}

fn source(harness: Harness, status: Status, events: Vec<UsageEvent>) -> CollectedSource {
    CollectedSource {
        harness,
        status,
        paths: if status == Status::NotFound {
            Vec::new()
        } else {
            vec![PathBuf::from(format!("/synthetic/{}", harness.name()))]
        },
        events,
        warnings: 0,
        hint: None,
    }
}

fn screen(width: u16, height: u16, app: &App, roots: &Roots) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    let fleet_paths = FleetPaths::from_env(roots);
    terminal
        .draw(|frame| tui::draw(frame, app, roots, &fleet_paths, now()))
        .unwrap();
    let buffer = terminal.backend().buffer();
    buffer
        .content()
        .chunks(usize::from(width))
        .map(|line| line.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn usage_by_project_sorts_descending_with_harness_split_and_cost() {
    let events = vec![
        event(
            Harness::ClaudeCode,
            "/work/small",
            "claude-sonnet-4",
            1,
            100_000,
        ),
        event(
            Harness::ClaudeCode,
            "/work/big",
            "claude-opus-5-5",
            2,
            1_000_000,
        ),
        event(
            Harness::Opencode,
            "/work/big",
            "anthropic/claude-sonnet-4",
            2,
            500_000,
        ),
        event(
            Harness::Agy,
            "unattributed",
            "gemini-4-neon-high",
            1,
            300_000,
        ),
        event(
            Harness::ClaudeCode,
            "/work/mixed",
            "claude-sonnet-4",
            1,
            200_000,
        ),
        event(
            Harness::Agy,
            "/work/mixed",
            "gemini-4-neon-high",
            1,
            200_000,
        ),
    ];

    let projects = usage_by_project(&events);
    let names: Vec<&str> = projects.iter().map(|p| p.project.as_str()).collect();
    assert_eq!(
        names,
        vec!["/work/big", "/work/mixed", "unattributed", "/work/small"]
    );

    let big = &projects[0];
    assert_eq!(big.totals.total(), 1_500_000);
    assert_eq!(big.harnesses.len(), 2);
    assert_eq!(big.harnesses[0].harness, Harness::ClaudeCode);
    assert_eq!(big.harnesses[0].totals.total(), 1_000_000);
    assert_eq!(big.harnesses[1].harness, Harness::Opencode);
    assert_eq!(big.harnesses[1].totals.total(), 500_000);
    assert!((big.cost_usd.unwrap() - 5.50).abs() < 1e-6);
    assert!(big.unpriced_models.is_empty());
    assert_eq!(format_share(big), "cc 67 oc 33");
    assert_eq!(format_cost(big), "$5.50");

    let mixed = &projects[1];
    assert_eq!(mixed.totals.total(), 400_000);
    assert!((mixed.cost_usd.unwrap() - 0.60).abs() < 1e-6);
    assert!(mixed.unpriced_models.contains("gemini-4-neon-high"));
    assert_eq!(format_cost(mixed), "$0.60*");

    let unattr = &projects[2];
    assert_eq!(unattr.totals.total(), 300_000);
    assert_eq!(unattr.cost_usd, None);
    assert!(unattr.unpriced_models.contains("gemini-4-neon-high"));
    assert_eq!(format_cost(unattr), "n/a");
}

#[test]
fn usage_by_project_tie_breaks_by_name_and_normalizes_blank_project() {
    let events = vec![
        event(Harness::ClaudeCode, "zeta", "claude-sonnet-4", 1, 100),
        event(Harness::ClaudeCode, "alpha", "claude-sonnet-4", 1, 100),
        event(Harness::Opencode, "   ", "claude-sonnet-4", 1, 50),
    ];

    let projects = usage_by_project(&events);
    let names: Vec<&str> = projects.iter().map(|p| p.project.as_str()).collect();
    assert_eq!(names, vec!["alpha", "zeta", "unattributed"]);
}

#[test]
fn usage_by_project_counts_all_token_kinds_in_totals_and_cost() {
    let events = vec![
        event_with_totals(
            Harness::ClaudeCode,
            "/work/cache-heavy",
            "claude-opus-5-5",
            1,
            UsageTotals {
                input: 100_000,
                output: 50_000,
                cache_read: 800_000,
                cache_write: 50_000,
            },
        ),
        event(
            Harness::ClaudeCode,
            "/work/input-only",
            "claude-opus-5-5",
            1,
            500_000,
        ),
    ];

    let projects = usage_by_project(&events);
    assert_eq!(projects[0].project, "/work/cache-heavy");
    assert_eq!(projects[0].totals.total(), 1_000_000);
    assert!(projects[0].cost_usd.unwrap() > 0.0);
}

#[test]
fn usage_by_project_in_window_filters_by_selected_window() {
    let collected = vec![
        source(
            Harness::ClaudeCode,
            Status::Found,
            vec![
                event(
                    Harness::ClaudeCode,
                    "/work/recent",
                    "claude-sonnet-4",
                    2,
                    1_000,
                ),
                event(
                    Harness::ClaudeCode,
                    "/work/older",
                    "claude-sonnet-4",
                    72,
                    5_000,
                ),
            ],
        ),
        source(Harness::Agy, Status::NotFound, Vec::new()),
    ];

    let h24 = usage_by_project_in_window(&collected, Window::H24, now());
    assert_eq!(h24.len(), 1);
    assert_eq!(h24[0].project, "/work/recent");

    let d7 = usage_by_project_in_window(&collected, Window::D7, now());
    assert_eq!(d7.len(), 2);
    assert_eq!(d7[0].project, "/work/older");
    assert_eq!(d7[1].project, "/work/recent");
}

#[test]
fn projects_key_toggles_view_and_window_keys_stay_in_projects() {
    let mut app = App::default();
    assert_eq!(action_for(KeyCode::Char('p')), Some(Action::ToggleProjects));

    assert_eq!(app.apply(Action::ToggleProjects), Outcome::Continue);
    assert_eq!(app.view, View::Projects);

    assert_eq!(
        app.apply(Action::SelectWindow(Window::D7)),
        Outcome::Refresh
    );
    assert_eq!(app.window, Window::D7);
    assert_eq!(app.view, View::Projects);

    assert_eq!(app.apply(Action::NextWindow), Outcome::Refresh);
    assert_eq!(app.window, Window::D30);
    assert_eq!(app.view, View::Projects);

    assert_eq!(app.apply(Action::ToggleHeadroom), Outcome::Continue);
    assert_eq!(app.view, View::Headroom);

    assert_eq!(app.apply(Action::ToggleProjects), Outcome::Continue);
    assert_eq!(app.view, View::Projects);

    assert_eq!(app.apply(Action::ToggleProjects), Outcome::Continue);
    assert_eq!(app.view, View::Home);
}

#[test]
fn projects_view_renders_sorted_projects_with_harness_split_and_cost() {
    let roots = Roots {
        home: PathBuf::from("/synthetic-home"),
    };
    let collected = vec![
        source(
            Harness::ClaudeCode,
            Status::Found,
            vec![
                event(
                    Harness::ClaudeCode,
                    "/work/toktop",
                    "claude-opus-5-5",
                    1,
                    1_000_000,
                ),
                event(
                    Harness::ClaudeCode,
                    "/work/other",
                    "claude-sonnet-4",
                    2,
                    200_000,
                ),
            ],
        ),
        source(
            Harness::Agy,
            Status::Found,
            vec![event(
                Harness::Agy,
                "unattributed",
                "gemini-4-neon-high",
                3,
                500_000,
            )],
        ),
        source(
            Harness::Opencode,
            Status::Found,
            vec![event(
                Harness::Opencode,
                "/work/toktop",
                "anthropic/claude-sonnet-4",
                1,
                500_000,
            )],
        ),
    ];

    let app = App {
        view: View::Projects,
        window: Window::H24,
        collected: Some(collected),
        ..App::default()
    };

    let out = screen(110, 14, &app, &roots);
    for expected in [
        "toktop projects",
        "project",
        "tokens",
        "share %",
        "cost",
        "cache",
        "toktop",
        "1.5M",
        "cc 67 oc 33",
        "$5.50",
        "unattributed",
        "500.0k",
        "agy 100",
        "n/a",
        "other",
        "200.0k",
        "$0.60",
        "n/a = unpriced",
    ] {
        assert!(out.contains(expected), "{expected:?} missing:\n{out}");
    }

    assert!(!out.contains("/work/"), "full paths leaked:\n{out}");
    let pos_toktop = out.find("toktop  ").unwrap();
    let pos_unattr = out.find("unattributed ").unwrap();
    let pos_other = out.find("other").unwrap();
    assert!(
        pos_toktop < pos_unattr && pos_unattr < pos_other,
        "projects not in descending token order:\n{out}"
    );

    let min_out = screen(tui::MIN_WIDTH, tui::MIN_HEIGHT, &app, &roots);
    assert!(!min_out.contains("terminal too small"), "{min_out}");
    assert!(min_out.contains("toktop"), "{min_out}");
    assert!(min_out.contains("cache"), "{min_out}");
}

#[test]
fn projects_view_renders_empty_state_for_empty_window_and_loading() {
    let roots = Roots {
        home: PathBuf::from("/synthetic-home"),
    };

    let loading = screen(
        90,
        14,
        &App {
            view: View::Projects,
            window: Window::H24,
            collected: None,
            ..App::default()
        },
        &roots,
    );
    assert!(loading.contains("collecting usage"), "{loading}");

    let collected = vec![source(
        Harness::ClaudeCode,
        Status::Found,
        vec![event(
            Harness::ClaudeCode,
            "/work/older",
            "claude-sonnet-4",
            72,
            10_000,
        )],
    )];
    let empty_window = screen(
        90,
        14,
        &App {
            view: View::Projects,
            window: Window::H5,
            collected: Some(collected),
            ..App::default()
        },
        &roots,
    );
    assert!(
        empty_window.contains("No project usage in 5h."),
        "{empty_window}"
    );
    assert!(empty_window.contains("wider window"), "{empty_window}");
    assert!(
        !empty_window.contains("cache"),
        "table header shown in empty state:\n{empty_window}"
    );

    let no_data = screen(
        90,
        14,
        &App {
            view: View::Projects,
            window: Window::All,
            collected: Some(vec![source(
                Harness::ClaudeCode,
                Status::NotFound,
                Vec::new(),
            )]),
            ..App::default()
        },
        &roots,
    );
    assert!(no_data.contains("No project usage found."), "{no_data}");
    assert!(!no_data.contains("cache"), "{no_data}");
}

#[test]
fn projects_view_uses_pricing_toml_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let pricing_path = dir.path().join("pricing.toml");
    std::fs::write(
        &pricing_path,
        "[[price]]\nmodel = \"gemini-4-neon-*\"\ninput = 2.0\noutput = 10.0\ncache_read = 0.2\ncache_write = 0.0\n",
    )
    .unwrap();

    let collected = vec![source(
        Harness::Agy,
        Status::Found,
        vec![event(
            Harness::Agy,
            "unattributed",
            "gemini-4-neon-high",
            1,
            1_000_000,
        )],
    )];

    let mut terminal = Terminal::new(TestBackend::new(90, 14)).unwrap();
    terminal
        .draw(|frame| {
            toktop::tui::projects::render_with_pricing(
                frame,
                frame.area(),
                Window::H24,
                Some(&collected),
                &pricing_path,
                now(),
            )
        })
        .unwrap();
    let out: String = terminal
        .backend()
        .buffer()
        .content()
        .chunks(90)
        .map(|line| line.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");

    assert!(out.contains("$2.00"), "override price missing:\n{out}");
    assert!(!out.contains("n/a"), "unexpected n/a:\n{out}");
}

#[test]
fn usage_by_session_splits_per_session_and_filters_by_project() {
    use toktop::pricing::Prices;
    use toktop::usage::usage_by_session_with_prices;

    let mut a1 = event(Harness::ClaudeCode, "app", "claude-opus-5-5", 3, 100);
    a1.session = "s-a".to_owned();
    let mut a2 = event(Harness::ClaudeCode, "app", "claude-opus-5-5", 1, 50);
    a2.session = "s-a".to_owned();
    let mut b = event(Harness::ClaudeCode, "app", "mystery-model", 2, 500);
    b.session = "s-b".to_owned();
    let mut other = event(Harness::Opencode, "", "claude-opus-5-5", 2, 1);
    other.session = "s-c".to_owned();
    let events = [a1, a2, b, other];
    let prices = Prices::builtin();

    let app = usage_by_session_with_prices(&events, Some("app"), &prices);
    let ids: Vec<&str> = app.iter().map(|s| s.session.as_str()).collect();
    assert_eq!(ids, ["s-b", "s-a"]);
    assert_eq!(app[0].cost_usd, None);
    assert!(app[0].unpriced_models.contains("mystery-model"));
    assert_eq!(app[1].totals.input, 150);
    assert_eq!(app[1].last_activity, ts(1));
    assert!(app[1].cost_usd.unwrap() > 0.0);

    let unattributed = usage_by_session_with_prices(&events, Some("unattributed"), &prices);
    assert_eq!(unattributed.len(), 1);
    assert_eq!(unattributed[0].harness, Harness::Opencode);
    assert_eq!(
        usage_by_session_with_prices(&events, None, &prices).len(),
        3
    );
}

#[test]
fn agy_unattributed_share_computes_ratio_and_handles_edge_cases() {
    let mixed = usage_by_project(&[
        event(
            Harness::Agy,
            "/work/toktop",
            "gemini-4-neon-high",
            1,
            750_000,
        ),
        event(
            Harness::Agy,
            "unattributed",
            "gemini-4-neon-high",
            1,
            250_000,
        ),
        event(
            Harness::ClaudeCode,
            "unattributed",
            "claude-sonnet-4",
            1,
            900_000,
        ),
    ]);
    let share = agy_unattributed_share(&mixed).unwrap();
    assert_eq!(
        share,
        AgyUnattributedShare {
            unattributed: 250_000,
            total: 1_000_000,
        }
    );
    assert!((share.percent() - 25.0).abs() < 1e-6);
    assert_eq!(
        format_agy_unattributed_share(&share),
        "agy unattributed: 25.0% (250.0k / 1.0M)"
    );

    let all_attributed = usage_by_project(&[event(
        Harness::Agy,
        "/work/toktop",
        "gemini-4-neon-high",
        1,
        500_000,
    )]);
    assert_eq!(
        format_agy_unattributed_share(&agy_unattributed_share(&all_attributed).unwrap()),
        "agy unattributed: 0.0% (0 / 500.0k)"
    );

    let no_agy = usage_by_project(&[event(
        Harness::ClaudeCode,
        "/work/toktop",
        "claude-sonnet-4",
        1,
        500_000,
    )]);
    assert_eq!(agy_unattributed_share(&no_agy), None);
}

#[test]
fn projects_view_displays_unattributed_share_of_agy_tokens() {
    let roots = Roots {
        home: PathBuf::from("/synthetic-home"),
    };
    let collected = vec![
        source(
            Harness::ClaudeCode,
            Status::Found,
            vec![event(
                Harness::ClaudeCode,
                "/work/toktop",
                "claude-sonnet-4",
                1,
                1_000_000,
            )],
        ),
        source(
            Harness::Agy,
            Status::Found,
            vec![
                event(
                    Harness::Agy,
                    "/work/toktop",
                    "gemini-4-neon-high",
                    1,
                    750_000,
                ),
                event(
                    Harness::Agy,
                    "unattributed",
                    "gemini-4-neon-high",
                    1,
                    250_000,
                ),
            ],
        ),
    ];

    let app = App {
        view: View::Projects,
        window: Window::H24,
        collected: Some(collected),
        ..App::default()
    };
    let out = screen(110, 14, &app, &roots);
    assert!(
        out.contains("agy unattributed: 25.0% (250.0k / 1.0M)"),
        "unattributed share missing:\n{out}"
    );

    let min_out = screen(tui::MIN_WIDTH, tui::MIN_HEIGHT, &app, &roots);
    assert!(
        min_out.contains("agy unattributed: 25.0% (250.0k / 1.0M)"),
        "unattributed share missing at min size:\n{min_out}"
    );

    let claude_only = App {
        view: View::Projects,
        window: Window::H24,
        collected: Some(vec![source(
            Harness::ClaudeCode,
            Status::Found,
            vec![event(
                Harness::ClaudeCode,
                "/work/toktop",
                "claude-sonnet-4",
                1,
                100_000,
            )],
        )]),
        ..App::default()
    };
    let out_claude_only = screen(110, 14, &claude_only, &roots);
    assert!(
        !out_claude_only.contains("agy unattributed:"),
        "unexpected agy unattributed line without agy tokens:\n{out_claude_only}"
    );
}

const WT: &str = "/home/u/.ao/data/worktrees/toktop/toktop-7";

fn worktree_app(grouping_key: Option<KeyCode>) -> App {
    let mut a = event(
        Harness::ClaudeCode,
        "/work/toktop",
        "claude-sonnet-4",
        1,
        1_000,
    );
    a.session = "main".to_owned();
    let mut b = event(Harness::ClaudeCode, WT, "claude-sonnet-4", 2, 2_000);
    b.session = "wt".to_owned();
    let mut app = App {
        view: View::Projects,
        window: Window::H24,
        collected: Some(vec![source(Harness::ClaudeCode, Status::Found, vec![a, b])]),
        ..App::default()
    };
    if let Some(key) = grouping_key {
        app.handle_key_at(key, now());
    }
    app
}

#[test]
fn worktrees_roll_up_into_their_repo_and_w_toggles_separate_rows() {
    use toktop::usage::{project_group, worktree_repo, ProjectGrouping};
    assert_eq!(worktree_repo(WT), Some("toktop"));
    assert_eq!(worktree_repo("/work/toktop"), None);
    assert_eq!(project_group(WT, ProjectGrouping::Repo), "toktop");
    assert_eq!(
        project_group("/work/toktop/", ProjectGrouping::Repo),
        "toktop"
    );
    assert_eq!(
        project_group("unattributed", ProjectGrouping::Repo),
        "unattributed"
    );
    assert_eq!(project_group(WT, ProjectGrouping::Worktrees), WT);

    let roots = Roots {
        home: PathBuf::from("/synthetic-home"),
    };
    let rolled = screen(80, 14, &worktree_app(None), &roots);
    assert!(
        rolled.contains("3000"),
        "one combined row expected:\n{rolled}"
    );
    assert_eq!(rolled.matches("toktop  ").count(), 1, "{rolled}");
    assert!(!rolled.contains("toktop-7"), "{rolled}");

    let separate = screen(80, 14, &worktree_app(Some(KeyCode::Char('w'))), &roots);
    assert!(separate.contains("projects (worktrees)"), "{separate}");
    assert!(separate.contains("toktop/toktop-7"), "{separate}");
    assert!(separate.contains("2000"), "{separate}");
    assert!(separate.contains("1000"), "{separate}");
}

#[test]
fn repo_drilldown_lists_sessions_of_its_worktrees() {
    let mut app = worktree_app(None);
    app.handle_key_at(KeyCode::Enter, now());
    let roots = Roots {
        home: PathBuf::from("/synthetic-home"),
    };
    let out = screen(80, 14, &app, &roots);
    assert!(out.contains("sessions: toktop"), "{out}");
    assert!(out.contains("2000") && out.contains("1000"), "{out}");
}

#[test]
fn shorten_left_keeps_the_tail_and_cache_is_na_without_prompt_tokens() {
    assert_eq!(shorten_left("abcdef", 6), "abcdef");
    assert_eq!(shorten_left("abcdef", 4), "…def");
    let none = usage_by_project(&[event_with_totals(
        Harness::ClaudeCode,
        "/w/a",
        "claude-sonnet-4",
        1,
        UsageTotals {
            output: 10,
            ..UsageTotals::default()
        },
    )]);
    assert_eq!(format_cache(&none[0]), "n/a");
    let cc = usage_by_project(&[event_with_totals(
        Harness::ClaudeCode,
        "/w/a",
        "claude-sonnet-4",
        1,
        UsageTotals {
            input: 25,
            cache_read: 75,
            ..UsageTotals::default()
        },
    )]);
    assert_eq!(format_cache(&cc[0]), "75%");
}

#[test]
fn same_named_repos_in_separate_rows_stay_distinguishable() {
    let a = event(Harness::ClaudeCode, "/one/app", "claude-sonnet-4", 1, 100);
    let b = event(Harness::ClaudeCode, "/two/app", "claude-sonnet-4", 1, 90);
    let names = toktop::tui::projects::display_names(&[&a.project, &b.project], 30);
    assert_eq!(names, ["/one/app", "/two/app"]);
}
