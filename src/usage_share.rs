//! The Claude usage figures as a file an agent in a pane can read (Settings, Claude
//! Usage, "Let agents read usage", off by default). Every pane's shell gets the path as
//! `ARBITER_USAGE_FILE` whether sharing is on or not, so turning it on reaches shells
//! already open; the file exists only while it is on. It is written when a fetch lands,
//! never on a timer.

use std::path::{Path, PathBuf};

use serde::Serialize;

pub const ENV: &str = "ARBITER_USAGE_FILE";

/// One limit window, in the shape of an entry of Claude Code's status-line `rate_limits`,
/// so whatever reads one reads the other.
#[derive(Serialize, Clone, Copy, Debug)]
pub struct Window {
    /// 0 to 100.
    pub used_percentage: f64,
    /// Unix epoch seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<i64>,
}

/// A window the plan does not have is left out of the file.
#[derive(Serialize, Debug)]
pub struct Snapshot {
    /// Unix epoch seconds of the fetch the figures came from. A failed refresh leaves the
    /// file alone, so an old value means the figures are that old.
    pub fetched_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub five_hour: Option<Window>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seven_day: Option<Window>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seven_day_opus: Option<Window>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seven_day_sonnet: Option<Window>,
    /// Resets with `seven_day`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seven_day_fable: Option<Window>,
}

pub fn path() -> Option<PathBuf> {
    Some(crate::shell::app_data_dir()?.join("usage.json"))
}

/// Best-effort, like every other save: a failure leaves the previous file whole.
pub fn write(snapshot: &Snapshot) {
    if let Some(p) = path() {
        write_to(&p, snapshot);
    }
}

pub fn remove() {
    if let Some(p) = path() {
        let _ = std::fs::remove_file(p);
    }
}

fn write_to(path: &Path, snapshot: &Snapshot) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_vec_pretty(snapshot) {
        crate::persist::write_replacing(path, &json);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_has_the_status_line_shape_and_leaves_out_absent_windows() {
        let dir = std::env::temp_dir().join(format!("arbiter-usage-share-{}", std::process::id()));
        let file = dir.join("usage.json");
        let week = Window { used_percentage: 14.0, resets_at: Some(1_765_000_000) };
        write_to(
            &file,
            &Snapshot {
                fetched_at: 1_764_500_000,
                plan: Some("Max".into()),
                five_hour: Some(Window { used_percentage: 57.5, resets_at: Some(1_764_510_000) }),
                seven_day: Some(week),
                seven_day_opus: None,
                seven_day_sonnet: None,
                seven_day_fable: Some(Window { used_percentage: 21.0, ..week }),
            },
        );
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            v,
            serde_json::json!({
                "fetched_at": 1_764_500_000,
                "plan": "Max",
                "five_hour": {"used_percentage": 57.5, "resets_at": 1_764_510_000},
                "seven_day": {"used_percentage": 14.0, "resets_at": 1_765_000_000},
                "seven_day_fable": {"used_percentage": 21.0, "resets_at": 1_765_000_000},
            })
        );
    }
}
