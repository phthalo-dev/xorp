//! Embedded SVG icon set and the GPUI asset source that serves it.

use std::borrow::Cow;

use gpui::{AssetSource, Hsla, Result, SharedString, Styled, Svg, px, svg};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    PanelLeft,
    Terminal,
    ListChecks,
    Plus,
    ChevronDown,
    Ellipsis,
    Close,
    ChevronRight,
    Network,
    Server,
    Monitor,
    Box,
    Folder,
    FolderOpen,
    Database,
}

impl Icon {
    pub const ALL: [Icon; 15] = [
        Icon::PanelLeft,
        Icon::Terminal,
        Icon::ListChecks,
        Icon::Plus,
        Icon::ChevronDown,
        Icon::Ellipsis,
        Icon::Close,
        Icon::ChevronRight,
        Icon::Network,
        Icon::Server,
        Icon::Monitor,
        Icon::Box,
        Icon::Folder,
        Icon::FolderOpen,
        Icon::Database,
    ];

    /// The asset path GPUI resolves through [`Assets`].
    pub fn path(self) -> &'static str {
        match self {
            Icon::PanelLeft => "icons/panel-left.svg",
            Icon::Terminal => "icons/terminal.svg",
            Icon::ListChecks => "icons/list-checks.svg",
            Icon::Plus => "icons/plus.svg",
            Icon::ChevronDown => "icons/chevron-down.svg",
            Icon::Ellipsis => "icons/ellipsis.svg",
            Icon::Close => "icons/x.svg",
            Icon::ChevronRight => "icons/chevron-right.svg",
            Icon::Network => "icons/network.svg",
            Icon::Server => "icons/server.svg",
            Icon::Monitor => "icons/monitor.svg",
            Icon::Box => "icons/box.svg",
            Icon::Folder => "icons/folder.svg",
            Icon::FolderOpen => "icons/folder-open.svg",
            Icon::Database => "icons/database.svg",
        }
    }

    fn bytes(self) -> &'static [u8] {
        match self {
            Icon::PanelLeft => include_bytes!("../assets/icons/panel-left.svg"),
            Icon::Terminal => include_bytes!("../assets/icons/terminal.svg"),
            Icon::ListChecks => include_bytes!("../assets/icons/list-checks.svg"),
            Icon::Plus => include_bytes!("../assets/icons/plus.svg"),
            Icon::ChevronDown => include_bytes!("../assets/icons/chevron-down.svg"),
            Icon::Ellipsis => include_bytes!("../assets/icons/ellipsis.svg"),
            Icon::Close => include_bytes!("../assets/icons/x.svg"),
            Icon::ChevronRight => include_bytes!("../assets/icons/chevron-right.svg"),
            Icon::Network => include_bytes!("../assets/icons/network.svg"),
            Icon::Server => include_bytes!("../assets/icons/server.svg"),
            Icon::Monitor => include_bytes!("../assets/icons/monitor.svg"),
            Icon::Box => include_bytes!("../assets/icons/box.svg"),
            Icon::Folder => include_bytes!("../assets/icons/folder.svg"),
            Icon::FolderOpen => include_bytes!("../assets/icons/folder-open.svg"),
            Icon::Database => include_bytes!("../assets/icons/database.svg"),
        }
    }
}

/// Serves the embedded icons to GPUI.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(Icon::ALL
            .into_iter()
            .find(|icon| icon.path() == path)
            .map(|icon| Cow::Borrowed(icon.bytes())))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(Icon::ALL
            .into_iter()
            .map(Icon::path)
            .filter(|p| p.starts_with(path))
            .map(SharedString::from)
            .collect())
    }
}

/// A 14px icon tinted with `color`.
pub fn icon(icon: Icon, color: Hsla) -> Svg {
    svg().path(icon.path()).size(px(14.)).text_color(color)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_loads() {
        for icon in Icon::ALL {
            let bytes = Assets
                .load(icon.path())
                .unwrap()
                .unwrap_or_else(|| panic!("missing {}", icon.path()));
            let text = std::str::from_utf8(&bytes).unwrap();
            assert!(text.starts_with("<svg"), "{}", icon.path());
            assert!(text.contains("currentColor"), "{}", icon.path());
        }
    }

    #[test]
    fn unknown_path_is_none() {
        assert!(Assets.load("icons/nope.svg").unwrap().is_none());
    }
}
