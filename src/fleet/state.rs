//! Reader for fleet-route's state file (`fleet-route.json`). toktop never writes it.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

use crate::usage::parse_timestamp_ms;

/// An exhausted mark on a harness (`opencode`) or a harness pool (`agy:gemini`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    /// When the mark was made, as written by fleet-route.
    pub at: Option<String>,
    pub until: Until,
    pub reason: Option<String>,
}

/// When a mark stops blocking routing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Until {
    /// `"until": null`: the reset time is unknown, so the mark blocks until cleared.
    Unknown,
    At(String),
    /// No `until` key: fleet-route treats the mark as not blocking.
    Missing,
}

impl Mark {
    /// Mirrors fleet-route's `markActive`: blocking while the reset is unknown or still ahead.
    pub fn is_active(&self, now_ms: i64) -> bool {
        match &self.until {
            Until::Unknown => true,
            Until::At(t) => parse_timestamp_ms(t).is_some_and(|until| until > now_ms),
            Until::Missing => false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RouteState {
    pub marks: BTreeMap<String, Mark>,
}

/// Result of reading the state file: what it says, plus a notice when it could not be used.
#[derive(Debug, Clone, Default)]
pub struct StateLoad {
    pub state: RouteState,
    pub notice: Option<String>,
}

impl RouteState {
    /// Read the state file. A missing file means no marks; unreadable or unparsable content
    /// also yields no marks, with a one-line notice.
    pub fn load(path: &Path) -> StateLoad {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return StateLoad::default(),
            Err(e) => return notice(path, &e.to_string()),
        };
        match Self::parse(&text) {
            Ok(state) => StateLoad {
                state,
                notice: None,
            },
            Err(why) => notice(path, &why),
        }
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let root: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let root = root.as_object().ok_or("not a JSON object")?;
        let marks = match root.get("marks") {
            None | Some(Value::Null) => return Ok(Self::default()),
            Some(Value::Object(marks)) => marks,
            Some(_) => return Err("\"marks\" is not an object".into()),
        };
        let marks = marks
            .iter()
            .filter_map(|(key, mark)| Some((key.clone(), parse_mark(mark.as_object()?))))
            .collect();
        Ok(Self { marks })
    }
}

fn parse_mark(mark: &serde_json::Map<String, Value>) -> Mark {
    let text = |k: &str| mark.get(k).and_then(Value::as_str).map(str::to_owned);
    let until = match mark.get("until") {
        None => Until::Missing,
        Some(Value::Null) => Until::Unknown,
        Some(Value::String(s)) => Until::At(s.clone()),
        Some(_) => Until::Missing,
    };
    Mark {
        at: text("at"),
        until,
        reason: text("reason"),
    }
}

fn notice(path: &Path, why: &str) -> StateLoad {
    StateLoad {
        state: RouteState::default(),
        notice: Some(format!(
            "could not read {} ({why}); showing all models as ok",
            path.display()
        )),
    }
}
