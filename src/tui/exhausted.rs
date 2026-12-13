//! Home view: suggest `fleet-route mark <key> exhausted` when a quota window hits 0% left.
//! Never automatic: `m` stages the command, `y`/Enter runs it through the injected
//! [`MarkRunner`], anything else cancels. toktop never writes `fleet-route.json` (ADR 0003).

use ratatui::prelude::*;

use super::chrome::Key;
use super::theme::{self, Tone};
use crate::fleet::{FleetModels, FleetPaths, MarkCommand, MarkRunner, MarkState, RouteState};
use crate::quota::QuotaSnapshot;

pub const CONFIRM_KEYS: &[Key] = &[
    Key::new("y/Enter", "confirm", 0),
    Key::new("n/Esc", "cancel", 0),
];

/// One harness or pool that has a window at 0% left while fleet-route still routes to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    /// `claude-code`, `opencode` or `agy:gemini`: the key `fleet-route mark` takes.
    pub target: String,
    /// Index into the quota snapshots of the first snapshot with a 0% window for `target`.
    pub snapshot: usize,
    /// Further targets waiting behind this one.
    pub more: usize,
}

/// Outcome of the last `fleet-route mark` run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Feedback {
    pub ok: bool,
    pub message: String,
}

/// Suggestion, pending confirmation and last result for the home view.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExhaustedState {
    pub suggestion: Option<Suggestion>,
    pub pending: Option<MarkCommand>,
    pub feedback: Option<Feedback>,
}

/// The `fleet-route mark` key for a quota snapshot: the harness, or `harness:pool` when the
/// harness splits quota into pools (agy). `None` when the group matches no pool.
fn mark_key(models: &FleetModels, snap: &QuotaSnapshot) -> Option<String> {
    let harness = snap.harness.name();
    let config = models.harnesses.get(harness);
    match config.filter(|c| !c.pools.is_empty()) {
        None => Some(harness.to_owned()),
        Some(c) => c
            .pools
            .contains_key(&snap.group)
            .then(|| format!("{harness}:{}", snap.group)),
    }
}

/// Targets with a fresh 0%-left window and no active fleet-route mark, in snapshot order.
pub fn suggest(
    quota: &[QuotaSnapshot],
    models: &FleetModels,
    state: &RouteState,
    now_ms: i64,
) -> Option<Suggestion> {
    let active = |key: &str| state.marks.get(key).is_some_and(|m| m.is_active(now_ms));
    let mut found: Vec<(String, usize)> = Vec::new();
    for (i, snap) in quota.iter().enumerate() {
        if snap.stale || snap.error.is_some() {
            continue;
        }
        let empty = snap
            .windows
            .iter()
            .any(|w| !w.disabled && w.left_pct().is_some_and(|left| left <= 0.0));
        if !empty {
            continue;
        }
        let Some(key) = mark_key(models, snap) else {
            continue;
        };
        let harness = snap.harness.name();
        if active(&key) || active(harness) || found.iter().any(|(k, _)| *k == key) {
            continue;
        }
        found.push((key, i));
    }
    let mut found = found.into_iter();
    let (target, snapshot) = found.next()?;
    Some(Suggestion {
        target,
        snapshot,
        more: found.count(),
    })
}

impl ExhaustedState {
    /// Recompute the suggestion from the latest quota and what fleet-route currently says.
    /// Missing or unreadable fleet files mean no suggestion.
    pub fn refresh(&mut self, quota: &[QuotaSnapshot], paths: &FleetPaths, now_ms: i64) {
        self.suggestion = FleetModels::load(&paths.models).ok().and_then(|models| {
            let state = RouteState::load(&paths.state).state;
            suggest(quota, &models, &state, now_ms)
        });
    }

    /// `m`: stage the mark and ask for confirmation. Does nothing without a suggestion.
    pub fn begin(&mut self) {
        let Some(s) = &self.suggestion else {
            return;
        };
        self.feedback = None;
        self.pending = Some(MarkCommand {
            target: s.target.clone(),
            state: MarkState::Exhausted,
        });
    }

    /// Run the staged command. On failure the error is kept and nothing else changes.
    pub fn confirm(&mut self, runner: &dyn MarkRunner) {
        let Some(cmd) = self.pending.take() else {
            return;
        };
        self.feedback = Some(match runner.run(&cmd) {
            Ok(message) => Feedback { ok: true, message },
            Err(err) => Feedback {
                ok: false,
                message: err.to_string(),
            },
        });
    }

    pub fn cancel(&mut self) {
        self.pending = None;
    }

    /// The footer keys to show: the confirmation pair while a mark is staged.
    pub fn keys<'a>(&self, normal: &'a [Key]) -> &'a [Key] {
        if self.pending.is_some() {
            CONFIRM_KEYS
        } else {
            normal
        }
    }

    /// The line under the gauge rows: confirmation prompt, last result, or the suggestion.
    pub fn line(&self, width: usize) -> Option<Line<'static>> {
        let (text, tone) = if let Some(cmd) = &self.pending {
            (
                format!("  Run `{}`? [y/N]", cmd.display_command()),
                Tone::Warn,
            )
        } else if let Some(fb) = &self.feedback {
            let tone = if fb.ok { Tone::Ok } else { Tone::Exhausted };
            let prefix = if fb.ok { "ok" } else { "error" };
            (format!("  {prefix}: {}", fb.message), tone)
        } else if let Some(s) = &self.suggestion {
            let more = if s.more > 0 {
                format!(" (+{})", s.more)
            } else {
                String::new()
            };
            (
                format!(
                    "  {} quota 0% - press m to mark exhausted{more}",
                    Tone::Warn.symbol()
                ),
                Tone::Warn,
            )
        } else {
            return None;
        };
        Some(Line::from(Span::styled(
            clip(&text, width),
            theme::style(tone),
        )))
    }
}

fn clip(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(width.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::MarkError;
    use crate::quota::{QuotaWindow, WindowQuota};
    use crate::sources::Harness;
    use std::cell::RefCell;

    fn models() -> FleetModels {
        serde_json::from_str(
            r#"{"allowed":{"agy":["gemini-*"]},
                "harnesses":{"agy":{"pools":{"gemini":["gemini-*"],"claude":["claude-*"]}},
                             "claude-code":{}}}"#,
        )
        .unwrap()
    }

    fn snap(harness: Harness, group: &str, used: Option<f64>) -> QuotaSnapshot {
        QuotaSnapshot {
            harness,
            group: group.to_owned(),
            windows: vec![WindowQuota {
                used_pct: used,
                ..WindowQuota::unknown(QuotaWindow::FiveHour)
            }],
            fetched_at_ms: Some(0),
            source: "t".to_owned(),
            stale: false,
            error: None,
            plan: None,
        }
    }

    fn marked(key: &str) -> RouteState {
        RouteState::parse(&format!(r#"{{"marks":{{"{key}":{{"until":null}}}}}}"#)).unwrap()
    }

    #[test]
    fn zero_left_with_ok_state_suggests_the_pool_key() {
        let q = [snap(Harness::Agy, "claude", Some(100.0))];
        let s = suggest(&q, &models(), &RouteState::default(), 0).unwrap();
        assert_eq!(s.target, "agy:claude");
        assert_eq!(s.more, 0);
    }

    #[test]
    fn unpooled_harness_uses_the_harness_key() {
        let q = [snap(Harness::ClaudeCode, "default", Some(100.0))];
        let s = suggest(&q, &models(), &RouteState::default(), 0).unwrap();
        assert_eq!(s.target, "claude-code");
    }

    #[test]
    fn nothing_when_quota_is_left_unknown_or_stale() {
        let m = models();
        let none = RouteState::default();
        assert!(suggest(&[snap(Harness::Agy, "gemini", Some(99.0))], &m, &none, 0).is_none());
        assert!(suggest(&[snap(Harness::Agy, "gemini", None)], &m, &none, 0).is_none());
        let mut stale = snap(Harness::Agy, "gemini", Some(100.0));
        stale.stale = true;
        assert!(suggest(&[stale], &m, &none, 0).is_none());
    }

    #[test]
    fn nothing_when_already_marked_on_the_pool_or_the_harness() {
        let q = [snap(Harness::Agy, "gemini", Some(100.0))];
        assert!(suggest(&q, &models(), &marked("agy:gemini"), 0).is_none());
        assert!(suggest(&q, &models(), &marked("agy"), 0).is_none());
        let other_pool = suggest(&q, &models(), &marked("agy:claude"), 0);
        assert_eq!(other_pool.unwrap().target, "agy:gemini");
    }

    #[test]
    fn unknown_group_on_a_pooled_harness_has_no_key() {
        let q = [snap(Harness::Agy, "mystery", Some(100.0))];
        assert!(suggest(&q, &models(), &RouteState::default(), 0).is_none());
    }

    #[test]
    fn duplicate_targets_collapse_and_extras_are_counted() {
        let mut two = snap(Harness::ClaudeCode, "default", Some(100.0));
        two.windows.push(WindowQuota {
            window: QuotaWindow::Weekly,
            used_pct: Some(100.0),
            ..WindowQuota::unknown(QuotaWindow::Weekly)
        });
        let q = [two, snap(Harness::Agy, "gemini", Some(100.0))];
        let s = suggest(&q, &models(), &RouteState::default(), 0).unwrap();
        assert_eq!((s.target.as_str(), s.more), ("claude-code", 1));
    }

    struct Fake(RefCell<Vec<String>>, Result<String, MarkError>);
    impl MarkRunner for Fake {
        fn run(&self, cmd: &MarkCommand) -> Result<String, MarkError> {
            self.0.borrow_mut().push(cmd.display_command());
            self.1.clone()
        }
    }

    fn with_suggestion() -> ExhaustedState {
        ExhaustedState {
            suggestion: Some(Suggestion {
                target: "agy:gemini".to_owned(),
                snapshot: 0,
                more: 0,
            }),
            ..ExhaustedState::default()
        }
    }

    #[test]
    fn begin_only_stages_and_confirm_runs_once() {
        let runner = Fake(RefCell::default(), Ok("done".to_owned()));
        let mut st = with_suggestion();
        st.begin();
        assert!(runner.0.borrow().is_empty(), "staging must not run");
        st.confirm(&runner);
        assert_eq!(
            *runner.0.borrow(),
            ["fleet-route mark agy:gemini exhausted"]
        );
        assert_eq!(st.feedback.as_ref().map(|f| f.ok), Some(true));
        st.confirm(&runner);
        assert_eq!(runner.0.borrow().len(), 1, "nothing staged, nothing run");
    }

    #[test]
    fn cancel_runs_nothing_and_failure_is_reported() {
        let runner = Fake(RefCell::default(), Err(MarkError::NotFound));
        let mut st = with_suggestion();
        st.begin();
        st.cancel();
        st.confirm(&runner);
        assert!(runner.0.borrow().is_empty());
        st.begin();
        st.confirm(&runner);
        let fb = st.feedback.unwrap();
        assert!(!fb.ok);
        assert_eq!(fb.message, "fleet-route not found on PATH");
    }

    #[test]
    fn begin_without_a_suggestion_does_nothing() {
        let mut st = ExhaustedState::default();
        st.begin();
        assert!(st.pending.is_none());
    }
}
