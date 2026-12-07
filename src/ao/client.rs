//! Spawning `ao` CLI commands under ADR 0004 rules via [`CommandRunner`].
//!
//! Security boundary: `ao project get --json` includes `.config.env` containing
//! plaintext secrets (such as `GH_TOKEN`). Every deserialized struct here selects
//! only the non-secret fields needed and never reads, stores, logs, or prints
//! `.config.env` or raw JSON output on error.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::quota::runner::{CommandRunner, RunError};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AoPr {
    pub number: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectAgentConfigs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_config: Option<AgentConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_config: Option<AgentConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_config: Option<AgentConfig>,
}

impl ProjectAgentConfigs {
    /// Effort configured in the `ao` project for a session with `role` and `harness`.
    pub fn effort_for(&self, is_orchestrator: bool, harness: Option<&str>) -> Option<&str> {
        let (role_agent, role_cfg) = if is_orchestrator {
            (
                self.orchestrator_agent.as_deref(),
                self.orchestrator_config.as_ref(),
            )
        } else {
            (self.worker_agent.as_deref(), self.worker_config.as_ref())
        };
        let agent_matches = match (role_agent, harness) {
            (Some(a), Some(h)) => a.eq_ignore_ascii_case(h),
            _ => true,
        };
        if agent_matches {
            if let Some(effort) = role_cfg
                .and_then(|c| c.effort.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(effort);
            }
        }
        self.default_config
            .as_ref()
            .and_then(|c| c.effort.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawSession {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub harness: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub prs: Vec<AoPr>,
    #[serde(default)]
    pub is_terminated: bool,
    #[serde(default)]
    pub last_activity_at: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct SessionListResponse {
    #[serde(default)]
    data: Vec<RawSession>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawSessionDetail {
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub prs: Vec<AoPr>,
}

#[derive(Debug, Default, Deserialize)]
struct SessionGetResponse {
    #[serde(default)]
    session: Option<RawSessionDetail>,
}

#[derive(Debug, Default, Deserialize)]
struct ProjectGetResponse {
    #[serde(default)]
    project: Option<ProjectWrapper>,
    #[serde(default)]
    config: Option<ProjectConfig>,
}

#[derive(Debug, Default, Deserialize)]
struct ProjectWrapper {
    #[serde(default)]
    config: Option<ProjectConfig>,
}

#[derive(Debug, Default, Deserialize)]
struct ProjectConfig {
    #[serde(default, rename = "agentConfig")]
    agent_config: Option<AgentConfig>,
    #[serde(default)]
    worker: Option<RoleAgentConfig>,
    #[serde(default)]
    orchestrator: Option<RoleAgentConfig>,
}

#[derive(Debug, Default, Deserialize)]
struct RoleAgentConfig {
    #[serde(default)]
    agent: Option<String>,
    #[serde(default, rename = "agentConfig")]
    agent_config: Option<AgentConfig>,
}

pub fn run_ao(
    runner: &dyn CommandRunner,
    args: &[&str],
    timeout: Duration,
) -> Result<String, String> {
    let out = runner.run("ao", args, timeout).map_err(|err| match err {
        RunError::NotFound => "ao not found on PATH".to_owned(),
        RunError::Timeout(d) => format!("ao timed out after {}s", d.as_secs()),
        RunError::Spawn(msg) => format!("failed to start ao: {msg}"),
    })?;
    if out.status != Some(0) {
        let code = out
            .status
            .map(|c| c.to_string())
            .unwrap_or_else(|| "signal".to_owned());
        let first_err = out
            .stderr
            .lines()
            .find(|l| !l.trim().is_empty())
            .map(str::trim);
        return match first_err {
            Some(msg) => Err(format!("ao exited with {code}: {msg}")),
            None => Err(format!("ao exited with {code}")),
        };
    }
    Ok(out.stdout)
}

pub fn list_sessions(
    runner: &dyn CommandRunner,
    timeout: Duration,
    include_terminated: bool,
) -> Result<Vec<RawSession>, String> {
    let mut args = vec!["session", "ls", "--json"];
    if include_terminated {
        args.push("--include-terminated");
    }
    let stdout = run_ao(runner, &args, timeout)?;
    let parsed: SessionListResponse =
        serde_json::from_str(&stdout).map_err(|_| "ao session ls: invalid JSON".to_owned())?;
    Ok(parsed
        .data
        .into_iter()
        .filter(|s| !s.id.trim().is_empty())
        .collect())
}

pub fn get_session(
    runner: &dyn CommandRunner,
    timeout: Duration,
    id: &str,
) -> Result<Option<RawSessionDetail>, String> {
    let stdout = run_ao(runner, &["session", "get", id, "--json"], timeout)?;
    let parsed: SessionGetResponse =
        serde_json::from_str(&stdout).map_err(|_| format!("ao session get {id}: invalid JSON"))?;
    Ok(parsed.session)
}

pub fn get_project_agent_configs(
    runner: &dyn CommandRunner,
    timeout: Duration,
    project_id: &str,
) -> Result<ProjectAgentConfigs, String> {
    let stdout = run_ao(runner, &["project", "get", project_id, "--json"], timeout)?;
    // Parse strictly into non-secret structs; never include stdout in errors.
    let parsed: ProjectGetResponse = serde_json::from_str(&stdout)
        .map_err(|_| format!("ao project get {project_id}: invalid JSON"))?;
    let cfg = parsed
        .project
        .and_then(|p| p.config)
        .or(parsed.config)
        .unwrap_or_default();
    Ok(ProjectAgentConfigs {
        default_config: cfg.agent_config,
        worker_agent: cfg.worker.as_ref().and_then(|w| w.agent.clone()),
        worker_config: cfg.worker.and_then(|w| w.agent_config),
        orchestrator_agent: cfg.orchestrator.as_ref().and_then(|o| o.agent.clone()),
        orchestrator_config: cfg.orchestrator.and_then(|o| o.agent_config),
    })
}

/// Fetch the first user turn via `ao session history` (newest-first) and extract the fleet agent.
pub fn fetch_session_agent(
    runner: &dyn CommandRunner,
    timeout: Duration,
    id: &str,
) -> Result<Option<String>, String> {
    let first_page = run_ao(runner, &["session", "history", id, "--limit", "1"], timeout)?;
    if let Some((cur, total)) = parse_turn_header(&first_page) {
        if cur == 1 {
            return Ok(parse_fleet_agent(&first_page));
        }
        if total > 1 {
            let offset = (total - 1).to_string();
            let oldest = run_ao(
                runner,
                &[
                    "session", "history", id, "--offset", &offset, "--limit", "1",
                ],
                timeout,
            )?;
            return Ok(parse_fleet_agent(&oldest));
        }
    }
    Ok(parse_fleet_agent(&first_page))
}

/// Parse `## Turn <cur> of <total>` from `ao session history` output.
pub fn parse_turn_header(text: &str) -> Option<(usize, usize)> {
    for line in text.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("## Turn ") else {
            continue;
        };
        let mut parts = rest.split_whitespace();
        let cur = parts.next()?.parse::<usize>().ok()?;
        if parts.next()? != "of" {
            continue;
        }
        let total = parts.next()?.parse::<usize>().ok()?;
        return Some((cur, total));
    }
    None
}

/// Extract `<agent>` from `Act directly as the <agent> agent` in a session history turn.
pub fn parse_fleet_agent(text: &str) -> Option<String> {
    const NEEDLE: &str = "act directly as the ";
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        let Some(pos) = lower.find(NEEDLE) else {
            continue;
        };
        let after = &line[pos + NEEDLE.len()..];
        let token = after.split_whitespace().next()?;
        let clean =
            token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_');
        if !clean.is_empty() {
            return Some(clean.to_ascii_lowercase());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_turn_header_and_fleet_agent() {
        let hist = "## Turn 1 of 1  2026-12-07T06:02:03Z\nUser:\nAct directly as the developer agent (read its instructions).\n";
        assert_eq!(parse_turn_header(hist), Some((1, 1)));
        assert_eq!(parse_fleet_agent(hist).as_deref(), Some("developer"));

        let multi = "## Turn 12 of 12  2026-12-07T06:05:00Z\nUser:\nContinue.\n";
        assert_eq!(parse_turn_header(multi), Some((12, 12)));
        assert_eq!(parse_fleet_agent(multi), None);

        let tl = "Act directly as the tech-lead agent.";
        assert_eq!(parse_fleet_agent(tl).as_deref(), Some("tech-lead"));
    }
}
