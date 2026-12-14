//! Neighbors' logs: `pokey logs` asks each connected neighbor's Pokey for
//! the end of its log, and saves what comes back next to the settings, so
//! a problem on their computer can be read on mine.

use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::config::Store;

/// How much of the end of a log is sent (a message is at most 1 MiB).
const TAIL: usize = 512 * 1024;

/// This computer's own log file.
pub fn own_log() -> Option<PathBuf> {
    Some(Store::default_location().ok()?.dir().join("pokey.log"))
}

/// Where neighbors' logs are saved.
pub fn neighbors_dir() -> Option<PathBuf> {
    Some(Store::default_location().ok()?.dir().join("neighbor-logs"))
}

/// The end of the log at `path`, or a line saying why there is none.
pub fn tail(path: &Path) -> String {
    match std::fs::read(path) {
        Ok(bytes) => {
            let start = bytes.len().saturating_sub(TAIL);
            String::from_utf8_lossy(&bytes[start..]).into_owned()
        }
        Err(e) => format!("(no log at {}: {e})\n", path.display()),
    }
}

/// Saves a neighbor's log as `<dir>/<name>.log`; returns where.
pub fn save(dir: &Path, name: &str, text: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe = if safe.is_empty() {
        "neighbor".to_owned()
    } else {
        safe
    };
    let path = dir.join(format!("{safe}.log"));
    std::fs::write(&path, text)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_keeps_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pokey.log");
        let mut text = "x".repeat(TAIL);
        text.push_str("the end\n");
        std::fs::write(&path, &text).unwrap();
        let tail = tail(&path);
        assert_eq!(tail.len(), TAIL);
        assert!(tail.ends_with("the end\n"));
        assert!(super::tail(&dir.path().join("missing")).starts_with("(no log"));
    }

    #[test]
    fn save_makes_a_safe_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = save(dir.path(), "../reial", "hello").unwrap();
        assert_eq!(path, dir.path().join("___reial.log"));
        assert_eq!(std::fs::read_to_string(path).unwrap(), "hello");
    }
}
