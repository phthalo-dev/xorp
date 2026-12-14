//! App settings persisted as JSON: the recent hosts, the nodes to reopen on
//! launch and the Proxmox servers. Secrets are never stored here: a token's
//! secret lives in the Keychain (`proxmox_api::SecretStore`), keyed by the
//! server id.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use proxmox_api::Endpoint;
use proxmox_api::tls::{CertTrust, Fingerprint};
use serde::{Deserialize, Serialize};

use crate::dock::PanelId;
use crate::theme::resolve::Appearance;
use crate::tree::RowKey;
use crate::tree_shell::host_key;

/// Most recent hosts kept.
pub const MAX_RECENT: usize = 10;

/// A configured Proxmox server. Holds no secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerConfig {
    /// Stable id (see [`new_server_id`]); also the Keychain account.
    pub id: String,
    pub label: String,
    pub host: String,
    pub port: u16,
    /// `user@realm!tokenname`.
    pub token_id: String,
    /// The last seen leaf certificate, colon-hex (`Fingerprint`'s Display).
    #[serde(default)]
    pub cert_sha256: Option<String>,
    /// Whether the system trusted that certificate; if not it is pinned.
    #[serde(default)]
    pub cert_system_trusted: bool,
    /// Proxmox node name -> SSH host input, where they differ.
    #[serde(default)]
    pub node_overrides: BTreeMap<String, String>,
    /// Per-guest SSH settings by vmid. Files from before M4 load with none.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub guests: BTreeMap<u32, GuestSettings>,
}

/// What the user set for SSH to one guest.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestSettings {
    /// The login user; none: root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// A `host[:port]` override of the guest's address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
}

impl GuestSettings {
    /// Whether nothing is set (blank strings count as unset).
    pub fn is_empty(&self) -> bool {
        let blank = |v: &Option<String>| v.as_deref().is_none_or(|s| s.trim().is_empty());
        blank(&self.user) && blank(&self.address)
    }
}

/// The copy for an address override that carries a user.
const ADDRESS_HAS_USER: &str = "Set the user with \"Log in as…\", not here.";
const ADDRESS_INVALID: &str = "Enter a host or host:port.";

/// Checks a guest's SSH address override: blank clears it (`Ok(None)`), a
/// `user@` prefix is rejected, and the rest must parse as `host[:port]`
/// (the parse the SSH connection itself uses).
pub fn validate_guest_address(input: &str) -> Result<Option<String>, &'static str> {
    let input = input.trim();
    if input.is_empty() {
        return Ok(None);
    }
    if input.contains('@') {
        return Err(ADDRESS_HAS_USER);
    }
    xorp_ssh::parse_input(input).map_err(|_| ADDRESS_INVALID)?;
    Ok(Some(input.to_owned()))
}

impl ServerConfig {
    /// The user to log in to guest `vmid` as.
    pub fn guest_user(&self, vmid: u32) -> &str {
        self.guests
            .get(&vmid)
            .and_then(|g| g.user.as_deref())
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .unwrap_or("root")
    }

    pub fn trust(&self) -> CertTrust {
        // An unparseable stored fingerprint can only come from hand-editing
        // the file; treat it as never having connected.
        let Some(fp) = self
            .cert_sha256
            .as_deref()
            .and_then(|s| s.parse::<Fingerprint>().ok())
        else {
            return CertTrust::Unknown;
        };
        if self.cert_system_trusted {
            CertTrust::System { last: fp }
        } else {
            CertTrust::Pinned(fp)
        }
    }

    /// Remembers the certificate the server presented and whether the
    /// system accepted it (otherwise the user pinned it).
    pub fn record_trust(&mut self, presented: Fingerprint, by_system: bool) {
        self.cert_sha256 = Some(presented.to_string());
        self.cert_system_trusted = by_system;
    }

    pub fn endpoint(&self) -> Endpoint {
        Endpoint {
            host: self.host.clone(),
            port: self.port,
            token_id: self.token_id.clone(),
        }
    }
}

/// 12 random lowercase hex characters.
pub fn new_server_id() -> String {
    format!("{:012x}", rand::random::<u64>() & 0xffff_ffff_ffff)
}

/// A node to reopen on launch. Old files hold plain strings, which load as
/// `Ssh`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OpenNode {
    /// An SSH host input, as typed in the connect view.
    Ssh(String),
    /// A node of a configured Proxmox server.
    Tree { server: String, node: String },
    /// An SSH session to a guest. Its fields are disjoint from `Tree`'s and
    /// `Detail`'s, so untagged matching can't confuse them.
    Guest { server: String, guest: u32 },
    /// An M5 guest detail tab. Still read, so an M5 file loads, but never
    /// restored (the overview of the selected row replaced detail tabs),
    /// and dropped by the next save.
    Detail { server: String, detail: u32 },
    /// An M5 node detail tab, like `Detail`. `node_detail` (the node's
    /// name) is disjoint from every other variant's fields.
    NodeDetail { server: String, node_detail: String },
}

/// The sidebar's width and visibility. It shows only while a server is
/// configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SidebarSettings {
    pub visible: bool,
    /// In logical pixels.
    pub width: u32,
}

pub const SIDEBAR_WIDTH: u32 = 260;
/// The widths a saved (perhaps hand-edited) value is clamped to.
pub const SIDEBAR_MIN_WIDTH: u32 = 160;
pub const SIDEBAR_MAX_WIDTH: u32 = 600;

impl SidebarSettings {
    /// The saved width, within [`SIDEBAR_MIN_WIDTH`]..=[`SIDEBAR_MAX_WIDTH`].
    pub fn clamped_width(&self) -> u32 {
        self.width.clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH)
    }
}

impl Default for SidebarSettings {
    fn default() -> Self {
        SidebarSettings {
            visible: true,
            width: SIDEBAR_WIDTH,
        }
    }
}

/// One dock as saved. A panel this build doesn't know is skipped.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DockSettings {
    #[serde(deserialize_with = "de_panels")]
    pub panels: Vec<PanelId>,
    #[serde(deserialize_with = "de_active")]
    pub active: Option<PanelId>,
    /// Logical pixels; `None`: the default.
    pub size: Option<u32>,
    pub visible: bool,
}

/// The dock layout as saved. Repaired by [`crate::dock::DockLayout::from_settings`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutSettings {
    pub left: DockSettings,
    pub right: DockSettings,
    pub bottom: DockSettings,
    pub bottom_maximized: bool,
    /// The selected tree row, restored on launch.
    pub selection: Option<RowKey>,
}

impl Default for LayoutSettings {
    /// Left: Resources, shown. Right: empty, hidden. Bottom: Terminal and
    /// Tasks, Terminal active, shown.
    fn default() -> Self {
        LayoutSettings {
            left: DockSettings {
                panels: vec![PanelId::Resources],
                active: Some(PanelId::Resources),
                size: Some(SIDEBAR_WIDTH),
                visible: true,
            },
            right: DockSettings::default(),
            bottom: DockSettings {
                panels: vec![PanelId::Terminal, PanelId::Tasks],
                active: Some(PanelId::Terminal),
                size: None,
                visible: true,
            },
            bottom_maximized: false,
            selection: None,
        }
    }
}

impl LayoutSettings {
    /// The layout of a file from before docks: the old sidebar is the left
    /// dock.
    fn from_sidebar(sidebar: &SidebarSettings) -> LayoutSettings {
        let mut layout = LayoutSettings::default();
        layout.left.visible = sidebar.visible;
        layout.left.size = Some(sidebar.clamped_width());
        layout
    }
}

/// Which appearance a [`ThemeSetting::Dynamic`] follows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    /// Also what Zed reads when `mode` is left out.
    #[default]
    System,
    Light,
    Dark,
}

/// The `theme` setting, in Zed's two forms: a theme name, or one name per
/// appearance with a mode choosing between them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ThemeSetting {
    Static(String),
    Dynamic {
        #[serde(default)]
        mode: ThemeMode,
        light: String,
        dark: String,
    },
}

impl Default for ThemeSetting {
    fn default() -> Self {
        ThemeSetting::Dynamic {
            mode: ThemeMode::System,
            light: "Xorp Light".into(),
            dark: "Xorp Dark".into(),
        }
    }
}

impl ThemeSetting {
    /// The appearance in force given the system's. A `Static` name follows
    /// the system.
    pub fn effective_appearance(&self, system: Appearance) -> Appearance {
        match self {
            ThemeSetting::Dynamic { mode, .. } => match mode {
                ThemeMode::System => system,
                ThemeMode::Light => Appearance::Light,
                ThemeMode::Dark => Appearance::Dark,
            },
            ThemeSetting::Static(_) => system,
        }
    }

    /// The theme name in force.
    pub fn name_for(&self, system: Appearance) -> &str {
        match self {
            ThemeSetting::Static(name) => name,
            ThemeSetting::Dynamic { light, dark, .. } => match self.effective_appearance(system) {
                Appearance::Light => light,
                Appearance::Dark => dark,
            },
        }
    }

    /// This setting with `name` chosen: the whole value for `Static`,
    /// otherwise the slot in force, leaving the mode alone.
    pub fn with_choice(&self, name: &str, system: Appearance) -> ThemeSetting {
        match self {
            ThemeSetting::Static(_) => ThemeSetting::Static(name.into()),
            ThemeSetting::Dynamic { mode, light, dark } => {
                let (mut light, mut dark) = (light.clone(), dark.clone());
                match self.effective_appearance(system) {
                    Appearance::Light => light = name.into(),
                    Appearance::Dark => dark = name.into(),
                }
                ThemeSetting::Dynamic {
                    mode: *mode,
                    light,
                    dark,
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "SettingsWire")]
pub struct Settings {
    /// Most recent first.
    pub recent_hosts: Vec<String>,
    /// The open nodes, in tab order, reopened on launch. Kept on quit; a node
    /// closed by the user leaves it. Files from before it existed load with
    /// none. A malformed entry is skipped, not the whole file.
    pub open_nodes: Vec<OpenNode>,
    /// Configured Proxmox servers. Files from before M3 load with none.
    pub servers: Vec<ServerConfig>,
    /// The dock layout. A file from before docks has none: it is built from
    /// that file's `sidebar`, as is one that doesn't parse (logged; the
    /// rest of the file still loads). Its `tasks_expanded` and
    /// `tasks_height` are dropped.
    pub layout: LayoutSettings,
    /// The theme in force. A value that doesn't parse leaves the default
    /// here and is kept in `theme_raw`.
    #[serde(skip)]
    pub theme: ThemeSetting,
    /// What the file holds under `theme`, written back as is until the user
    /// picks a theme: a malformed value is never lost to a default. `None`
    /// when the file had none and nothing was chosen.
    #[serde(rename = "theme", skip_serializing_if = "Option::is_none")]
    theme_raw: Option<serde_json::Value>,
    /// The file's `theme` didn't parse: `theme` is the default in its place.
    #[serde(skip)]
    theme_malformed: bool,
    /// Set by [`Settings::load_or_default`] when the file existed but could
    /// not be read or parsed: these are then stand-in defaults, and
    /// [`Settings::save`] refuses so they never overwrite the user's file.
    #[serde(skip)]
    load_failed: bool,
}

/// What a settings file holds. `layout` is optional here so that a file
/// without it can be migrated from `sidebar`, which is read only for that.
#[derive(Deserialize, Default)]
#[serde(default)]
struct SettingsWire {
    recent_hosts: Vec<String>,
    #[serde(deserialize_with = "de_open_nodes")]
    open_nodes: Vec<OpenNode>,
    servers: Vec<ServerConfig>,
    /// Parsed on its own: a malformed one costs only the layout.
    layout: Option<serde_json::Value>,
    /// Parsed on its own, like `layout`, and kept as read.
    theme: Option<serde_json::Value>,
    sidebar: SidebarSettings,
}

impl From<SettingsWire> for Settings {
    fn from(w: SettingsWire) -> Settings {
        // The layout is cosmetic: one that doesn't parse is logged and
        // replaced, never the reason the servers don't load.
        let layout = w
            .layout
            .and_then(|v| match LayoutSettings::deserialize(&v) {
                Ok(layout) => Some(layout),
                Err(e) => {
                    eprintln!("xorp: using the default layout, not the one in settings ({v}): {e}");
                    None
                }
            })
            .unwrap_or_else(|| LayoutSettings::from_sidebar(&w.sidebar));
        let mut theme_malformed = false;
        let theme = w
            .theme
            .as_ref()
            .and_then(|v| match ThemeSetting::deserialize(v) {
                Ok(theme) => Some(theme),
                Err(e) => {
                    eprintln!("xorp: using the default theme, not the one in settings ({v}): {e}");
                    theme_malformed = true;
                    None
                }
            })
            .unwrap_or_default();
        Settings {
            recent_hosts: w.recent_hosts,
            open_nodes: w.open_nodes,
            servers: w.servers,
            layout,
            theme,
            theme_raw: w.theme,
            theme_malformed,
            load_failed: false,
        }
    }
}

/// The open nodes, each entry on its own: one that isn't a node (a
/// hand-edit) is logged and skipped, so it can't block loading, and with it
/// every save, of the whole file. Not a list at all is still an error.
fn de_open_nodes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<OpenNode>, D::Error> {
    let entries = Vec::<serde_json::Value>::deserialize(d)?;
    Ok(entries
        .into_iter()
        .filter_map(|entry| match OpenNode::deserialize(&entry) {
            Ok(node) => Some(node),
            Err(e) => {
                eprintln!("xorp: skipping an open node in settings ({entry}): {e}");
                None
            }
        })
        .collect())
}

/// A dock's panels, each on its own: one this build doesn't know (a later
/// build's) is logged and skipped.
fn de_panels<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<PanelId>, D::Error> {
    let entries = Vec::<serde_json::Value>::deserialize(d)?;
    Ok(entries.iter().filter_map(panel).collect())
}

/// A dock's active panel; one this build doesn't know is none.
fn de_active<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<PanelId>, D::Error> {
    let entry = Option::<serde_json::Value>::deserialize(d)?;
    Ok(entry.as_ref().and_then(panel))
}

fn panel(entry: &serde_json::Value) -> Option<PanelId> {
    PanelId::deserialize(entry)
        .map_err(|e| eprintln!("xorp: skipping a panel in settings ({entry}): {e}"))
        .ok()
}

/// `~/Library/Application Support/Xorp/settings.json` on macOS.
pub fn settings_path() -> Option<PathBuf> {
    dirs::data_dir().map(|d| d.join("Xorp").join("settings.json"))
}

#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("could not read {path}: {source}")]
    Read { path: PathBuf, source: io::Error },
    #[error("could not parse {path}: {source}")]
    Parse {
        path: PathBuf,
        source: serde_json::Error,
    },
}

impl Settings {
    /// A missing file gives the default. Any other read or parse error is an
    /// `Err`: a caller that loads in order to save must then skip the save,
    /// not overwrite the file with defaults.
    pub fn load(path: &Path) -> Result<Settings, LoadError> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Settings::default()),
            Err(source) => {
                return Err(LoadError::Read {
                    path: path.to_owned(),
                    source,
                });
            }
        };
        serde_json::from_slice(&bytes).map_err(|source| LoadError::Parse {
            path: path.to_owned(),
            source,
        })
    }

    /// For callers that only read (startup): on `Err`, log it and run on
    /// defaults, marked so that [`Settings::save`] refuses.
    pub fn load_or_default(path: &Path) -> Settings {
        Settings::load(path).unwrap_or_else(|e| {
            eprintln!("xorp: {e}; using defaults and leaving the file alone");
            Settings {
                load_failed: true,
                ..Settings::default()
            }
        })
    }

    /// Write atomically: a sibling temp file, then rename over `path`.
    /// Refuses (without touching the file) when these settings are stand-ins
    /// for a file that failed to load.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if self.load_failed {
            return Err(io::Error::other(
                "settings file could not be loaded; not overwriting it",
            ));
        }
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

    /// Choose theme `name` for the appearance in force. Replaces whatever
    /// the file held, a malformed value included.
    pub fn set_theme_choice(&mut self, name: &str, system: Appearance) {
        self.theme = self.theme.with_choice(name, system);
        self.theme_raw = serde_json::to_value(&self.theme).ok();
        self.theme_malformed = false;
    }

    /// Whether the file's `theme` couldn't be read, so the default stands in
    /// for it (until a theme is chosen).
    pub fn theme_malformed(&self) -> bool {
        self.theme_malformed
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

    /// The open nodes, in tab order. SSH entries are trimmed, blanks
    /// dropped, and a host already listed (compared as [`host_key`])
    /// dropped; tree entries are deduped on (server, node).
    pub fn set_open_nodes(&mut self, nodes: &[OpenNode]) {
        let mut seen_ssh = std::collections::HashSet::new();
        let mut seen_tree = std::collections::HashSet::new();
        let mut seen_guest = std::collections::HashSet::new();
        let mut seen_detail = std::collections::HashSet::new();
        let mut seen_node_detail = std::collections::HashSet::new();
        self.open_nodes = nodes
            .iter()
            .filter_map(|n| match n {
                OpenNode::Ssh(h) => {
                    let h = h.trim();
                    (!h.is_empty() && seen_ssh.insert(host_key(h)))
                        .then(|| OpenNode::Ssh(h.to_owned()))
                }
                OpenNode::Tree { server, node } => seen_tree
                    .insert((server.clone(), node.clone()))
                    .then(|| n.clone()),
                OpenNode::Guest { server, guest } => seen_guest
                    .insert((server.clone(), *guest))
                    .then(|| n.clone()),
                OpenNode::Detail { server, detail } => seen_detail
                    .insert((server.clone(), *detail))
                    .then(|| n.clone()),
                OpenNode::NodeDetail {
                    server,
                    node_detail,
                } => seen_node_detail
                    .insert((server.clone(), node_detail.clone()))
                    .then(|| n.clone()),
            })
            .collect();
    }

    pub fn server(&self, id: &str) -> Option<&ServerConfig> {
        self.servers.iter().find(|s| s.id == id)
    }

    /// Replaces the server with the same id, or appends.
    pub fn upsert_server(&mut self, server: ServerConfig) {
        match self.servers.iter_mut().find(|s| s.id == server.id) {
            Some(existing) => *existing = server,
            None => self.servers.push(server),
        }
    }

    pub fn remove_server(&mut self, id: &str) -> Option<ServerConfig> {
        let i = self.servers.iter().position(|s| s.id == id)?;
        Some(self.servers.remove(i))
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
            Settings::load(&dir.path().join("nope.json")).unwrap(),
            Settings::default()
        );
    }

    #[test]
    fn corrupt_settings_refuse_to_save_over() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, b"{ not json").unwrap();
        assert!(Settings::load(&path).is_err());
        std::fs::write(&path, br#"{"recent_hosts": 5}"#).unwrap();
        assert!(Settings::load(&path).is_err());

        // A read-only caller falls back to defaults but may not save them.
        let mut s = Settings::load_or_default(&path);
        assert!(s.recent_hosts.is_empty());
        s.push_recent("pve1");
        assert!(s.save(&path).is_err());
        assert_eq!(
            std::fs::read(&path).unwrap(),
            br#"{"recent_hosts": 5}"#,
            "the corrupt file is untouched"
        );
        // A directory where the file should be is an I/O error, not "missing".
        let dir_path = dir.path().join("as_dir.json");
        std::fs::create_dir(&dir_path).unwrap();
        assert!(Settings::load(&dir_path).is_err());
    }

    fn server(id: &str) -> ServerConfig {
        ServerConfig {
            id: id.into(),
            label: "Lab".into(),
            host: "pve.lan".into(),
            port: 8006,
            token_id: "root@pam!xorp".into(),
            cert_sha256: None,
            cert_system_trusted: false,
            node_overrides: BTreeMap::new(),
            guests: BTreeMap::new(),
        }
    }

    /// A hand-edited bad entry in `open_nodes` is skipped (logged); the
    /// rest of the file, its other entries and servers included, loads and
    /// saves as before.
    #[test]
    fn a_malformed_open_node_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            br#"{"recent_hosts": ["pve1"], "open_nodes": ["pve1", 7, {"server": "s1"},
                {"server": "s1", "node": "pve2"}, null],
                "servers": [{"id": "s1", "label": "Lab", "host": "pve.lan", "port": 8006,
                "token_id": "root@pam!xorp"}]}"#,
        )
        .unwrap();
        let mut s = Settings::load(&path).unwrap();
        assert_eq!(
            s.open_nodes,
            vec![
                OpenNode::Ssh("pve1".into()),
                OpenNode::Tree {
                    server: "s1".into(),
                    node: "pve2".into()
                }
            ]
        );
        assert_eq!(s.servers.len(), 1);
        s.push_recent("pve3");
        s.save(&path).unwrap();
        let again = Settings::load(&path).unwrap();
        assert_eq!(again.open_nodes, s.open_nodes);
        assert_eq!(again.recent_hosts, vec!["pve3", "pve1"]);
        // Not a list at all is still an error: the file is left alone.
        std::fs::write(&path, br#"{"open_nodes": "pve1"}"#).unwrap();
        assert!(Settings::load(&path).is_err());
    }

    fn dynamic(mode: ThemeMode, light: &str, dark: &str) -> ThemeSetting {
        ThemeSetting::Dynamic {
            mode,
            light: light.into(),
            dark: dark.into(),
        }
    }

    fn load_json(v: serde_json::Value) -> (tempfile::TempDir, PathBuf, Settings) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
        let s = Settings::load(&path).unwrap();
        (dir, path, s)
    }

    fn saved(s: &Settings, path: &Path) -> serde_json::Value {
        s.save(path).unwrap();
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn theme_absent_is_default_and_not_written() {
        let (_d, path, s) = load_json(serde_json::json!({"recent_hosts": ["a"]}));
        assert_eq!(s.theme, ThemeSetting::default());
        assert_eq!(
            s.theme,
            dynamic(ThemeMode::System, "Xorp Light", "Xorp Dark")
        );
        assert!(saved(&s, &path).get("theme").is_none());
    }

    #[test]
    fn theme_string_form_loads() {
        let (_d, path, s) = load_json(serde_json::json!({"theme": "One Dark"}));
        assert_eq!(s.theme, ThemeSetting::Static("One Dark".into()));
        assert_eq!(saved(&s, &path)["theme"], serde_json::json!("One Dark"));
    }

    #[test]
    fn theme_object_form_loads() {
        let v = serde_json::json!({"mode": "dark", "light": "L", "dark": "D"});
        let (_d, path, s) = load_json(serde_json::json!({ "theme": v }));
        assert_eq!(s.theme, dynamic(ThemeMode::Dark, "L", "D"));
        assert_eq!(saved(&s, &path)["theme"], v);
    }

    #[test]
    fn theme_object_without_mode_follows_system() {
        let v = serde_json::json!({"light": "L", "dark": "D"});
        let (_d, path, s) = load_json(serde_json::json!({ "theme": v }));
        assert_eq!(s.theme, dynamic(ThemeMode::System, "L", "D"));
        assert!(!s.theme_malformed());
        assert_eq!(saved(&s, &path)["theme"], v);
    }

    #[test]
    fn theme_malformed_only_for_a_value_that_does_not_parse() {
        let (_d, _p, s) = load_json(serde_json::json!({"recent_hosts": ["a"]}));
        assert!(!s.theme_malformed());
        let (_d, _p, s) = load_json(serde_json::json!({"theme": "One Dark"}));
        assert!(!s.theme_malformed());
        let (_d, _p, mut s) = load_json(serde_json::json!({"theme": {"mode": 7}}));
        assert!(s.theme_malformed());
        s.set_theme_choice("Picked", Appearance::Dark);
        assert!(!s.theme_malformed());
    }

    #[test]
    fn malformed_theme_is_kept_verbatim() {
        let (_d, path, s) =
            load_json(serde_json::json!({"recent_hosts": ["a"], "theme": {"mode": 7}}));
        assert_eq!(s.theme, ThemeSetting::default());
        assert_eq!(s.recent_hosts, vec!["a".to_string()]);
        assert_eq!(saved(&s, &path)["theme"], serde_json::json!({"mode": 7}));
    }

    #[test]
    fn choice_replaces_malformed_theme() {
        let (_d, path, mut s) = load_json(serde_json::json!({"theme": {"mode": 7}}));
        s.set_theme_choice("Picked", Appearance::Dark);
        assert_eq!(s.theme, dynamic(ThemeMode::System, "Xorp Light", "Picked"));
        assert_eq!(
            saved(&s, &path)["theme"],
            serde_json::json!({"mode": "system", "light": "Xorp Light", "dark": "Picked"})
        );
    }

    #[test]
    fn choice_on_static_writes_a_string() {
        let (_d, path, mut s) = load_json(serde_json::json!({"theme": "Old"}));
        s.set_theme_choice("New", Appearance::Light);
        assert_eq!(saved(&s, &path)["theme"], serde_json::json!("New"));
    }

    #[test]
    fn with_choice_static_replaces_string() {
        let t = ThemeSetting::Static("A".into());
        assert_eq!(
            t.with_choice("B", Appearance::Dark),
            ThemeSetting::Static("B".into())
        );
    }

    #[test]
    fn with_choice_dynamic_system_writes_current_slot() {
        let t = dynamic(ThemeMode::System, "L", "D");
        assert_eq!(
            t.with_choice("X", Appearance::Dark),
            dynamic(ThemeMode::System, "L", "X")
        );
        assert_eq!(
            t.with_choice("X", Appearance::Light),
            dynamic(ThemeMode::System, "X", "D")
        );
    }

    #[test]
    fn with_choice_dynamic_forced_light_writes_light_slot_even_when_system_dark() {
        let t = dynamic(ThemeMode::Light, "L", "D");
        assert_eq!(
            t.with_choice("X", Appearance::Dark),
            dynamic(ThemeMode::Light, "X", "D")
        );
    }

    #[test]
    fn name_for_each_mode() {
        let sys = dynamic(ThemeMode::System, "L", "D");
        assert_eq!(sys.name_for(Appearance::Light), "L");
        assert_eq!(sys.name_for(Appearance::Dark), "D");
        let light = dynamic(ThemeMode::Light, "L", "D");
        assert_eq!(light.name_for(Appearance::Dark), "L");
        assert_eq!(
            light.effective_appearance(Appearance::Dark),
            Appearance::Light
        );
        let dark = dynamic(ThemeMode::Dark, "L", "D");
        assert_eq!(dark.name_for(Appearance::Light), "D");
        let st = ThemeSetting::Static("S".into());
        assert_eq!(st.name_for(Appearance::Dark), "S");
        assert_eq!(
            st.effective_appearance(Appearance::Light),
            Appearance::Light
        );
    }

    #[test]
    fn m3_settings_load_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let m3 = serde_json::json!({
            "recent_hosts": ["pve1"],
            "open_nodes": ["pve1", {"server": "a", "node": "pve1"}],
            "servers": [{"id": "a", "label": "Lab", "host": "pve.lan", "port": 8006,
                "token_id": "root@pam!xorp", "cert_sha256": null,
                "cert_system_trusted": false,
                "node_overrides": {"pve1": "10.0.0.1"}}],
            "sidebar": {"visible": true, "width": 260},
            "tasks_expanded": false
        });
        std::fs::write(&path, serde_json::to_vec(&m3).unwrap()).unwrap();
        let s = Settings::load(&path).unwrap();
        assert_eq!(
            s.open_nodes[1],
            OpenNode::Tree {
                server: "a".into(),
                node: "pve1".into()
            }
        );
        s.save(&path).unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        // The saved file carries `layout` (migrated from `sidebar`) in place
        // of `sidebar` and `tasks_expanded`; the rest is unchanged.
        let mut expected = m3.clone();
        let o = expected.as_object_mut().unwrap();
        o.remove("sidebar");
        o.remove("tasks_expanded");
        o.insert(
            "layout".into(),
            serde_json::to_value(LayoutSettings::default()).unwrap(),
        );
        assert_eq!(saved, expected);
    }

    #[test]
    fn guest_entries_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            br#"{"open_nodes": [{"server":"a","guest":101},{"server":"a","detail":101},
                {"server":"a","node":"pve1"}]}"#,
        )
        .unwrap();
        let s = Settings::load(&path).unwrap();
        assert_eq!(
            s.open_nodes,
            vec![
                OpenNode::Guest {
                    server: "a".into(),
                    guest: 101
                },
                OpenNode::Detail {
                    server: "a".into(),
                    detail: 101
                },
                OpenNode::Tree {
                    server: "a".into(),
                    node: "pve1".into()
                },
            ]
        );
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path).unwrap().open_nodes, s.open_nodes);
        // Neither new shape is mistaken for the other, and a bare server
        // entry is still dropped.
        let v = serde_json::to_value(&s.open_nodes).unwrap();
        assert_eq!(v[0], serde_json::json!({"server":"a","guest":101}));
        assert_eq!(v[1], serde_json::json!({"server":"a","detail":101}));
    }

    /// An M4 file (every entry shape it could hold) loads exactly as
    /// before; a node detail entry is its own shape, and round-trips.
    #[test]
    fn m4_settings_load_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            br#"{"recent_hosts": ["pve1"], "open_nodes": ["pve1",
                {"server":"a","node":"pve1"}, {"server":"a","guest":101},
                {"server":"a","detail":102}],
                "sidebar": {"visible": false, "width": 300}, "tasks_expanded": true}"#,
        )
        .unwrap();
        let s = Settings::load(&path).unwrap();
        assert_eq!(
            s.open_nodes,
            vec![
                OpenNode::Ssh("pve1".into()),
                OpenNode::Tree {
                    server: "a".into(),
                    node: "pve1".into()
                },
                OpenNode::Guest {
                    server: "a".into(),
                    guest: 101
                },
                OpenNode::Detail {
                    server: "a".into(),
                    detail: 102
                },
            ]
        );
        assert_eq!(s.recent_hosts, vec!["pve1".to_owned()]);
        assert!(!s.layout.left.visible);
        assert_eq!(s.layout.left.size, Some(300));

        let entry: OpenNode =
            serde_json::from_str(r#"{"server":"a","node_detail":"pve1"}"#).unwrap();
        assert_eq!(
            entry,
            OpenNode::NodeDetail {
                server: "a".into(),
                node_detail: "pve1".into()
            }
        );
        let mut s = s;
        let mut nodes = s.open_nodes.clone();
        nodes.push(entry.clone());
        nodes.push(entry.clone());
        s.set_open_nodes(&nodes);
        assert_eq!(s.open_nodes.len(), 5, "a repeat is dropped");
        s.save(&path).unwrap();
        let again = Settings::load(&path).unwrap();
        assert_eq!(again.open_nodes, s.open_nodes);
        assert_eq!(
            serde_json::to_value(&again.open_nodes[4]).unwrap(),
            serde_json::json!({"server":"a","node_detail":"pve1"})
        );
    }

    #[test]
    fn guests_default_root() {
        let mut s = server("a");
        assert_eq!(s.guest_user(999), "root");
        s.guests.insert(
            999,
            GuestSettings {
                user: Some("ubuntu".into()),
                address: None,
            },
        );
        assert_eq!(s.guest_user(999), "ubuntu");
        assert_eq!(s.guest_user(1), "root");
        // An entry with only an address keeps the default user.
        s.guests.insert(
            5,
            GuestSettings {
                user: None,
                address: Some("10.0.0.5".into()),
            },
        );
        assert_eq!(s.guest_user(5), "root");
    }

    #[test]
    fn guests_serialize_only_when_set() {
        let mut s = server("a");
        let v = serde_json::to_value(&s).unwrap();
        assert!(v.get("guests").is_none());
        s.guests.insert(
            7,
            GuestSettings {
                user: Some("u".into()),
                address: None,
            },
        );
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["guests"], serde_json::json!({"7": {"user": "u"}}));
        assert_eq!(serde_json::from_value::<ServerConfig>(v).unwrap(), s);
    }

    #[test]
    fn address_rejects_user_prefix() {
        let copy = r#"Set the user with "Log in as…", not here."#;
        assert_eq!(validate_guest_address("root@10.0.0.5"), Err(copy));
        assert_eq!(validate_guest_address("@host"), Err(copy));
        assert_eq!(validate_guest_address("  "), Ok(None));
        assert_eq!(validate_guest_address(""), Ok(None));
        assert_eq!(
            validate_guest_address(" 10.0.0.5:2222 "),
            Ok(Some("10.0.0.5:2222".into()))
        );
        assert_eq!(
            validate_guest_address("[fd00::1]:22"),
            Ok(Some("[fd00::1]:22".into()))
        );
        assert_eq!(
            validate_guest_address("fd00::1"),
            Ok(Some("fd00::1".into()))
        );
        assert!(validate_guest_address("host:notaport").is_err());
        assert!(validate_guest_address(":22").is_err());
    }

    #[test]
    fn old_settings_without_servers_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            br#"{"recent_hosts": ["pve1"], "open_nodes": ["pve1", "root@10.0.0.5"]}"#,
        )
        .unwrap();
        let s = Settings::load(&path).unwrap();
        assert_eq!(
            s.open_nodes,
            vec![
                OpenNode::Ssh("pve1".into()),
                OpenNode::Ssh("root@10.0.0.5".into())
            ]
        );
        assert!(s.servers.is_empty());
        assert_eq!(s.layout, LayoutSettings::default());
        assert!(s.layout.left.visible);
    }

    #[test]
    fn sidebar_settings_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut s = Settings::default();
        s.layout.left.visible = false;
        s.layout.left.size = Some(300);
        s.save(&path).unwrap();
        let loaded = Settings::load(&path).unwrap();
        assert_eq!(loaded.layout.left, s.layout.left);
        let clamp = |width| {
            SidebarSettings {
                visible: true,
                width,
            }
            .clamped_width()
        };
        assert_eq!(clamp(0), SIDEBAR_MIN_WIDTH);
        assert_eq!(clamp(100_000), SIDEBAR_MAX_WIDTH);
        assert_eq!(clamp(300), 300);
        // A partial entry fills in the rest.
        std::fs::write(&path, br#"{"sidebar": {"visible": false}}"#).unwrap();
        let migrated = Settings::load(&path).unwrap();
        assert!(!migrated.layout.left.visible);
        assert_eq!(migrated.layout.left.size, Some(SIDEBAR_WIDTH));
    }

    /// The old tasks panel's fields load without error and are dropped:
    /// the bottom dock is the default.
    #[test]
    fn old_tasks_panel_fields_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, br#"{"tasks_expanded": true, "tasks_height": 300}"#).unwrap();
        let s = Settings::load(&path).unwrap();
        assert_eq!(s.layout.bottom, LayoutSettings::default().bottom);
        s.save(&path).unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(saved.get("tasks_expanded").is_none());
        assert!(saved.get("tasks_height").is_none());
    }

    #[test]
    fn servers_and_tree_nodes_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Xorp").join("settings.json");
        let mut s = Settings::default();
        let mut srv = server("0123456789ab");
        srv.node_overrides.insert("pve1".into(), "10.0.0.1".into());
        s.upsert_server(srv.clone());
        s.set_open_nodes(&[
            OpenNode::Ssh(" pve1 ".into()),
            OpenNode::Tree {
                server: "0123456789ab".into(),
                node: "pve1".into(),
            },
            OpenNode::Tree {
                server: "0123456789ab".into(),
                node: "pve1".into(),
            },
            OpenNode::Ssh("PVE1".into()),
        ]);
        assert_eq!(s.open_nodes.len(), 2, "ssh deduped by host_key, tree by id");
        s.save(&path).unwrap();
        let loaded = Settings::load(&path).unwrap();
        assert_eq!(loaded, s);
        assert_eq!(loaded.server("0123456789ab"), Some(&srv));

        srv.label = "Renamed".into();
        s.upsert_server(srv);
        assert_eq!(s.servers.len(), 1);
        assert_eq!(s.servers[0].label, "Renamed");
        assert!(s.remove_server("0123456789ab").is_some());
        assert!(s.remove_server("0123456789ab").is_none());
        assert!(s.servers.is_empty());
    }

    #[test]
    fn trust_mapping() {
        let fp = Fingerprint::of_der(b"cert");
        let mut s = server("a");
        assert_eq!(s.trust(), CertTrust::Unknown);

        s.record_trust(fp, true);
        assert_eq!(s.trust(), CertTrust::System { last: fp });
        assert_eq!(s.cert_sha256.as_deref(), Some(fp.to_string().as_str()));

        s.record_trust(fp, false);
        assert_eq!(s.trust(), CertTrust::Pinned(fp));

        s.cert_sha256 = Some("not a fingerprint".into());
        assert_eq!(s.trust(), CertTrust::Unknown, "hand-edited garbage");

        assert_eq!(
            s.endpoint(),
            Endpoint {
                host: "pve.lan".into(),
                port: 8006,
                token_id: "root@pam!xorp".into()
            }
        );
    }

    #[test]
    fn settings_never_hold_secrets() {
        // ServerConfig has no secret field: destructuring it exhaustively
        // fails to compile if one is ever added without updating this test.
        let ServerConfig {
            id: _,
            label: _,
            host: _,
            port: _,
            token_id: _,
            cert_sha256: _,
            cert_system_trusted: _,
            node_overrides: _,
            guests: _,
        } = server("a");
        let mut s = Settings::default();
        s.upsert_server(server("a"));
        let json = serde_json::to_string(&s).unwrap();
        assert!(!json.contains("secret\""), "{json}");
        assert!(!json.contains("token_secret"), "{json}");
    }

    #[test]
    fn server_ids_are_12_lowercase_hex() {
        let a = new_server_id();
        assert_eq!(a.len(), 12);
        assert!(
            a.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert_ne!(a, new_server_id());
    }

    #[test]
    fn open_nodes_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Xorp").join("settings.json");
        let mut s = Settings::default();
        s.push_recent("pve1");
        s.set_open_nodes(&[
            OpenNode::Ssh("pve2".into()),
            OpenNode::Ssh(" root@10.0.0.5 ".into()),
            OpenNode::Ssh("PVE2".into()),
            OpenNode::Ssh("   ".into()),
            OpenNode::Ssh("pve1".into()),
        ]);
        assert_eq!(
            s.open_nodes,
            vec![
                OpenNode::Ssh("pve2".into()),
                OpenNode::Ssh("root@10.0.0.5".into()),
                OpenNode::Ssh("pve1".into())
            ],
            "tab order kept, trimmed, blanks and case-insensitive duplicates dropped"
        );
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path).unwrap(), s);
    }

    #[test]
    fn old_settings_file_without_open_nodes_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, br#"{"recent_hosts": ["pve1", "pve2"]}"#).unwrap();
        let s = Settings::load(&path).unwrap();
        assert_eq!(s.recent_hosts, vec!["pve1".to_string(), "pve2".into()]);
        assert!(s.open_nodes.is_empty());
    }

    #[test]
    fn save_then_load_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Xorp").join("settings.json");
        let mut s = Settings::default();
        s.push_recent("pve1");
        s.push_recent("root@10.0.0.5");
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path).unwrap(), s);
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec!["settings.json"], "no temp file left behind");
    }

    #[test]
    fn m5_file_maps_sidebar_to_left_dock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            br#"{"open_nodes": [{"server":"a","node":"pve1"}, {"server":"a","guest":101},
                {"server":"a","detail":102}, {"server":"a","node_detail":"pve1"}],
                "sidebar": {"visible": false, "width": 300}, "tasks_expanded": true}"#,
        )
        .unwrap();
        let s = Settings::load(&path).unwrap();
        assert!(!s.layout.left.visible);
        assert_eq!(s.layout.left.size, Some(300));
        assert_eq!(s.layout.bottom, LayoutSettings::default().bottom);
        assert_eq!(s.open_nodes.len(), 4);
    }

    #[test]
    fn layout_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut s = Settings::default();
        s.layout.right = DockSettings {
            panels: vec![PanelId::Tasks],
            active: Some(PanelId::Tasks),
            size: Some(320),
            visible: true,
        };
        s.layout.bottom_maximized = true;
        s.layout.selection = Some(RowKey::Guest {
            server: "a".into(),
            vmid: 101,
        });
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path).unwrap().layout, s.layout);
    }

    #[test]
    fn saved_file_has_layout_not_sidebar() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        Settings::default().save(&path).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let o = v.as_object().unwrap();
        assert!(o.contains_key("layout"));
        assert!(!o.contains_key("sidebar"));
        assert!(!o.contains_key("tasks_expanded"));
        assert!(!o.contains_key("tasks_height"));
    }

    /// A `layout` that isn't one (a hand-edit, a later build's) is logged
    /// and replaced by the default, migrated from `sidebar`: the servers
    /// still load and the file can still be saved.
    #[test]
    fn a_malformed_layout_loads_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            br#"{"servers": [{"id":"a","label":"Lab","host":"h","port":8006,
                "token_id":"u@pam!t"}],
                "sidebar": {"visible": false, "width": 300},
                "layout": {"left": 7, "selection": {"nope": true}}}"#,
        )
        .unwrap();
        let s = Settings::load(&path).unwrap();
        assert_eq!(s.servers.len(), 1);
        let mut expected = LayoutSettings::default();
        expected.left.visible = false;
        expected.left.size = Some(300);
        assert_eq!(s.layout, expected, "the sidebar's migration");

        std::fs::write(&path, br#"{"servers": [], "layout": "garbage"}"#).unwrap();
        let s = Settings::load_or_default(&path);
        assert_eq!(s.layout, LayoutSettings::default());
        s.save(&path).expect("loaded: saves are allowed");
    }

    /// A panel this build doesn't know (a later milestone's) is skipped,
    /// as an active panel and in a dock's list; the rest of the layout
    /// stands.
    #[test]
    fn an_unknown_panel_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            br#"{"layout": {"right": {"panels": ["future", "tasks"], "active": "future",
                "size": 320, "visible": true}, "bottom_maximized": true}}"#,
        )
        .unwrap();
        let s = Settings::load(&path).unwrap();
        assert_eq!(
            s.layout.right,
            DockSettings {
                panels: vec![PanelId::Tasks],
                active: None,
                size: Some(320),
                visible: true,
            }
        );
        assert!(s.layout.bottom_maximized);
    }
}
