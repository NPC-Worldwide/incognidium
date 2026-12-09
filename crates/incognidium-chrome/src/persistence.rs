use crate::theme::ThemeName;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::PathBuf;

/// How the browser should behave when it starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StartupBehavior {
    NewTabPage,
    Homepage,
    RestoreSession,
}

impl Default for StartupBehavior {
    fn default() -> Self {
        StartupBehavior::NewTabPage
    }
}

/// User-configurable browser settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    pub search_engine_url: String,
    pub homepage: String,
    #[serde(default)]
    pub theme: ThemeName,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent_color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_width: Option<u32>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_height: Option<u32>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_x: Option<i32>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_y: Option<i32>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_maximized: Option<bool>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_fullscreen: Option<bool>,
    #[serde(default)]
    pub show_toolbar_hints: bool,
    #[serde(default)]
    pub show_bookmarks_bar: bool,
    #[serde(default)]
    pub downloads_dir: Option<String>,
    #[serde(default)]
    pub startup_behavior: StartupBehavior,
    #[serde(default = "default_zoom_default")]
    pub default_zoom: f32,
    #[serde(default)]
    pub show_status_bar: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            search_engine_url: "https://duckduckgo.com/?q=%s".to_string(),
            homepage: "about:home".to_string(),
            theme: ThemeName::default(),
            accent_color: None,
            window_width: None,
            window_height: None,
            window_x: None,
            window_y: None,
            is_maximized: None,
            is_fullscreen: None,
            show_toolbar_hints: true,
            show_bookmarks_bar: false,
            show_status_bar: true,
            downloads_dir: None,
            startup_behavior: StartupBehavior::default(),
            default_zoom: default_zoom_default(),
        }
    }
}

fn default_zoom_default() -> f32 {
    1.0
}

/// One history visit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub url: String,
    pub title: String,
    #[serde(default)]
    pub visited_at: u64,
}

/// One bookmark.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bookmark {
    pub url: String,
    pub title: String,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub folder: Option<String>,
}

/// All persisted user data.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UserData {
    #[serde(default)]
    pub settings: Settings,
    #[serde(default)]
    pub history: Vec<HistoryEntry>,
    #[serde(default)]
    pub bookmarks: Vec<Bookmark>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub closed_tabs: Vec<String>,
}

fn config_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".config/incognidium")
}

/// Expose the user data directory so other crates can store additional files.
pub fn user_data_dir() -> PathBuf {
    config_dir()
}

pub fn load_user_data() -> io::Result<UserData> {
    let path = config_dir().join("userdata.json");
    if !path.exists() {
        return Ok(UserData::default());
    }
    let text = fs::read_to_string(&path)?;
    serde_json::from_str(&text).map_err(|e| {
        eprintln!(
            "[persistence] Failed to parse {}: {e}. Falling back to default user data.",
            path.display()
        );
        io::Error::new(io::ErrorKind::InvalidData, e)
    })
}

pub fn save_user_data(data: &UserData) -> io::Result<()> {
    let dir = config_dir();
    fs::create_dir_all(&dir)?;
    let path = dir.join("userdata.json");
    let text = serde_json::to_string_pretty(data)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    fs::write(path, text)
}
