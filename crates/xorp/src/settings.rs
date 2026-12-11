//! App settings persisted as JSON: for M1 only the recent hosts list.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Most recent hosts kept.
pub const MAX_RECENT: usize = 10;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Most recent first.
    pub recent_hosts: Vec<String>,
}

/// `~/Library/Application Support/Xorp/settings.json` on macOS.
pub fn settings_path() -> Option<PathBuf> {
    dirs::data_dir().map(|d| d.join("Xorp").join("settings.json"))
}

impl Settings {
    /// A missing or unreadable file gives the default; this never fails.
    pub fn load(path: &Path) -> Settings {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Write atomically: a sibling temp file, then rename over `path`.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)
    }

    /// Move `host` to the front, dropping any duplicate; keep `MAX_RECENT`.
    pub fn push_recent(&mut self, host: &str) {
        let host = host.trim();
        if host.is_empty() {
            return;
        }
        self.recent_hosts.retain(|h| h != host);
        self.recent_hosts.insert(0, host.to_owned());
        self.recent_hosts.truncate(MAX_RECENT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_recent_dedupes_and_caps() {
        let mut s = Settings::default();
        for i in 0..12 {
            s.push_recent(&format!("h{i}"));
        }
        assert_eq!(s.recent_hosts.len(), MAX_RECENT);
        assert_eq!(s.recent_hosts[0], "h11");
        assert_eq!(s.recent_hosts[9], "h2");

        s.push_recent("h5");
        assert_eq!(s.recent_hosts.len(), MAX_RECENT);
        assert_eq!(s.recent_hosts[0], "h5");
        assert_eq!(s.recent_hosts.iter().filter(|h| *h == "h5").count(), 1);
        assert_eq!(s.recent_hosts[1], "h11");
    }

    #[test]
    fn push_recent_trims_and_ignores_blank() {
        let mut s = Settings::default();
        s.push_recent("  pve1 ");
        s.push_recent("   ");
        s.push_recent("pve1");
        assert_eq!(s.recent_hosts, vec!["pve1".to_string()]);
    }

    #[test]
    fn load_missing_returns_default() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            Settings::load(&dir.path().join("nope.json")),
            Settings::default()
        );
    }

    #[test]
    fn load_corrupt_returns_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, b"{ not json").unwrap();
        assert_eq!(Settings::load(&path), Settings::default());
        std::fs::write(&path, br#"{"recent_hosts": 5}"#).unwrap();
        assert_eq!(Settings::load(&path), Settings::default());
    }

    #[test]
    fn save_then_load_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Xorp").join("settings.json");
        let mut s = Settings::default();
        s.push_recent("pve1");
        s.push_recent("root@10.0.0.5");
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), s);
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec!["settings.json"], "no temp file left behind");
    }
}
