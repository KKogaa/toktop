//! User price overrides from `pricing.toml` (ADR 0003).
//!
//! ```toml
//! [[price]]
//! model = "gemini-4-neon-*"
//! input = 1.25
//! output = 10.0
//! cache_read = 0.125
//! cache_write = 1.5
//! ```
//!
//! Each `[[price]]` needs a `model` pattern and all four rates in USD per million tokens.
//! Unknown keys, missing rates and negative or non-finite rates are errors.

use std::ffi::OsString;
use std::fmt;
use std::ops::Range;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use toml::Spanned;

use super::{Override, Price, Prices};
use crate::sources::Roots;

/// `pricing.toml` under `$XDG_CONFIG_HOME`, else `~/.config`.
pub fn config_path(roots: &Roots) -> PathBuf {
    resolve_config_path(roots, std::env::var_os("XDG_CONFIG_HOME"))
}

/// [`config_path`] with an explicit `XDG_CONFIG_HOME` value.
pub fn resolve_config_path(roots: &Roots, xdg_config_home: Option<OsString>) -> PathBuf {
    xdg_config_home
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| roots.home.join(".config"))
        .join("toktop/pricing.toml")
}

/// Why `pricing.toml` could not be used; displays as `path:line: message`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadError {
    pub path: PathBuf,
    /// 1-based line of the problem; `None` when the file could not be read.
    pub line: Option<usize>,
    pub message: String,
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(f, "{}:{line}: {}", self.path.display(), self.message),
            None => write!(f, "{}: {}", self.path.display(), self.message),
        }
    }
}

impl std::error::Error for LoadError {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    price: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    model: Spanned<String>,
    input: Spanned<f64>,
    output: Spanned<f64>,
    cache_read: Spanned<f64>,
    cache_write: Spanned<f64>,
}

impl Prices {
    /// Built-in prices plus the overrides in `path`. A missing file means no overrides.
    pub fn load(path: &Path) -> Result<Self, LoadError> {
        let error = |line, message: String| LoadError {
            path: path.to_path_buf(),
            line,
            message,
        };
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::builtin()),
            Err(e) => return Err(error(None, e.to_string())),
        };
        let line_of = |span: Range<usize>| text[..span.start].matches('\n').count() + 1;
        let file: File = toml::from_str(&text).map_err(|e| {
            let line = e.span().map_or(1, line_of);
            let message: Vec<&str> = e.message().lines().map(str::trim).collect();
            error(Some(line), message.join(": "))
        })?;
        let mut overrides = Vec::with_capacity(file.price.len());
        for entry in file.price {
            if entry.model.get_ref().is_empty() {
                return Err(error(
                    Some(line_of(entry.model.span())),
                    "empty model pattern".into(),
                ));
            }
            for (name, rate) in [
                ("input", &entry.input),
                ("output", &entry.output),
                ("cache_read", &entry.cache_read),
                ("cache_write", &entry.cache_write),
            ] {
                let value = *rate.get_ref();
                if !value.is_finite() || value < 0.0 {
                    return Err(error(
                        Some(line_of(rate.span())),
                        format!("{name} must be a non-negative number, got {value}"),
                    ));
                }
            }
            overrides.push(Override {
                pattern: entry.model.into_inner(),
                price: Price {
                    input: entry.input.into_inner(),
                    output: entry.output.into_inner(),
                    cache_read: entry.cache_read.into_inner(),
                    cache_write: entry.cache_write.into_inner(),
                },
            });
        }
        Ok(Self::with_overrides(overrides))
    }

    /// [`Prices::load`], falling back to built-in prices with a one-line notice on error.
    pub fn load_or_builtin(path: &Path) -> (Self, Option<String>) {
        match Self::load(path) {
            Ok(prices) => (prices, None),
            Err(e) => (Self::builtin(), Some(format!("{e}; using built-in prices"))),
        }
    }
}
