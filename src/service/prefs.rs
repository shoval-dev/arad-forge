// SPDX-License-Identifier: GPL-3.0-only
//! Lightweight zero-dependency JSON persistence for window/shell UI preferences
//! (theme, layout, image packs path, recent archives) stored at `%APPDATA%\arad-forge\prefs.json`,
//! with automatic one-way fallback migration from legacy `prefs.tsv`.

use std::path::PathBuf;

use crate::core::archive::crypto::normalize_archive_path;
use crate::core::text::{JsonValue, app_config_dir, parse_json, to_json_pretty};

pub(crate) const MAX_RECENT: usize = 8;
pub(crate) const MAX_WORKSPACE_TABS: usize = 64;
pub(crate) const DEFAULT_PREVIEW_VOLUME: u32 = 25;

/// A bounded navigation snapshot for an explicitly reopened recent archive.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkspaceBookmark {
    pub source: String,
    pub tabs: Vec<String>,
    pub second: Vec<String>,
    pub active: String,
    pub below: bool,
    pub split: f32,
    pub line: usize,
    pub col: usize,
    pub inspector: usize,
}

/// Recent-list identity: Windows paths ignore ASCII case, others are exact.
fn same_path(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

impl WorkspaceBookmark {
    pub(crate) fn valid_path(path: &str) -> bool {
        !path.is_empty() && path.len() <= 4096 && !path.contains('\0')
    }

    fn parse(row: &JsonValue) -> Option<Self> {
        let paths = |key| {
            row.get(key)
                .and_then(JsonValue::as_array)
                .unwrap_or_default()
                .iter()
                .filter_map(JsonValue::as_str)
                .filter(|s| Self::valid_path(s))
                .take(MAX_WORKSPACE_TABS)
                .map(normalize_archive_path)
                .collect()
        };
        Some(Self {
            source: row.get_str("source")?.to_owned(),
            active: normalize_archive_path(row.get_str("active").filter(|s| Self::valid_path(s))?),
            tabs: paths("tabs"),
            second: paths("second"),
            below: row.get_bool("below", false),
            split: row
                .get("split")
                .and_then(JsonValue::as_f32)
                .unwrap_or_default()
                .clamp(0., 7680.),
            line: row.get_usize_clamped("line", 0, 16_777_216, 0),
            col: row.get_usize_clamped("col", 0, 16_777_216, 0),
            inspector: row.get_usize_clamped("inspector", 0, 3, 0),
        })
    }
    fn json(&self) -> JsonValue {
        let paths = |items: &[String]| {
            JsonValue::Array(
                items
                    .iter()
                    .filter(|s| Self::valid_path(s))
                    .take(MAX_WORKSPACE_TABS)
                    .cloned()
                    .map(JsonValue::String)
                    .collect(),
            )
        };
        JsonValue::obj(vec![
            ("source", JsonValue::String(self.source.clone())),
            ("active", JsonValue::String(self.active.clone())),
            ("tabs", paths(&self.tabs)),
            ("second", paths(&self.second)),
            ("below", JsonValue::Bool(self.below)),
            ("split", JsonValue::Number(self.split.into())),
            ("line", JsonValue::Number(self.line as f64)),
            ("col", JsonValue::Number(self.col as f64)),
            ("inspector", JsonValue::Number(self.inspector as f64)),
        ])
    }
}

/// Persisted workbench shell preferences shared between startup and runtime.
#[derive(Clone, Debug, PartialEq)]
pub struct UserPrefs {
    pub theme_id: String,
    pub show_left: bool,
    pub show_right: bool,
    pub compact_ui: bool,
    pub preview_volume: u32,
    /// Normal (restored) size in logical pixels, never the maximized viewport.
    pub window_size: (f32, f32),
    pub maximized: bool,
    pub left_width: f32,
    pub right_width: f32,
    pub image_packs_dir: String,
    pub recent_archives: Vec<String>,
    pub restore_tabs: bool,
    pub workspaces: Vec<WorkspaceBookmark>,
    pub mcp_enabled: bool,
    pub mcp_port: u16,
    pub index_cache_enabled: bool,
    pub index_cache_dir: String,
}

impl Default for UserPrefs {
    fn default() -> Self {
        Self {
            theme_id: "zed-one-light".into(),
            show_left: true,
            show_right: true,
            compact_ui: false,
            preview_volume: DEFAULT_PREVIEW_VOLUME,
            window_size: (1380.0, 860.0),
            maximized: false,
            left_width: 270.0,
            right_width: 290.0,
            image_packs_dir: String::new(),
            recent_archives: Vec::new(),
            restore_tabs: true,
            workspaces: Vec::new(),
            mcp_enabled: true,
            mcp_port: 19527,
            index_cache_enabled: true,
            index_cache_dir: String::new(),
        }
    }
}

impl UserPrefs {
    /// Ignore minimized windows and transient zero-sized resize events.
    pub fn remember_window(&mut self, maximized: bool, width: f32, height: f32) {
        if !width.is_finite() || !height.is_finite() || width < 1.0 || height < 1.0 {
            return;
        }
        self.maximized = maximized;
        if !maximized {
            self.window_size = (
                width.round().clamp(960.0, 7680.0),
                height.round().clamp(620.0, 4320.0),
            );
        }
    }

    pub fn load() -> Self {
        if let Some(json_path) = default_prefs_path()
            && let Ok(text) = std::fs::read_to_string(&json_path)
        {
            return Self::parse(&text);
        }
        if let Some(tsv_path) = legacy_prefs_path()
            && let Ok(text) = std::fs::read_to_string(&tsv_path)
        {
            return Self::parse_legacy_tsv(&text);
        }
        Self::default()
    }

    pub fn save(&self) {
        let _ = self.save_result();
    }

    pub(crate) fn save_result(&self) -> std::io::Result<()> {
        let Some(path) = default_prefs_path() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "配置目录不可用",
            ));
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, self.serialize())
    }

    pub fn record_recent(&mut self, path: &str) {
        let norm = path.trim();
        if norm.is_empty() {
            return;
        }
        self.recent_archives.retain(|p| !same_path(p, norm));
        self.recent_archives.insert(0, norm.to_owned());
        self.recent_archives.truncate(MAX_RECENT);
        // Keep the stored spelling in sync with the recent entry on Windows.
        #[cfg(windows)]
        for workspace in &mut self.workspaces {
            if workspace.source.eq_ignore_ascii_case(norm) {
                norm.clone_into(&mut workspace.source);
            }
        }
        self.workspaces
            .retain(|w| self.recent_archives.contains(&w.source));
    }

    pub fn remove_recent(&mut self, path: &str) {
        self.workspaces.retain(|w| !same_path(&w.source, path));
        self.recent_archives.retain(|p| !same_path(p, path));
    }

    /// Parses either JSON (`prefs.json`) or legacy TSV (`prefs.tsv`) automatically.
    pub fn parse(text: &str) -> Self {
        let trimmed = text.trim_start_matches('\u{FEFF}').trim_start();
        if trimmed.starts_with('{')
            && let Ok(root) = parse_json(trimmed)
        {
            return Self::from_json(&root);
        }
        Self::parse_legacy_tsv(text)
    }

    fn from_json(root: &JsonValue) -> Self {
        let mut prefs = Self::default();
        if let Some(theme) = root.get_str("theme") {
            let t = theme.trim();
            if !t.is_empty() {
                prefs.theme_id = t.to_owned();
            }
        }
        prefs.show_left = root.get_bool("show_left", prefs.show_left);
        prefs.show_right = root.get_bool("show_right", prefs.show_right);
        prefs.compact_ui = root.get_bool("compact_ui", prefs.compact_ui);
        prefs.preview_volume =
            root.get_usize_clamped("preview_volume", 0, 100, DEFAULT_PREVIEW_VOLUME as usize)
                as u32;
        if let (Some(w), Some(h)) = (
            root.get("window_width").and_then(JsonValue::as_f32),
            root.get("window_height").and_then(JsonValue::as_f32),
        ) {
            prefs.remember_window(false, w, h);
        }
        prefs.maximized = root.get_bool("maximized", false);
        if let Some(w) = root.get("left_width").and_then(JsonValue::as_f32) {
            prefs.left_width = w.clamp(200.0, 520.0);
        }
        if let Some(w) = root.get("right_width").and_then(JsonValue::as_f32) {
            prefs.right_width = w.clamp(220.0, 520.0);
        }
        if let Some(dir) = root.get_str("image_packs_dir") {
            prefs.image_packs_dir = dir.trim().to_owned();
        }
        if let Some(items) = root.get("recent_archives").and_then(JsonValue::as_array) {
            for item in items {
                if let Some(p) = item.as_str() {
                    let trimmed = p.trim();
                    if !trimmed.is_empty() && prefs.recent_archives.len() < MAX_RECENT {
                        prefs.recent_archives.push(trimmed.to_owned());
                    }
                }
            }
        }
        prefs.restore_tabs = root.get_bool("restore_tabs", true);
        if prefs.restore_tabs
            && let Some(items) = root.get("workspaces").and_then(JsonValue::as_array)
        {
            prefs.workspaces = items
                .iter()
                .filter(|row| {
                    row.get_str("source")
                        .is_some_and(|s| prefs.recent_archives.iter().any(|p| p == s))
                })
                .filter_map(WorkspaceBookmark::parse)
                .take(MAX_RECENT)
                .collect();
        }
        prefs.mcp_enabled = root.get_bool("mcp_enabled", prefs.mcp_enabled);
        if let Some(port) = root.get("mcp_port").and_then(JsonValue::as_usize)
            && (1024..=65535).contains(&port)
        {
            prefs.mcp_port = port as u16;
        }
        prefs.index_cache_enabled = root.get_bool("index_cache_enabled", prefs.index_cache_enabled);
        if let Some(dir) = root.get_str("index_cache_dir") {
            prefs.index_cache_dir = dir.trim().to_owned();
        }
        prefs
    }

    fn parse_legacy_tsv(text: &str) -> Self {
        let mut prefs = Self::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('\t') else {
                continue;
            };
            match k {
                "theme" => prefs.theme_id = v.trim().to_owned(),
                "show_left" => prefs.show_left = v.trim() == "1",
                "show_right" => prefs.show_right = v.trim() == "1",
                "compact_ui" => prefs.compact_ui = v.trim() == "1",
                "left_width" => {
                    if let Ok(w) = v.trim().parse::<f32>() {
                        prefs.left_width = w.clamp(200.0, 520.0);
                    }
                }
                "right_width" => {
                    if let Ok(w) = v.trim().parse::<f32>() {
                        prefs.right_width = w.clamp(220.0, 520.0);
                    }
                }
                "image_packs_dir" => {
                    prefs.image_packs_dir = v.trim().to_owned();
                }
                "recent" => {
                    let p = v.trim();
                    if !p.is_empty() && prefs.recent_archives.len() < MAX_RECENT {
                        prefs.recent_archives.push(p.to_owned());
                    }
                }
                _ => {}
            }
        }
        prefs
    }

    pub fn serialize(&self) -> String {
        let recent = self
            .recent_archives
            .iter()
            .take(MAX_RECENT)
            .map(|p| JsonValue::String(p.clone()))
            .collect();
        let root = JsonValue::obj(vec![
            ("theme", JsonValue::String(self.theme_id.clone())),
            ("show_left", JsonValue::Bool(self.show_left)),
            ("show_right", JsonValue::Bool(self.show_right)),
            ("compact_ui", JsonValue::Bool(self.compact_ui)),
            (
                "preview_volume",
                JsonValue::Number(self.preview_volume.min(100).into()),
            ),
            ("window_width", JsonValue::Number(self.window_size.0.into())),
            (
                "window_height",
                JsonValue::Number(self.window_size.1.into()),
            ),
            ("maximized", JsonValue::Bool(self.maximized)),
            ("left_width", JsonValue::Number(f64::from(self.left_width))),
            (
                "right_width",
                JsonValue::Number(f64::from(self.right_width)),
            ),
            (
                "image_packs_dir",
                JsonValue::String(self.image_packs_dir.clone()),
            ),
            ("recent_archives", JsonValue::Array(recent)),
            ("restore_tabs", JsonValue::Bool(self.restore_tabs)),
            (
                "workspaces",
                JsonValue::Array(
                    self.workspaces
                        .iter()
                        .filter(|w| {
                            self.restore_tabs
                                && self.recent_archives.contains(&w.source)
                                && WorkspaceBookmark::valid_path(&w.active)
                        })
                        .take(MAX_RECENT)
                        .map(WorkspaceBookmark::json)
                        .collect(),
                ),
            ),
            ("mcp_enabled", JsonValue::Bool(self.mcp_enabled)),
            ("mcp_port", JsonValue::Number(f64::from(self.mcp_port))),
            (
                "index_cache_enabled",
                JsonValue::Bool(self.index_cache_enabled),
            ),
            (
                "index_cache_dir",
                JsonValue::String(self.index_cache_dir.clone()),
            ),
        ]);
        to_json_pretty(&root)
    }
}

fn default_prefs_path() -> Option<PathBuf> {
    app_config_dir().map(|dir| dir.join("prefs.json"))
}

fn legacy_prefs_path() -> Option<PathBuf> {
    app_config_dir().map(|dir| dir.join("prefs.tsv"))
}

#[cfg(test)]
mod tests {
    use super::{MAX_WORKSPACE_TABS, UserPrefs};

    #[test]
    fn index_cache_prefs_default_and_roundtrip() {
        let def = UserPrefs::parse("{}");
        assert!(def.index_cache_enabled);
        assert!(def.index_cache_dir.is_empty());

        let cache_dir = std::env::temp_dir().join("arad-forge-index");
        let cache_dir = cache_dir.to_string_lossy();
        let mut prefs = UserPrefs {
            index_cache_enabled: false,
            index_cache_dir: cache_dir.to_string(),
            ..Default::default()
        };
        let restored = UserPrefs::parse(&prefs.serialize());
        assert!(!restored.index_cache_enabled);
        assert_eq!(restored.index_cache_dir, cache_dir.as_ref());
        prefs.index_cache_dir.clear();
        prefs.index_cache_enabled = true;
        let restored2 = UserPrefs::parse(&prefs.serialize());
        assert!(restored2.index_cache_enabled);
        assert!(restored2.index_cache_dir.is_empty());
    }

    #[test]
    fn preview_volume_defaults_and_roundtrips() {
        assert_eq!(UserPrefs::parse("{}").preview_volume, 25);
        for level in [0, 11, 100, 999] {
            let prefs = UserPrefs::parse(&format!(r#"{{"preview_volume":{level}}}"#));
            assert_eq!(prefs.preview_volume, level.min(100));
            assert_eq!(UserPrefs::parse(&prefs.serialize()), prefs);
        }
    }

    #[test]
    fn workspace_snapshot_limits_apply_in_both_directions() {
        let mut prefs = UserPrefs::parse(
            r#"{
            "recent_archives":["fixture.pvf"],
            "workspaces":[
                {"source":"missing.pvf", "active":"skip"},
                {"source":"fixture.pvf", "active":"", "tabs":["skip"]},
                {"source":"fixture.pvf", "active":"A.TXT", "tabs":["", "A.TXT"], "split":9000}
            ]
        }"#,
        );
        assert_eq!(prefs.workspaces.len(), 1);
        let workspace = &mut prefs.workspaces[0];
        assert_eq!(workspace.active, "a.txt");
        assert_eq!(workspace.tabs, ["a.txt"]);
        assert_eq!(workspace.split, 7680.);
        workspace.tabs.push("x".repeat(4097));
        workspace.tabs.extend((0..100).map(|i| format!("{i}.txt")));
        let serialized = prefs.serialize();
        assert!(!serialized.contains(&"x".repeat(4097)));
        let restored = UserPrefs::parse(&serialized);
        assert_eq!(restored.workspaces[0].tabs.len(), MAX_WORKSPACE_TABS);
        prefs.restore_tabs = false;
        assert!(UserPrefs::parse(&prefs.serialize()).workspaces.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn changing_recent_path_case_keeps_the_workspace_until_removed() {
        let mut prefs = UserPrefs::parse(
            r#"{
            "recent_archives":["fixture.pvf"],
            "workspaces":[{"source":"fixture.pvf", "active":"a.txt", "tabs":["a.txt"]}]
        }"#,
        );
        prefs.record_recent("Fixture.pvf");
        assert_eq!(prefs.workspaces[0].source, "Fixture.pvf");
        prefs.remove_recent("fixture.pvf");
        assert!(prefs.workspaces.is_empty());
    }
}

#[cfg(test)]
mod same_path_tests {
    use super::same_path;

    #[test]
    fn recent_entries_ignore_ascii_case_only_on_windows() {
        assert!(same_path("a/Script.pvf", "a/Script.pvf"));
        assert_eq!(same_path("a/Script.pvf", "a/script.pvf"), cfg!(windows));
    }
}
