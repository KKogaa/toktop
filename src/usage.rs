//! Usage events, time windows, and aggregation shared by every source.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::pricing::Prices;
use crate::sources::{CollectedSource, Harness, Status};

const MS_PER_HOUR: i64 = 3_600_000;
const MS_PER_DAY: i64 = 24 * MS_PER_HOUR;

/// One billable request, as reported by a harness log.
#[derive(Debug, Clone, Serialize)]
pub struct UsageEvent {
    pub harness: Harness,
    pub model: String,
    pub project: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent: Option<String>,
    pub session: String,
    pub timestamp: String,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

/// Token totals for a set of events.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct UsageTotals {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl UsageTotals {
    pub fn add_event(&mut self, event: &UsageEvent) {
        self.input += event.input;
        self.output += event.output;
        self.cache_read += event.cache_read;
        self.cache_write += event.cache_write;
    }

    pub fn add_totals(&mut self, other: &UsageTotals) {
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
    }

    /// Total tokens across input, output, cache read, and cache write.
    pub fn total(&self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
    }
}

/// Time window used to group usage against provider limit periods.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub enum Window {
    #[serde(rename = "5h")]
    H5,
    #[serde(rename = "24h")]
    H24,
    #[serde(rename = "7d")]
    D7,
    #[serde(rename = "30d")]
    D30,
    #[serde(rename = "all")]
    All,
}

impl Window {
    pub const ALL: [Window; 5] = [
        Window::H5,
        Window::H24,
        Window::D7,
        Window::D30,
        Window::All,
    ];

    pub const VALID_LIST: &'static str = "5h, 24h, 7d, 30d, all";

    pub fn name(self) -> &'static str {
        match self {
            Window::H5 => "5h",
            Window::H24 => "24h",
            Window::D7 => "7d",
            Window::D30 => "30d",
            Window::All => "all",
        }
    }

    pub fn duration_ms(self) -> Option<i64> {
        match self {
            Window::H5 => Some(5 * MS_PER_HOUR),
            Window::H24 => Some(24 * MS_PER_HOUR),
            Window::D7 => Some(7 * MS_PER_DAY),
            Window::D30 => Some(30 * MS_PER_DAY),
            Window::All => None,
        }
    }
}

impl fmt::Display for Window {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Window {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "5h" => Ok(Window::H5),
            "24h" => Ok(Window::H24),
            "7d" => Ok(Window::D7),
            "30d" => Ok(Window::D30),
            "all" | "all-time" => Ok(Window::All),
            _ => Err(format!(
                "invalid window '{s}'; valid windows: {}",
                Self::VALID_LIST
            )),
        }
    }
}

/// Current wall-clock time as Unix epoch milliseconds.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Parse an RFC3339/ISO-8601 timestamp into Unix epoch milliseconds.
///
/// Supports `Z`/`z` and `+HH:MM`/`-HH:MM` offsets, optional fractional seconds,
/// and validates Gregorian calendar dates including leap years.
pub fn parse_timestamp_ms(input: &str) -> Option<i64> {
    let bytes = input.as_bytes();
    if bytes.len() < 20 {
        return None;
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }

    let year = parse_digits(&bytes[0..4])?;
    let month = parse_digits(&bytes[5..7])? as u32;
    let day = parse_digits(&bytes[8..10])? as u32;
    let hour = parse_digits(&bytes[11..13])? as u32;
    let minute = parse_digits(&bytes[14..16])? as u32;
    let second = parse_digits(&bytes[17..19])? as u32;

    if !(1..=12).contains(&month)
        || day == 0
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }

    let mut pos = 19;
    let mut millis: i64 = 0;
    if bytes.get(pos) == Some(&b'.') {
        pos += 1;
        let frac_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        let frac = &bytes[frac_start..pos];
        if frac.is_empty() {
            return None;
        }
        let mut scale = 100_i64;
        for &b in frac.iter().take(3) {
            millis += i64::from(b - b'0') * scale;
            scale /= 10;
        }
    }

    let offset_ms = match bytes.get(pos)? {
        b'Z' | b'z' => {
            if pos + 1 != bytes.len() {
                return None;
            }
            0
        }
        sign @ (b'+' | b'-') => {
            if pos + 6 != bytes.len() || bytes[pos + 3] != b':' {
                return None;
            }
            let off_h = parse_digits(&bytes[pos + 1..pos + 3])?;
            let off_m = parse_digits(&bytes[pos + 4..pos + 6])?;
            if off_h > 23 || off_m > 59 {
                return None;
            }
            let total = (off_h * 60 + off_m) * 60_000;
            if *sign == b'+' {
                total
            } else {
                -total
            }
        }
        _ => return None,
    };

    let days = days_from_civil(year, month, day);
    let secs = days
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second))?;
    let local_ms = secs.checked_mul(1_000)?.checked_add(millis)?;
    local_ms.checked_sub(offset_ms)
}

fn parse_digits(slice: &[u8]) -> Option<i64> {
    if slice.is_empty() {
        return None;
    }
    let mut value: i64 = 0;
    for &b in slice {
        if !b.is_ascii_digit() {
            return None;
        }
        value = value * 10 + i64::from(b - b'0');
    }
    Some(value)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Whether an event falls inside `window` relative to `now_ms`.
///
/// Bounded windows include `[now_ms - duration, now_ms]` inclusive. `Window::All`
/// includes every event regardless of timestamp.
pub fn event_in_window(event: &UsageEvent, window: Window, now_ms: i64) -> bool {
    let Some(duration_ms) = window.duration_ms() else {
        return true;
    };
    let Some(ts) = parse_timestamp_ms(&event.timestamp) else {
        return false;
    };
    let start = now_ms.saturating_sub(duration_ms);
    ts >= start && ts <= now_ms
}

/// Filter events to those falling inside `window` relative to `now_ms`.
pub fn filter_window(events: &[UsageEvent], window: Window, now_ms: i64) -> Vec<UsageEvent> {
    events
        .iter()
        .filter(|event| event_in_window(event, window, now_ms))
        .cloned()
        .collect()
}

/// Sum events per model, ordered by model name.
pub fn total_by_model(events: &[UsageEvent]) -> BTreeMap<String, UsageTotals> {
    let mut totals: BTreeMap<String, UsageTotals> = BTreeMap::new();
    for event in events {
        totals
            .entry(event.model.clone())
            .or_default()
            .add_event(event);
    }
    totals
}

/// Token totals and estimated cost for one harness within a project.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProjectHarnessUsage {
    pub harness: Harness,
    pub totals: UsageTotals,
    /// Estimated USD cost of priced models for this harness in this project,
    /// or `None` when none of its models have a known price.
    pub cost_usd: Option<f64>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub unpriced_models: BTreeSet<String>,
}

/// Aggregated token usage, harness split, and estimated cost for one project.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProjectUsage {
    pub project: String,
    pub totals: UsageTotals,
    /// Per-harness breakdown in canonical `Harness::ALL` order (only harnesses with events).
    pub harnesses: Vec<ProjectHarnessUsage>,
    /// Estimated USD cost of priced models in this project,
    /// or `None` when none of its models have a known price.
    pub cost_usd: Option<f64>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub unpriced_models: BTreeSet<String>,
}

/// How the projects view combines project paths into rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProjectGrouping {
    /// One row per repo: ao worktrees (`.../.ao/data/worktrees/<repo>/<session>`) and the
    /// repo itself roll up under the repo's name.
    #[default]
    Repo,
    /// One row per project path exactly as the harness logged it.
    Worktrees,
}

/// Name of the repo an ao worktree path belongs to, or `None` for any other path.
pub fn worktree_repo(path: &str) -> Option<&str> {
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    parts
        .windows(4)
        .find(|w| w[0] == ".ao" && w[1] == "data" && w[2] == "worktrees")
        .map(|w| w[3])
}

/// Row key for `project` under `grouping`. [`ProjectGrouping::Repo`] maps an ao worktree
/// to its repo name and any other path to its last component, so a repo and its
/// worktrees share a key; names that are not paths (`unattributed`) are kept.
pub fn project_group(project: &str, grouping: ProjectGrouping) -> String {
    if grouping == ProjectGrouping::Worktrees {
        return project.to_owned();
    }
    if let Some(repo) = worktree_repo(project) {
        return repo.to_owned();
    }
    project
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(project)
        .to_owned()
}

/// Aggregate usage events by project using built-in prices, sorted by total tokens descending (tie-broken by name).
pub fn usage_by_project(events: &[UsageEvent]) -> Vec<ProjectUsage> {
    usage_by_project_with_prices(events, &Prices::builtin())
}

/// Aggregate usage events by project using `prices`, sorted by total tokens descending (tie-broken by name).
pub fn usage_by_project_with_prices(events: &[UsageEvent], prices: &Prices) -> Vec<ProjectUsage> {
    aggregate_projects(events.iter(), prices, ProjectGrouping::Worktrees)
}

/// Aggregate collected sources inside `window` relative to `now_ms` using built-in prices,
/// sorted by total tokens descending.
pub fn usage_by_project_in_window(
    collected: &[CollectedSource],
    window: Window,
    now_ms: i64,
) -> Vec<ProjectUsage> {
    usage_by_project_in_window_with_prices(collected, window, now_ms, &Prices::builtin())
}

/// Aggregate collected sources inside `window` relative to `now_ms` using `prices`,
/// one row per project path, sorted by total tokens descending.
pub fn usage_by_project_in_window_with_prices(
    collected: &[CollectedSource],
    window: Window,
    now_ms: i64,
    prices: &Prices,
) -> Vec<ProjectUsage> {
    usage_by_project_grouped_in_window(
        collected,
        window,
        now_ms,
        prices,
        ProjectGrouping::Worktrees,
    )
}

/// [`usage_by_project_in_window_with_prices`] combined per `grouping`.
pub fn usage_by_project_grouped_in_window(
    collected: &[CollectedSource],
    window: Window,
    now_ms: i64,
    prices: &Prices,
    grouping: ProjectGrouping,
) -> Vec<ProjectUsage> {
    let events = collected
        .iter()
        .filter(|src| src.status == Status::Found)
        .flat_map(|src| src.events.iter())
        .filter(|event| event_in_window(event, window, now_ms));
    aggregate_projects(events, prices, grouping)
}

fn aggregate_projects<'a>(
    events: impl Iterator<Item = &'a UsageEvent>,
    prices: &Prices,
    grouping: ProjectGrouping,
) -> Vec<ProjectUsage> {
    let mut grouped: BTreeMap<String, [BTreeMap<String, UsageTotals>; Harness::ALL.len()]> =
        BTreeMap::new();
    for event in events {
        let project = project_group(project_name(event), grouping);
        let slot = harness_slot(event.harness);
        grouped.entry(project).or_default()[slot]
            .entry(event.model.clone())
            .or_default()
            .add_event(event);
    }

    let mut projects: Vec<ProjectUsage> = grouped
        .into_iter()
        .map(|(project, per_harness)| {
            let mut project_totals = UsageTotals::default();
            let mut project_usd = 0.0;
            let mut project_has_priced = false;
            let mut project_unpriced = BTreeSet::new();
            let mut harnesses = Vec::new();

            for (harness, models) in Harness::ALL.into_iter().zip(per_harness) {
                if models.is_empty() {
                    continue;
                }
                let mut harness_totals = UsageTotals::default();
                let mut harness_usd = 0.0;
                let mut harness_has_priced = false;
                let mut harness_unpriced = BTreeSet::new();

                for (model, totals) in models {
                    harness_totals.add_totals(&totals);
                    match prices.price(&model) {
                        Some(price) => {
                            let cost = price.cost_usd(&totals);
                            harness_usd += cost;
                            harness_has_priced = true;
                        }
                        None => {
                            harness_unpriced.insert(model);
                        }
                    }
                }

                project_totals.add_totals(&harness_totals);
                if harness_has_priced {
                    project_usd += harness_usd;
                    project_has_priced = true;
                }
                project_unpriced.extend(harness_unpriced.iter().cloned());

                harnesses.push(ProjectHarnessUsage {
                    harness,
                    totals: harness_totals,
                    cost_usd: harness_has_priced.then_some(harness_usd),
                    unpriced_models: harness_unpriced,
                });
            }

            ProjectUsage {
                project,
                totals: project_totals,
                harnesses,
                cost_usd: project_has_priced.then_some(project_usd),
                unpriced_models: project_unpriced,
            }
        })
        .collect();

    projects.sort_by(|a, b| {
        b.totals
            .total()
            .cmp(&a.totals.total())
            .then_with(|| a.project.cmp(&b.project))
    });
    projects
}

fn harness_slot(harness: Harness) -> usize {
    match harness {
        Harness::ClaudeCode => 0,
        Harness::Agy => 1,
        Harness::Opencode => 2,
        Harness::Copilot => 3,
    }
}

/// Aggregated token usage and estimated cost for one session of one harness.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionUsage {
    pub project: String,
    pub session: String,
    pub harness: Harness,
    pub totals: UsageTotals,
    /// Estimated USD cost of priced models in this session,
    /// or `None` when none of its models have a known price.
    pub cost_usd: Option<f64>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub unpriced_models: BTreeSet<String>,
    /// Models used in this session, sorted by total tokens descending (tie-broken by name).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    /// Timestamp of the earliest event in the session, as reported by the harness.
    pub start_time: String,
    /// Timestamp of the newest event in the session, as reported by the harness.
    pub last_activity: String,
}

#[derive(Default)]
struct SessionAcc {
    models: BTreeMap<String, UsageTotals>,
    first: String,
    first_ms: Option<i64>,
    last: String,
    last_ms: i64,
}

/// Aggregate events by session using `prices`, optionally only those of `project`
/// (blank projects count as `unattributed`), sorted by total tokens descending
/// (tie-broken by project, then session).
pub fn usage_by_session_with_prices<'a>(
    events: impl IntoIterator<Item = &'a UsageEvent>,
    project: Option<&str>,
    prices: &Prices,
) -> Vec<SessionUsage> {
    usage_by_session_grouped_with_prices(events, project, ProjectGrouping::Worktrees, prices)
}

/// [`usage_by_session_with_prices`] where `project` is a [`project_group`] key, so a repo's
/// sessions include those of its worktrees under [`ProjectGrouping::Repo`].
pub fn usage_by_session_grouped_with_prices<'a>(
    events: impl IntoIterator<Item = &'a UsageEvent>,
    project: Option<&str>,
    grouping: ProjectGrouping,
    prices: &Prices,
) -> Vec<SessionUsage> {
    type Key = (String, String, usize);
    let mut grouped: BTreeMap<Key, SessionAcc> = BTreeMap::new();
    for event in events {
        let event_project = project_name(event);
        if project.is_some_and(|wanted| wanted != project_group(event_project, grouping)) {
            continue;
        }
        let key = (
            event_project.to_owned(),
            event.session.clone(),
            harness_slot(event.harness),
        );
        let acc = grouped.entry(key).or_insert_with(|| SessionAcc {
            last_ms: i64::MIN,
            ..SessionAcc::default()
        });
        acc.models
            .entry(event.model.clone())
            .or_default()
            .add_event(event);
        match parse_timestamp_ms(&event.timestamp) {
            Some(ms) => {
                if acc.first_ms.map_or(true, |cur| ms < cur) {
                    acc.first_ms = Some(ms);
                    acc.first.clone_from(&event.timestamp);
                }
                if ms >= acc.last_ms {
                    acc.last_ms = ms;
                    acc.last.clone_from(&event.timestamp);
                }
            }
            None => {
                if acc.first.is_empty() && !event.timestamp.is_empty() {
                    acc.first.clone_from(&event.timestamp);
                }
                let fallback = i64::MIN + 1;
                if fallback >= acc.last_ms {
                    acc.last_ms = fallback;
                    acc.last.clone_from(&event.timestamp);
                }
            }
        }
    }

    let mut sessions: Vec<SessionUsage> = grouped
        .into_iter()
        .map(|((project, session, slot), acc)| {
            let mut totals = UsageTotals::default();
            let mut usd = 0.0;
            let mut has_priced = false;
            let mut unpriced_models = BTreeSet::new();
            let mut model_totals_list: Vec<(String, u64)> = Vec::with_capacity(acc.models.len());
            for (model, model_totals) in acc.models {
                totals.add_totals(&model_totals);
                model_totals_list.push((model.clone(), model_totals.total()));
                match prices.price(&model) {
                    Some(price) => {
                        usd += price.cost_usd(&model_totals);
                        has_priced = true;
                    }
                    None => {
                        unpriced_models.insert(model);
                    }
                }
            }
            model_totals_list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let models = model_totals_list.into_iter().map(|(m, _)| m).collect();
            SessionUsage {
                project,
                session,
                harness: Harness::ALL[slot],
                totals,
                cost_usd: has_priced.then_some(usd),
                unpriced_models,
                models,
                start_time: acc.first,
                last_activity: acc.last,
            }
        })
        .collect();

    sessions.sort_by(|a, b| {
        b.totals
            .total()
            .cmp(&a.totals.total())
            .then_with(|| a.project.cmp(&b.project))
            .then_with(|| a.session.cmp(&b.session))
    });
    sessions
}

/// Aggregate collected sources inside `window` relative to `now_ms` by session,
/// optionally only for `project`. See [`usage_by_session_with_prices`].
pub fn usage_by_session_in_window_with_prices(
    collected: &[CollectedSource],
    window: Window,
    now_ms: i64,
    project: Option<&str>,
    prices: &Prices,
) -> Vec<SessionUsage> {
    usage_by_session_in_window_grouped(
        collected,
        window,
        now_ms,
        project,
        ProjectGrouping::Worktrees,
        prices,
    )
}

/// [`usage_by_session_in_window_with_prices`] with [`usage_by_session_grouped_with_prices`] semantics.
pub fn usage_by_session_in_window_grouped(
    collected: &[CollectedSource],
    window: Window,
    now_ms: i64,
    project: Option<&str>,
    grouping: ProjectGrouping,
    prices: &Prices,
) -> Vec<SessionUsage> {
    let events = collected
        .iter()
        .filter(|src| src.status == Status::Found)
        .flat_map(|src| src.events.iter())
        .filter(|event| event_in_window(event, window, now_ms));
    usage_by_session_grouped_with_prices(events, project, grouping, prices)
}

fn project_name(event: &UsageEvent) -> &str {
    if event.project.trim().is_empty() {
        "unattributed"
    } else {
        &event.project
    }
}
