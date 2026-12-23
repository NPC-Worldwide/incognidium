use std::num::NonZeroU32;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use arboard::Clipboard;

mod chrome_ui;
use chrome_ui::{
    downloads_dir, draw_chevron, draw_scrollbar, draw_selection_highlight, pick_filename,
    unique_path, DownloadManager, TextSelection, ToolbarButton, BTN_BACK_X, BTN_SETTINGS_X,
};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, KeyEvent, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::ModifiersState;
use winit::keyboard::{Key, NamedKey};
use winit::window::{CursorIcon, Fullscreen, Icon, Window, WindowId};

use incognidium_chrome::{
    bookmark_folder_name, build_error_page, build_local_page, folder_url, is_bookmark_folder,
    load_bookmarks, load_history, load_settings, new_folder_bookmark, reset_settings_to_defaults,
    save_bookmarks, save_history, save_settings, Bookmark, HistoryEntry, Settings, StartupBehavior,
    Theme, ThemeName,
};
use incognidium_css::parse_css;
use incognidium_html::parse_html;
use incognidium_layout::{flatten_layout, layout_with_images, ImageSizes};
use incognidium_net::{
    fetch_bytes, fetch_bytes_with_referer, fetch_url, fetch_url_fast, resolve_url,
};
use incognidium_paint::{paint_with_images_and_canvas, ImageData};
use incognidium_style::resolve_styles;
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Rect, Transform};

use incognidium_devtools::{
    extract_links, extract_page_text, extract_title, DevToolsBridge, DevToolsCommand, NetworkEntry,
};
use incognidium_shell::engine_bridge::{take_pending_form_submission, FormSubmission};

use incognidium_shell::{
    collect_form_fields, collect_scripts, decode_and_downscale_image, encode_png_compressed,
    input_value, propagate_canvas_background, resolve_styles_with_container_sizes,
    save_png_compressed, set_input_value,
};

const DEFAULT_WIDTH: u32 = 1400;
const DEFAULT_HEIGHT: u32 = 900;
const TOOLBAR_HEIGHT: u32 = 40;
const MENU_BAR_HEIGHT: u32 = 32;
const STATUS_BAR_HEIGHT: u32 = 22;
const ADDR_BAR_LEFT: f32 = 252.0;

const ADDR_BAR_TOP: f32 = 6.0;
const ADDR_BAR_HEIGHT: f32 = 28.0;
const ADDR_BAR_RIGHT_MARGIN: f32 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SecurityScheme {
    Secure,
    Insecure,
    Local,
}

impl SecurityScheme {
    fn from_url(url: &str) -> Self {
        if url.starts_with("https://") {
            SecurityScheme::Secure
        } else if url.starts_with("http://") {
            SecurityScheme::Insecure
        } else {
            SecurityScheme::Local
        }
    }
}
const CONTENT_TOP_HEIGHT: u32 = MENU_BAR_HEIGHT + TOOLBAR_HEIGHT;
const BOOKMARKS_BAR_HEIGHT: u32 = 26;
const BTN_SIZE: f32 = 28.0;
const BTN_Y: f32 = 6.0;
const ADDR_BAR_STAR_SIZE: f32 = 16.0;
const ADDR_BAR_STAR_MARGIN: f32 = 6.0;
const ADDR_BAR_CLEAR_SIZE: f32 = 14.0;
const ADDR_BAR_CLEAR_MARGIN: f32 = 6.0;

/// Load the embedded transparent logo and downscale it to a window-icon size.
fn load_window_icon() -> Option<Icon> {
    let bytes = include_bytes!("../../../assets/logo_transparent.png");
    let img = image::load_from_memory(bytes).ok()?;
    // Keep the icon small enough for X11's maximum request size (~256 KiB total).
    let img = img.resize(128, 128, image::imageops::FilterType::Lanczos3);
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    Icon::from_rgba(rgba.into_raw(), w, h)
        .map_err(|e| log::warn!("Failed to create window icon: {e:?}"))
        .ok()
}

fn resolve_search_or_url(settings: &Settings, input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return "about:blank".to_string();
    }
    if trimmed.starts_with("about:")
        || trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("file://")
    {
        return trimmed.to_string();
    }
    let has_space = trimmed.contains(' ');
    let looks_like_url =
        !has_space && (trimmed.contains('.') || trimmed.eq_ignore_ascii_case("localhost"));
    if looks_like_url {
        return format!("http://{trimmed}");
    }
    let encoded = urlencoding::encode(trimmed).into_owned();
    if settings.search_engine_url.contains("%s") {
        settings.search_engine_url.replace("%s", &encoded)
    } else {
        format!(
            "{}?q={}",
            settings.search_engine_url.trim_end_matches('/'),
            encoded
        )
    }
}

fn parse_settings_query(
    url: &str,
) -> (
    Option<String>,
    Option<String>,
    Option<ThemeName>,
    Option<String>,
    Option<bool>,
    Option<StartupBehavior>,
    Option<bool>,
    Option<String>,
    Option<f32>,
    Option<bool>,
) {
    let Some(qs) = url.splitn(2, '?').nth(1) else {
        return (None, None, None, None, None, None, None, None, None, None);
    };
    let mut search = None;
    let mut home = None;
    let mut theme = None;
    let mut downloads_dir = None;
    let mut show_toolbar_hints = None;
    let mut show_bookmarks_bar = None;
    let mut show_status_bar = None;
    let mut startup_behavior = None;
    let mut accent_color = None;
    let mut default_zoom = None;
    for pair in qs.split('&') {
        let mut it = pair.splitn(2, '=');
        let key = it.next().unwrap_or("");
        let val = it.next().unwrap_or("");
        if let Ok(decoded) = urlencoding::decode(val) {
            match key {
                "search_engine_url" => search = Some(decoded.into_owned()),
                "homepage" => home = Some(decoded.into_owned()),
                "theme" => {
                    theme = match decoded.as_ref() {
                        "dark" => Some(ThemeName::Dark),
                        "light" => Some(ThemeName::Light),
                        "system" => Some(ThemeName::System),
                        _ => None,
                    };
                }
                "downloads_dir" => {
                    let dir = decoded.into_owned();
                    if dir.trim().is_empty() {
                        downloads_dir = Some(String::new());
                    } else {
                        downloads_dir = Some(dir);
                    }
                }
                "show_toolbar_hints" => {
                    show_toolbar_hints = Some(decoded.as_ref() == "true");
                }
                "show_bookmarks_bar" => {
                    show_bookmarks_bar = Some(decoded.as_ref() == "true");
                }
                "show_status_bar" => {
                    show_status_bar = Some(decoded.as_ref() == "true");
                }
                "startup_behavior" => {
                    startup_behavior = match decoded.as_ref() {
                        "new-tab-page" => Some(StartupBehavior::NewTabPage),
                        "homepage" => Some(StartupBehavior::Homepage),
                        "restore-session" => Some(StartupBehavior::RestoreSession),
                        _ => None,
                    };
                }
                "accent_color" => {
                    accent_color = Some(decoded.into_owned());
                }
                "default_zoom" => {
                    if let Ok(z) = decoded.parse::<f32>() {
                        default_zoom = Some(z.clamp(0.5, 3.0));
                    }
                }
                _ => {}
            }
        }
    }
    (
        search,
        home,
        theme,
        downloads_dir,
        show_toolbar_hints,
        startup_behavior,
        show_bookmarks_bar,
        accent_color,
        default_zoom,
        show_status_bar,
    )
}

/// Choose the startup URL and, if it is a local `about:` page, its HTML
/// based on the configured startup behavior.
fn choose_startup_page(
    settings: &Settings,
    history: &[HistoryEntry],
    user_data: &incognidium_chrome::UserData,
) -> (String, Option<String>) {
    let url = match settings.startup_behavior {
        StartupBehavior::Homepage => settings.homepage.clone(),
        StartupBehavior::RestoreSession => history
            .iter()
            .rev()
            .find(|h| !h.url.starts_with("about:"))
            .map(|h| h.url.clone())
            .unwrap_or_else(|| "about:home".to_string()),
        _ => "about:home".to_string(),
    };
    let html = build_local_page(&url, user_data, None);
    (url, html)
}

fn record_history_entry(history: &mut Vec<HistoryEntry>, url: &str, title: &str) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if history.last().map(|e| e.url.as_str()) == Some(url) {
        return;
    }
    let title = if title.trim().is_empty() { url } else { title };
    if history.len() > 5000 {
        history.remove(0);
    }
    history.push(HistoryEntry {
        url: url.to_string(),
        title: title.to_string(),
        visited_at: now,
    });
}

#[derive(Clone, Debug)]
struct AddressSuggestion {
    title: String,
    url: String,
}

struct App {
    // Current page
    html_content: String,
    current_url: String,

    // Navigation history
    history: Vec<String>,
    history_pos: usize, // index into history, points to current page

    // Address bar state
    address_text: String,
    address_focused: bool,
    cursor_pos: usize,

    // Window
    window: Option<Rc<Window>>,
    surface: Option<softbuffer::Surface<Rc<Window>, Rc<Window>>>,

    // Scroll
    scroll_y: f32,
    max_scroll_y: f32,

    // Focused form control
    focused_input: Option<incognidium_dom::NodeId>,
    input_cursor: usize,

    // JS engine
    js_vm: murkiu_vm::Vm,

    // Mouse
    last_cursor: Option<(f64, f64)>,

    // Address bar selection state
    address_all_selected: bool,
    address_select_start: usize,
    address_select_end: usize,

    // Address-bar multi-click tracking (double-click selects word, triple-click selects all)
    last_address_click_time: Instant,
    last_address_click_pos: (f32, f32),
    address_click_count: u32,

    // Toolbar interaction
    toolbar_button_press: Option<(ToolbarButton, Instant)>,
    button_hint: Option<String>,
    button_hint_until: Option<Instant>,
    address_copy_hint_until: Option<Instant>,

    // Mouse state
    mouse_down: bool,
    mouse_press_pos: (f32, f32),

    // Page text selection
    selection: TextSelection,

    // Downloads
    downloads: DownloadManager,

    // Cached page images
    image_cache: std::collections::HashMap<String, ImageData>,

    // Cached flat boxes for click detection (links)
    flat_boxes: Vec<incognidium_layout::FlatBox>,

    // External CSS fetched from <link rel="stylesheet"> tags
    external_css: String,

    // Layout cache — avoids re-parsing on every scroll
    cached_layout: Option<CachedLayout>,
    layout_dirty: bool,
    last_layout_width: u32,

    // DevTools MCP bridge (None when not in --mcp mode)
    devtools: Option<Arc<DevToolsBridge>>,

    // User-configurable browser settings
    settings: Settings,

    // Current chrome theme derived from settings
    theme: Theme,

    // OS-level light/dark preference. true = light, false = dark. Used when
    // the user selects ThemeName::System.
    system_theme_light: bool,

    // Async initial page load. The window is created immediately with a
    // placeholder page; a background thread performs the (possibly slow,
    // challenge-solving) fetch and stashes the result here for the event loop.
    pending_initial_load: Arc<Mutex<Option<Result<(String, String), String>>>>,

    // Async navigation load. Once a remote navigation is initiated the network
    // work happens on a background thread so the chrome stays responsive.
    pending_navigation: Arc<Mutex<Option<(u64, Result<(String, String), String>)>>>,
    navigation_generation: u64,
    event_loop_proxy: Option<EventLoopProxy<()>>,

    // Async image loading
    pending_images: Arc<Mutex<Vec<(String, ImageData)>>>,
    images_loading: Arc<AtomicBool>,
    images_cancel: Arc<AtomicBool>,

    // DOM document modified by JavaScript execution
    js_modified_doc: Option<incognidium_dom::Document>,

    // Screenshot requested via F12; saved during next render
    pending_screenshot: Option<String>,

    // URL preview shown when hovering a link
    hover_url: Option<String>,

    // Status message shown during navigation / loading
    status_message: Option<String>,

    // System clipboard for copy/paste in the address bar
    clipboard: Option<Clipboard>,

    // Current keyboard modifiers (Ctrl, Alt, etc.)
    modifiers: ModifiersState,

    // User bookmarks
    bookmarks: Vec<Bookmark>,

    // Persistent browser history
    history_entries: Vec<HistoryEntry>,

    // Cached recent-history items shown in the History menu dropdown
    history_menu_items: Vec<MenuItem<'static>>,

    // Cached recent-bookmark items shown in the Bookmarks menu dropdown
    bookmark_menu_items: Vec<MenuItem<'static>>,

    // Cached recent-download items shown in the Tools menu dropdown
    download_menu_items: Vec<MenuItem<'static>>,

    // Open submenu path within the active menu-bar dropdown, empty when only
    // the top-level dropdown is open. Each usize is an item index at that level.
    menu_open_path: Vec<usize>,

    // Recently closed page URLs for Reopen Closed Tab (max 10)
    closed_tabs: Vec<String>,
    // Set to true by callers that reuse navigate() for an in-place refresh.
    skip_record_closed_tab: bool,

    // Active menu-bar dropdown (index of top-level menu)
    menu_active: Option<usize>,
    menu_item_hover: Option<usize>,

    // Fullscreen state
    is_fullscreen: bool,

    // Animation frame counter for toolbar spinners
    frame_count: u32,
    zoom_factor: f32,
    zoom_flash: Option<(f32, Instant)>,

    // Find-in-page state
    find_bar_visible: bool,
    find_query: String,
    find_matches: Vec<(f32, f32, f32, f32)>,
    find_current: usize,
    find_cursor_pos: usize,
    find_all_selected: bool,
    find_select_start: usize,
    find_select_end: usize,
    find_case_sensitive: bool,
    find_close_rect: Option<(f32, f32, f32, f32)>,
    find_clear_rect: Option<(f32, f32, f32, f32)>,
    find_cursor_blink_start: Instant,
    find_cursor_blink_phase: bool,
    address_suggestions: Vec<AddressSuggestion>,
    address_suggestion_index: Option<usize>,
    last_window_geometry_save: Option<Instant>,
    // Track the last close attempt to confirm exit while downloads are active.
    last_close_attempt: Option<Instant>,

    // In-app console / log overlay
    console_visible: bool,
    console_lines: Vec<String>,
    console_scroll: f32,
    console_copy_button_rect: Option<(f32, f32, f32, f32)>,
    console_focused: bool,
    console_clear_button_rect: Option<(f32, f32, f32, f32)>,

    // Right-click context menu
    context_menu: Option<ContextMenu>,

    // Bookmarks bar transient hit rectangles for click handling.
    bookmark_hit_rects: Vec<(String, f32, f32, f32, f32)>,
    bookmark_overflow_menu: Option<BookmarkOverflowMenu>,
    bookmark_folder_menu: Option<BookmarkFolderMenu>,

    // Pending confirmation URL for bookmark deletion from the context menu.
    bookmark_delete_confirm_url: Option<String>,
}

/// A right-click context menu shown over the page or address bar.
#[derive(Clone, Copy, PartialEq)]
enum ContextMenuItem {
    Item(&'static str),
    Separator,
}

#[derive(Clone, PartialEq)]
struct ContextMenu {
    x: f32,
    y: f32,
    items: Vec<ContextMenuItem>,
    hover: Option<usize>,
    link_href: Option<String>,
    link_node_id: Option<incognidium_dom::NodeId>,
    link_text: Option<String>,
    image_src: Option<String>,
    /// True when this menu belongs to the address bar rather than the page.
    address_bar: bool,
    /// URL of the bookmark under the cursor for bookmark-bar context menus.
    bookmark_url: Option<String>,
    /// Folder name for folder pills on the bookmark bar.
    bookmark_folder: Option<String>,
}

/// Dropdown menu shown when the bookmarks bar overflows.
struct BookmarkOverflowMenu {
    items: Vec<(String, String)>, // (display title, url)
    hover: Option<usize>,
}

/// Dropdown menu shown when a folder pill on the bookmarks bar is clicked.
struct BookmarkFolderMenu {
    folder: String,
    items: Vec<(String, String)>, // (display title, url)
    hover: Option<usize>,
    pill_x: f32,
    pill_y: f32,
    pill_w: f32,
}

struct CachedLayout {
    doc: incognidium_dom::Document,
    styles: incognidium_style::StyleMap,
    layout_root: Box<incognidium_layout::LayoutBox>,
}

impl App {
    fn user_data(&self) -> incognidium_chrome::UserData {
        incognidium_chrome::UserData {
            settings: self.settings.clone(),
            bookmarks: self.bookmarks.clone(),
            history: self.history_entries.clone(),
            closed_tabs: self.closed_tabs.clone(),
        }
    }

    fn bookmarks_bar_visible(&self) -> bool {
        self.settings.show_bookmarks_bar
    }

    fn bookmarks_bar_height(&self) -> u32 {
        if self.bookmarks_bar_visible() {
            BOOKMARKS_BAR_HEIGHT
        } else {
            0
        }
    }

    fn status_bar_height(&self) -> u32 {
        if self.settings.show_status_bar {
            STATUS_BAR_HEIGHT
        } else {
            0
        }
    }

    fn chrome_height(&self) -> u32 {
        MENU_BAR_HEIGHT + TOOLBAR_HEIGHT + self.bookmarks_bar_height() + self.status_bar_height()
    }

    fn content_top_height(&self) -> u32 {
        MENU_BAR_HEIGHT + TOOLBAR_HEIGHT + self.bookmarks_bar_height()
    }

    fn new(
        initial_url: String,
        initial_html: String,
        settings: Settings,
        pending_initial_load: Arc<Mutex<Option<Result<(String, String), String>>>>,
    ) -> Self {
        let system_theme_light = true;
        let theme = Theme::from_name(settings.theme, system_theme_light)
            .with_accent_color(settings.accent_color.as_deref());
        let default_zoom = settings.default_zoom;
        let mut app = App {
            html_content: initial_html,
            current_url: initial_url.clone(),
            history: vec![initial_url.clone()],
            history_pos: 0,
            address_text: initial_url,
            address_focused: false,
            cursor_pos: 0,
            window: None,
            surface: None,
            scroll_y: 0.0,
            max_scroll_y: 0.0,
            focused_input: None,
            input_cursor: 0,
            last_cursor: None,
            js_vm: murkiu_vm::Vm::new(),
            theme,
            system_theme_light,
            settings,
            image_cache: std::collections::HashMap::new(),
            flat_boxes: Vec::new(),
            address_all_selected: false,
            address_select_start: 0,
            address_select_end: 0,
            last_address_click_time: Instant::now(),
            last_address_click_pos: (0.0, 0.0),
            address_click_count: 0,
            toolbar_button_press: None,
            button_hint: None,
            button_hint_until: None,
            address_copy_hint_until: None,
            mouse_down: false,
            mouse_press_pos: (0.0, 0.0),
            selection: TextSelection::new(),
            downloads: DownloadManager::load(),
            external_css: String::new(),
            cached_layout: None,
            layout_dirty: true,
            last_layout_width: 0,
            devtools: None,
            pending_initial_load,
            pending_navigation: Arc::new(Mutex::new(None)),
            navigation_generation: 0,
            event_loop_proxy: None,

            pending_images: Arc::new(Mutex::new(Vec::new())),
            images_loading: Arc::new(AtomicBool::new(false)),
            images_cancel: Arc::new(AtomicBool::new(false)),
            js_modified_doc: None,
            pending_screenshot: None,
            hover_url: None,
            status_message: None,
            modifiers: ModifiersState::empty(),
            bookmarks: load_bookmarks(),
            history_entries: load_history(),
            history_menu_items: Vec::new(),
            bookmark_menu_items: Vec::new(),
            download_menu_items: Vec::new(),
            closed_tabs: Vec::new(),
            skip_record_closed_tab: false,
            menu_active: None,
            menu_item_hover: None,
            menu_open_path: Vec::new(),
            is_fullscreen: false,
            frame_count: 0,
            zoom_factor: default_zoom,
            zoom_flash: None,
            find_bar_visible: false,
            find_query: String::new(),
            find_matches: Vec::new(),
            find_current: 0,
            find_cursor_pos: 0,
            find_all_selected: false,
            find_select_start: 0,
            find_select_end: 0,
            find_case_sensitive: false,
            find_close_rect: None,
            find_clear_rect: None,
            find_cursor_blink_start: Instant::now(),
            find_cursor_blink_phase: true,
            address_suggestions: Vec::new(),
            address_suggestion_index: None,
            last_window_geometry_save: None,
            last_close_attempt: None,
            clipboard: Clipboard::new().ok(),
            console_visible: true,
            console_lines: Vec::new(),
            console_scroll: 0.0,
            console_copy_button_rect: None,
            console_focused: false,
            console_clear_button_rect: None,
            context_menu: None,
            bookmark_hit_rects: Vec::new(),
            bookmark_overflow_menu: None,
            bookmark_folder_menu: None,
            bookmark_delete_confirm_url: None,
        };
        app.refresh_history_menu_items();
        app.refresh_bookmark_menu_items();
        app.refresh_download_menu_items();
        app
    }

    fn console_metrics(&self) -> (f32, f32, usize, f32) {
        let scale = self
            .window
            .as_ref()
            .map(|w| w.scale_factor() as f32)
            .unwrap_or(1.0)
            * self.zoom_factor;
        let size = self
            .window
            .as_ref()
            .map(|w| w.inner_size())
            .unwrap_or_else(|| winit::dpi::PhysicalSize::new(DEFAULT_WIDTH, DEFAULT_HEIGHT));
        let pad = 12.0 * scale;
        let line_h = 18.0 * scale;
        let header_h = 28.0 * scale;
        let overlay_h = (240.0 * scale)
            .min(size.height as f32 - self.chrome_height() as f32 * scale - pad * 2.0)
            .max(80.0);
        let content_h = overlay_h - header_h;
        let visible_lines = (content_h / line_h).floor() as usize;
        let max_scroll = (self.console_lines.len().saturating_sub(visible_lines)) as f32 * line_h;
        (line_h, content_h, visible_lines, max_scroll.max(0.0))
    }

    fn clamp_console_scroll(&mut self) {
        let (_, _, _, max_scroll) = self.console_metrics();
        self.console_scroll = self.console_scroll.clamp(0.0, max_scroll);
    }

    fn log_console(&mut self, line: String) {
        self.console_lines.push(line);
        if self.console_lines.len() > 500 {
            self.console_lines.remove(0);
        }
        let (_, _, _, max_scroll) = self.console_metrics();
        self.console_scroll = max_scroll;
        self.clamp_console_scroll();
        // Ensure the in-app console is visible for any log line so users don't
        // miss critical output while troubleshooting.
        if !self.console_visible {
            self.console_visible = true;
        }
        self.request_redraw();
    }

    fn copy_console_to_clipboard(&mut self) {
        let text = self.console_lines.join("\n");
        if let Some(cb) = self.clipboard.as_mut() {
            if let Err(e) = cb.set_text(text) {
                self.button_hint = Some(format!("Copy failed: {e}"));
            } else {
                self.button_hint = Some(format!("Copied {} log lines", self.console_lines.len()));
            }
        } else {
            self.button_hint = Some("Clipboard unavailable".to_string());
        }
        self.request_redraw();
    }

    fn navigate(&mut self, url_input: &str) {
        self.bookmark_delete_confirm_url = None;
        let url_str = url_input.to_string();
        // Remember the current page as a recently closed tab before leaving it,
        // unless the caller is reusing navigate() for an in-place refresh.
        if !self.skip_record_closed_tab {
            self.record_closed_tab();
        }
        self.skip_record_closed_tab = false;
        log::info!("Navigating to {}", url_str);
        self.status_message = Some(format!("Loading {}...", url_str));
        self.request_redraw();

        // Handle page source view (uses current html_content)
        if url_str == "about:source" {
            let html = incognidium_chrome::build_source_page(&self.html_content);
            self.show_local_page_source(&html);
            return;
        }

        // Handle home-page search submissions before any other navigation.
        if url_str.starts_with("about:home/search") {
            if let Some(qs) = url_str.splitn(2, '?').nth(1) {
                for pair in qs.split('&') {
                    let mut it = pair.splitn(2, '=');
                    if it.next() == Some("q") {
                        if let Ok(decoded) = urlencoding::decode(it.next().unwrap_or("")) {
                            let query = decoded.into_owned();
                            let resolved = resolve_search_or_url(&self.settings, &query);
                            self.navigate(&resolved);
                            return;
                        }
                    }
                }
            }
            self.navigate("about:home");
            return;
        }
        // Handle quick-action "add bookmark" before any other navigation.
        if url_str == "about:add-bookmark" {
            self.add_bookmark();
            self.button_hint = Some("Bookmarked".to_string());
            self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
            self.navigate("about:bookmarks");
            return;
        }
        // Handle settings form submissions before any other navigation.
        if url_str.starts_with("about:settings/set") {
            let (
                new_search,
                new_home,
                new_theme,
                new_downloads_dir,
                new_show_hints,
                new_startup_behavior,
                new_show_bookmarks_bar,
                new_accent_color,
                new_default_zoom,
                new_show_status_bar,
            ) = parse_settings_query(&url_str);
            let mut changed = false;
            if let Some(ref search) = new_search {
                self.settings.search_engine_url = search.clone();
                changed = true;
            }
            if let Some(ref home) = new_home {
                self.settings.homepage = home.clone();
                changed = true;
            }
            if let Some(t) = new_theme {
                self.settings.theme = t;
                changed = true;
            }
            if let Some(ref dir) = new_downloads_dir {
                self.settings.downloads_dir = if dir.trim().is_empty() {
                    None
                } else {
                    Some(dir.clone())
                };
                changed = true;
            }
            if let Some(v) = new_show_hints {
                self.settings.show_toolbar_hints = v;
                changed = true;
            }
            if let Some(v) = new_show_bookmarks_bar {
                self.settings.show_bookmarks_bar = v;
                changed = true;
            }
            if let Some(v) = new_show_status_bar {
                self.settings.show_status_bar = v;
                changed = true;
            }
            if let Some(sb) = new_startup_behavior {
                self.settings.startup_behavior = sb;
                changed = true;
            }
            if let Some(z) = new_default_zoom {
                self.settings.default_zoom = z;
                changed = true;
            }
            if changed {
                self.zoom_factor = self.settings.default_zoom;
                self.zoom_flash = Some((self.zoom_factor, Instant::now()));
            }
            if let Some(ref accent) = new_accent_color {
                let trimmed = accent.trim();
                let base_accent = incognidium_chrome::Theme::from_name(
                    self.settings.theme,
                    self.system_theme_light,
                )
                .accent;
                let base_hex = format!(
                    "#{:02x}{:02x}{:02x}",
                    base_accent.0, base_accent.1, base_accent.2
                );
                let new_value = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(&base_hex) {
                    None
                } else {
                    Some(accent.clone())
                };
                if self.settings.accent_color != new_value {
                    self.settings.accent_color = new_value;
                    changed = true;
                }
            }
            if changed {
                self.apply_theme();
                if let Err(e) = save_settings(&self.settings) {
                    log::warn!("Failed to save settings: {e}");
                } else {
                    log::info!("Settings saved");
                }
            }
            self.navigate("about:settings?saved=1");
            return;
        }
        // Handle explicit settings reset from the settings page button.
        if url_str == "about:settings/reset" {
            self.reset_settings();
            return;
        }

        let is_local_page = build_local_page(&url_str, &self.user_data(), Some(&self.html_content))
            .is_some()
            || url_str == "about:downloads"
            || url_str.starts_with("about:downloads?")
            || url_str == "about:shortcuts"
            || url_str == "about:add-bookmark"
            || url_str == "about:clear-data"
            || url_str.starts_with("about:clear-data?");
        if is_local_page {
            if self.history_pos + 1 < self.history.len() {
                self.history.truncate(self.history_pos + 1);
            }
            self.history.push(url_str.clone());
            self.history_pos = self.history.len() - 1;
            self.show_local_page(&url_str);
            return;
        }

        // Update the address bar and current URL immediately so the user sees
        // the target location while the network request is in flight. History is
        // also updated now; if the server redirects we will replace the final
        // URL at the end of the load.
        self.current_url = url_str.clone();
        self.address_text = url_str.clone();
        self.cursor_pos = self.address_text.len();
        self.scroll_y = 0.0;
        self.update_window_title();
        if self.history_pos + 1 < self.history.len() {
            self.history.truncate(self.history_pos + 1);
        }
        self.history.push(url_str.clone());
        self.history_pos = self.history.len() - 1;
        self.request_redraw();
        // Force an immediate chrome redraw so the address bar and window title
        // show the new URL before the slow network fetch completes.
        self.render();

        // Offload the actual network fetch to a background thread so the chrome
        // UI keeps repainting and the address bar update is visible immediately.
        self.navigation_generation += 1;
        let generation = self.navigation_generation;
        let pending = self.pending_navigation.clone();
        let proxy = self.event_loop_proxy.clone();
        let request_url = url_str.clone();
        std::thread::spawn(move || {
            let result = (|| {
                let mut resp = incognidium_shell::fetch_solving_challenges_engine(&request_url)?;
                // Follow a single <meta http-equiv="refresh"> redirect if the
                // initial response is a redirector page.
                if let Some(target) = incognidium_shell::meta_refresh_target(&resp.body, &resp.url)
                {
                    eprintln!("Following meta refresh to {target}...");
                    if let Ok(redirect_resp) = fetch_url(&target) {
                        resp = redirect_resp;
                    } else {
                        eprintln!("Failed to follow meta refresh {target}");
                    }
                }
                Ok((resp.url, resp.body))
            })();
            *pending.lock().unwrap() = Some((generation, result));
            if let Some(p) = proxy {
                let _ = p.send_event(());
            }
        });
    }

    /// Apply a page that was already fetched (e.g. the initial load performed
    /// on a background thread). This mirrors the post-fetch half of `navigate`
    /// so the result is indistinguishable from a synchronous load.
    fn apply_loaded_page(&mut self, url: String, body: String) {
        log::info!("Loaded {}", url);
        self.html_content = body;
        self.current_url = url.clone();
        self.address_text = url.clone();
        self.cursor_pos = self.address_text.len();
        self.scroll_y = 0.0;
        self.update_window_title();

        // Replace the placeholder entry in history with the resolved URL.
        if self.history_pos + 1 < self.history.len() {
            self.history.truncate(self.history_pos + 1);
        }
        if let Some(last) = self.history.last_mut() {
            *last = url.clone();
        } else {
            self.history.push(url.clone());
        }
        self.history_pos = self.history.len() - 1;
        self.record_current_history();

        self.js_modified_doc = None;
        self.cached_layout = None;
        self.external_css.clear();
        let body_for_css = self.html_content.clone();
        self.fetch_external_css(&url, &body_for_css);
        self.execute_scripts();
        self.layout_dirty = true;
        self.status_message = None;

        self.image_cache.clear();
        self.render();
        let css_for_images = self.external_css.clone();
        let body_for_images = self.html_content.clone();
        self.fetch_page_images_async(&url, &body_for_images, &css_for_images);
        self.request_redraw();
    }

    /// Pick up the background initial-page fetch once it completes.
    fn drain_pending_initial_load(&mut self) -> bool {
        let result = {
            let mut slot = self.pending_initial_load.lock().unwrap();
            match slot.take() {
                Some(r) => r,
                None => return false,
            }
        };
        match result {
            Ok((url, body)) => self.apply_loaded_page(url, body),
            Err(e) => {
                self.html_content =
                    build_error_page(&self.current_url, &e, &self.settings.homepage, &self.theme);
                self.current_url = "about:blank".to_string();
                self.address_text = self.current_url.clone();
                self.cursor_pos = self.address_text.len();
                self.status_message = None;
                self.layout_dirty = true;
                self.request_redraw();
            }
        }
        true
    }

    /// Pick up a background navigation fetch once it completes.
    fn drain_pending_navigation(&mut self) -> bool {
        let (gen, result) = {
            let mut slot = self.pending_navigation.lock().unwrap();
            match slot.take() {
                Some(r) => r,
                None => return false,
            }
        };
        // If the user navigated again while this fetch was in flight, the result
        // is stale and must be discarded.
        if gen != self.navigation_generation {
            return false;
        }
        self.status_message = None;
        match result {
            Ok((final_url, body)) => {
                self.html_content = body;
                self.current_url = final_url.clone();
                self.address_text = final_url.clone();
                self.cursor_pos = self.address_text.len();
                self.update_window_title();
                if let Some(last) = self.history.last_mut() {
                    *last = final_url.clone();
                }
                self.record_current_history();
                self.js_modified_doc = None;
                self.cached_layout = None;
                self.external_css.clear();
                let css_url = self.current_url.clone();
                let body_for_css = self.html_content.clone();
                self.fetch_external_css(&css_url, &body_for_css);
                self.execute_scripts();
                self.layout_dirty = true;
                self.image_cache.clear();
                self.render();
                let css_for_images = self.external_css.clone();
                let img_url = self.current_url.clone();
                let img_body = self.html_content.clone();
                self.fetch_page_images_async(&img_url, &img_body, &css_for_images);
                log::info!("Loaded {}", final_url);
            }
            Err(e) => {
                log::warn!("Failed to load {}: {}", self.current_url, e);
                self.log_network("GET", &self.current_url, None, "", 0, Some(&e));
                self.html_content =
                    build_error_page(&self.current_url, &e, &self.settings.homepage, &self.theme);
                self.js_modified_doc = None;
                self.cached_layout = None;
                self.layout_dirty = true;
                self.request_redraw();
            }
        }
        true
    }

    fn go_back(&mut self) {
        if self.history_pos > 0 {
            self.history_pos -= 1;
            let url = self.history[self.history_pos].clone();
            self.load_from_history(&url);
        }
    }

    fn go_forward(&mut self) {
        if self.history_pos + 1 < self.history.len() {
            self.history_pos += 1;
            let url = self.history[self.history_pos].clone();
            self.load_from_history(&url);
        }
    }

    fn load_from_history(&mut self, url: &str) {
        if self.show_local_page(url) {
            return;
        }
        match incognidium_shell::fetch_solving_challenges_engine(url) {
            Ok(mut resp) => {
                if let Some(target) = incognidium_shell::meta_refresh_target(&resp.body, &resp.url)
                {
                    eprintln!("Following meta refresh to {target}...");
                    if let Ok(redirect_resp) = fetch_url(&target) {
                        resp = redirect_resp;
                    } else {
                        eprintln!("Failed to follow meta refresh {target}");
                    }
                }

                self.html_content = resp.body.clone();
                self.current_url = resp.url.clone();
                self.address_text = resp.url.clone();
                self.cursor_pos = self.address_text.len();
                self.scroll_y = 0.0;
                self.update_window_title();
                self.js_modified_doc = None;
                self.cached_layout = None;
                self.fetch_external_css(&resp.url, &resp.body);
                self.execute_scripts();
                self.layout_dirty = true;
                self.status_message = None;

                // Render text immediately, fetch images in background
                self.image_cache.clear();
                self.render();
                let css_for_images = self.external_css.clone();
                self.fetch_page_images_async(&resp.url, &resp.body, &css_for_images);
            }
            Err(e) => {
                self.html_content = build_error_page(url, &e, &self.settings.homepage, &self.theme);
                self.image_cache.clear();
                self.external_css.clear();
                self.js_modified_doc = None;
                self.layout_dirty = true;
            }
        }
        self.status_message = None;
        self.request_redraw();
    }

    fn fetch_page_images_async(&mut self, base_url: &str, html: &str, css_text: &str) {
        let doc = parse_html(html);
        let mut urls: Vec<(String, String)> = Vec::new(); // (src, resolved_url)
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        const MAX_IMAGES: usize = 50;

        for node in &doc.nodes {
            if urls.len() >= MAX_IMAGES {
                break;
            }
            if let incognidium_dom::NodeData::Element(ref el) = node.data {
                if el.tag_name == "img" {
                    if let Some(src) = el.get_attr("src") {
                        if src.starts_with("data:") || incognidium_shell::is_inline_svg_url(&src) {
                            continue;
                        }
                        if let Ok(resolved) = resolve_url(base_url, src) {
                            if seen.insert(resolved.clone()) {
                                urls.push((src.to_string(), resolved));
                            }
                        }
                    }
                }
                // Inline style background-image URLs
                if let Some(style) = el.get_attr("style") {
                    for (_, url) in extract_css_image_urls(style) {
                        if url.starts_with("data:") {
                            continue;
                        }
                        if let Ok(resolved) = resolve_url(base_url, &url) {
                            if seen.insert(resolved.clone()) {
                                urls.push((url, resolved));
                            }
                        }
                    }
                }
            }
        }

        // Background images referenced in external CSS
        for (_, url) in extract_css_image_urls(css_text) {
            if url.starts_with("data:") {
                continue;
            }
            if urls.len() >= MAX_IMAGES {
                break;
            }
            if let Ok(resolved) = resolve_url(base_url, &url) {
                if seen.insert(resolved.clone()) {
                    urls.push((url, resolved));
                }
            }
        }

        if urls.is_empty() {
            return;
        }

        let pending = self.pending_images.clone();
        let loading = self.images_loading.clone();
        let cancel = self.images_cancel.clone();
        let referer = base_url.to_string();
        loading.store(true, Ordering::SeqCst);

        // Clear pending buffer
        pending.lock().unwrap().clear();

        std::thread::spawn(move || {
            // Limit concurrent subresource fetches to avoid triggering CDN
            // rate-limiters. A small gap between chunks is polite without
            // materially slowing most pages.
            for (i, chunk) in urls.chunks(4).enumerate() {
                if cancel.load(Ordering::SeqCst) {
                    break;
                }
                if i > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                let chunk: Vec<_> = chunk.to_vec();
                let handles: Vec<_> = chunk
                    .into_iter()
                    .map(|(src, resolved)| {
                        let referer = referer.clone();
                        std::thread::spawn(move || {
                            match fetch_bytes_with_referer(&resolved, Some(&referer)) {
                                Ok(bytes) => {
                                    if let Some(img) = decode_and_downscale_image(&bytes) {
                                        return Some((src, img));
                                    }
                                }
                                Err(e) => {
                                    log::warn!("Failed to fetch image {src}: {e}");
                                }
                            }
                            None
                        })
                    })
                    .collect();

                for handle in handles {
                    if let Ok(Some((src, data))) = handle.join() {
                        pending.lock().unwrap().push((src, data));
                    }
                }
            }
            loading.store(false, Ordering::SeqCst);
        });
    }

    /// Drain any images that arrived from the background fetch thread.
    /// Returns true if new images were added.
    fn drain_pending_images(&mut self) -> bool {
        let mut pending = self.pending_images.lock().unwrap();
        if pending.is_empty() {
            return false;
        }
        for (src, data) in pending.drain(..) {
            self.image_cache.insert(src, data);
        }
        self.layout_dirty = true;
        true
    }

    fn fetch_external_css(&mut self, base_url: &str, html: &str) {
        self.external_css.clear();
        let doc = parse_html(html);
        let mut fetched = 0usize;
        const MAX_STYLESHEETS: usize = 20;
        // Each entry carries the link's `media` attribute (if any) so fetched
        // rules can be wrapped in a matching @media gate. @import rules inside
        // a gated sheet inherit that gate.
        let mut to_fetch: Vec<(String, Option<String>)> = Vec::new();

        // Collect <link> stylesheets
        for node in &doc.nodes {
            if fetched >= MAX_STYLESHEETS {
                break;
            }
            if let incognidium_dom::NodeData::Element(ref el) = node.data {
                if el.tag_name == "link" {
                    let rel = el.get_attr("rel").unwrap_or_default().to_ascii_lowercase();
                    let as_attr = el.get_attr("as").unwrap_or_default().to_ascii_lowercase();
                    let is_stylesheet = rel
                        .split_whitespace()
                        .any(|t| t.eq_ignore_ascii_case("stylesheet"))
                        || (rel
                            .split_whitespace()
                            .any(|t| t.eq_ignore_ascii_case("preload"))
                            && as_attr.eq_ignore_ascii_case("style"));
                    if is_stylesheet {
                        // A link's `media` attribute gates when its rules apply.
                        // print-only sheets are skipped unless an onload handler
                        // flips the media to "all" (common perf pattern:
                        // <link rel="stylesheet" ... media="print" onload="this.media='all'">).
                        let gate = el
                            .get_attr("media")
                            .map(|m| m.trim())
                            .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("all"))
                            .map(|m| m.to_string());
                        if gate.as_deref() == Some("print") {
                            let flips_to_all = el
                                .get_attr("onload")
                                .map(|onload| {
                                    let lower = onload.to_lowercase();
                                    lower.contains("this.media")
                                        && (lower.contains("'all'") || lower.contains("\"all\""))
                                })
                                .unwrap_or(false);
                            if !flips_to_all {
                                continue;
                            }
                        }
                        if let Some(href) = el.get_attr("href") {
                            if let Ok(resolved) = resolve_url(base_url, href) {
                                to_fetch.push((resolved, gate.filter(|g| g != "print")));
                            }
                        }
                    }
                }
            }
        }

        // Fetch stylesheets and follow @import rules
        let mut fetched_urls: std::collections::HashSet<String> = std::collections::HashSet::new();
        while let Some((url, gate)) = to_fetch.pop() {
            if fetched >= MAX_STYLESHEETS {
                break;
            }
            if fetched_urls.contains(&url) {
                continue;
            }
            fetched_urls.insert(url.clone());

            match fetch_url_fast(&url) {
                Ok(resp) => {
                    if resp.status < 200 || resp.status >= 300 {
                        log::warn!(
                            "Skipping stylesheet {}: HTTP {} ({} bytes)",
                            url,
                            resp.status,
                            resp.body.len()
                        );
                        continue;
                    }
                    // Follow @import rules (conditional imports are wrapped in
                    // their @media gate) instead of a line-based scan, which
                    // loses media conditions.
                    let mut with_imports = String::new();
                    let mut seen_imports = std::collections::HashSet::new();
                    let mut resolve_and_fetch =
                        |base: &str, href: &str| -> Option<(String, String)> {
                            let resolved = resolve_url(base, href).ok()?;
                            let resp = fetch_url_fast(&resolved).ok()?;
                            if resp.status < 200 || resp.status >= 300 {
                                return None;
                            }
                            Some((resolved, resp.body))
                        };
                    incognidium_shell::append_stylesheet_with_imports(
                        &mut with_imports,
                        &resp.body,
                        &url,
                        &mut resolve_and_fetch,
                        &mut seen_imports,
                        0,
                    );
                    // Wrap gated rules in their @media gate so the stylesheet
                    // parser evaluates it exactly like an @media rule.
                    match gate.as_deref() {
                        Some(m) => {
                            self.external_css.push_str(&format!("@media {} {{\n", m));
                            self.external_css.push_str(&with_imports);
                            self.external_css.push_str("\n}\n");
                        }
                        None => {
                            self.external_css.push_str(&with_imports);
                        }
                    }
                    fetched += 1;
                }
                Err(e) => {
                    log::warn!("Failed to fetch stylesheet: {e}");
                }
            }
        }
    }

    fn reload(&mut self) {
        let url = self.current_url.clone();
        if self.show_local_page(&url) {
            return;
        }
        // Reload refreshes the current page; do not treat it as closing a tab.
        self.skip_record_closed_tab = true;
        self.navigate(&url);
    }

    fn hard_reload(&mut self) {
        let url = self.current_url.clone();
        if self.show_local_page(&url) {
            return;
        }
        // Hard reload bypasses in-memory image and CSS caches before refetching.
        self.image_cache.clear();
        self.external_css.clear();
        self.cached_layout = None;
        self.skip_record_closed_tab = true;
        self.navigate(&url);
    }

    /// Show a built-in `about:` page without touching the network stack.
    /// Returns false when the URL is not a known local page.
    fn show_local_page_source(&mut self, html: &str) {
        self.html_content = html.to_string();
        self.current_url = "about:source".to_string();
        self.address_text = "about:source".to_string();
        self.cursor_pos = self.address_text.len();
        self.scroll_y = 0.0;
        self.image_cache.clear();
        self.external_css.clear();
        self.js_modified_doc = None;
        self.cached_layout = None;
        self.layout_dirty = true;
        self.update_window_title();
        self.render();
        self.request_redraw();
    }

    fn show_local_page(&mut self, url: &str) -> bool {
        // Render the clean page URL after an action so the address bar does not
        // keep the action query string (e.g. ?delete=...) visible.
        let mut render_url = url.to_string();

        // Handle bookmark actions before rendering the bookmarks page.
        if url.starts_with("about:bookmarks?") {
            if let Some(qs) = url.splitn(2, '?').nth(1) {
                let mut params: std::collections::HashMap<String, String> =
                    std::collections::HashMap::new();

                for pair in qs.split('&') {
                    let mut it = pair.splitn(2, '=');
                    if let Some(key) = it.next() {
                        let value = it.next().unwrap_or("");
                        if let Ok(decoded) = urlencoding::decode(value) {
                            params.insert(key.to_string(), decoded.into_owned());
                        }
                    }
                }
                if let Some(target) = params.get("delete") {
                    let before = self.bookmarks.len();
                    self.bookmarks.retain(|b| b.url != *target);
                    if self.bookmarks.len() != before {
                        if let Err(e) = save_bookmarks(&self.bookmarks) {
                            eprintln!("Failed to save bookmarks: {e}");
                        }
                        self.refresh_bookmark_menu_items();
                        self.button_hint = Some("Bookmark removed".to_string());
                        self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
                        render_url = "about:bookmarks".to_string();
                    }
                }
                if params.get("save").map(|s| s == "1").unwrap_or(false) {
                    if let (Some(old_url), Some(new_url), Some(new_title)) = (
                        params.get("old_url"),
                        params.get("new_url"),
                        params.get("new_title"),
                    ) {
                        let new_folder = params
                            .get("new_folder")
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty());
                        let new_url = new_url.trim();
                        let new_title = new_title.trim();
                        if !new_url.is_empty() {
                            if let Some(idx) = self.bookmarks.iter().position(|b| b.url == *old_url)
                            {
                                self.bookmarks[idx].url = new_url.to_string();
                                self.bookmarks[idx].title = new_title.to_string();
                                self.bookmarks[idx].folder = new_folder;
                                if let Err(e) = save_bookmarks(&self.bookmarks) {
                                    eprintln!("Failed to save bookmarks: {e}");
                                }
                                self.refresh_bookmark_menu_items();
                                self.button_hint = Some("Bookmark updated".to_string());
                                render_url = "about:bookmarks?saved=1".to_string();
                            }
                        }
                    }
                }
                if qs.split('&').any(|p| p == "clear=1" || p == "clear") {
                    self.bookmarks.clear();
                    if let Err(e) = save_bookmarks(&self.bookmarks) {
                        eprintln!("Failed to clear bookmarks: {e}");
                    }
                    self.refresh_bookmark_menu_items();
                    self.button_hint = Some("Bookmarks cleared".to_string());
                    render_url = "about:bookmarks".to_string();
                }
                if qs.split('&').any(|p| p == "export=1") {
                    let json = serde_json::to_string_pretty(&self.bookmarks)
                        .unwrap_or_else(|_| "[]".to_string());
                    let dir = downloads_dir(self.settings.downloads_dir.as_deref());
                    let name = format!(
                        "incognidium-bookmarks-{}.json",
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs())
                            .unwrap_or(0)
                    );
                    let path = dir.join(name);
                    match std::fs::write(&path, json) {
                        Err(e) => {
                            self.button_hint = Some(format!("Export failed: {e}"));
                        }
                        Ok(_) => {
                            self.button_hint =
                                Some(format!("Exported bookmarks to {}", path.display()));
                        }
                    }
                    render_url = "about:bookmarks".to_string();
                }
                if qs.split('&').any(|p| p == "import=1") {
                    let mut imported = 0;
                    if let Some(data) = params.get("data") {
                        match serde_json::from_str::<Vec<Bookmark>>(data) {
                            Err(e) => {
                                self.button_hint = Some(format!("Import failed: {e}"));
                            }
                            Ok(items) => {
                                for b in items {
                                    if !b.url.trim().is_empty() {
                                        self.bookmarks.retain(|x| x.url != b.url);
                                        self.bookmarks.push(b);
                                        imported += 1;
                                    }
                                }
                                if let Err(e) = save_bookmarks(&self.bookmarks) {
                                    eprintln!("Failed to save imported bookmarks: {e}");
                                }
                                self.refresh_bookmark_menu_items();
                                self.button_hint = Some(format!("Imported {} bookmarks", imported));
                            }
                        }
                    } else {
                        self.button_hint = Some("Import failed: no data".to_string());
                    }
                    render_url = "about:bookmarks".to_string();
                }
                if qs.split('&').any(|p| p == "new_folder=1") {
                    let base_name = "New Folder";
                    let mut name = base_name.to_string();
                    let mut suffix = 1;
                    while self.bookmarks.iter().any(|b| {
                        is_bookmark_folder(&b.url)
                            && bookmark_folder_name(&b.url).as_deref() == Some(name.as_str())
                    }) {
                        suffix += 1;
                        name = format!("{} ({})", base_name, suffix);
                    }
                    self.bookmarks.push(new_folder_bookmark(&name));
                    if let Err(e) = save_bookmarks(&self.bookmarks) {
                        eprintln!("Failed to save new folder: {e}");
                    }
                    self.refresh_bookmark_menu_items();
                    self.button_hint = Some(format!("Created folder: {name}"));
                    self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
                    render_url = format!(
                        "about:bookmarks?edit={}",
                        urlencoding::encode(&folder_url(&name))
                    );
                }
                if params.get("save_folder").map(|s| s == "1").unwrap_or(false) {
                    if let (Some(old_folder), Some(new_title)) =
                        (params.get("old_folder"), params.get("new_folder_title"))
                    {
                        let new_title = new_title.trim();
                        if !new_title.is_empty() && new_title != old_folder.as_str() {
                            let old_url = folder_url(old_folder);
                            let new_url = folder_url(new_title);
                            let mut changed = false;
                            for b in self.bookmarks.iter_mut() {
                                if b.url == old_url {
                                    b.url = new_url.clone();
                                    b.title = new_title.to_string();
                                    changed = true;
                                }
                                if b.folder.as_deref() == Some(old_folder.as_str()) {
                                    b.folder = Some(new_title.to_string());
                                    changed = true;
                                }
                            }
                            if changed {
                                if let Err(e) = save_bookmarks(&self.bookmarks) {
                                    eprintln!("Failed to save folder rename: {e}");
                                }
                                self.refresh_bookmark_menu_items();
                                self.button_hint = Some("Folder updated".to_string());
                            }
                        }
                    }
                    render_url = "about:bookmarks".to_string();
                }
            }
        }

        // Handle history page actions before rendering.
        let mut history_action_url = None;
        if url.starts_with("about:history?") {
            if let Some(qs) = url.splitn(2, '?').nth(1) {
                if qs.split('&').any(|p| p == "clear=1" || p == "clear") {
                    self.clear_history();
                    history_action_url = Some("about:history".to_string());
                }
                for pair in qs.split('&') {
                    let mut it = pair.splitn(2, '=');
                    if it.next() == Some("delete") {
                        if let Some(value) = it.next() {
                            if let Ok(idx) = value.parse::<usize>() {
                                let total = self.history_entries.len();
                                if idx < total {
                                    let storage_idx = total - 1 - idx;
                                    self.history_entries.remove(storage_idx);
                                    if let Err(e) = save_history(&self.history_entries) {
                                        eprintln!("Failed to save history: {e}");
                                    }
                                    self.refresh_history_menu_items();
                                    self.button_hint = Some("History entry removed".to_string());
                                    history_action_url = Some("about:history".to_string());
                                }
                            }
                        }
                    }
                }
            }
            if let Some(u) = history_action_url {
                render_url = u;
            }
        }

        // Handle downloads page actions before rendering.
        if url.starts_with("about:downloads?") {
            if let Some(qs) = url.splitn(2, '?').nth(1) {
                if qs.split('&').any(|p| p == "clear=1" || p == "clear") {
                    self.downloads.clear_completed();
                    self.refresh_download_menu_items();
                    self.button_hint = Some("Completed downloads cleared".to_string());
                }
                if qs.split('&').any(|p| p == "clear=all") {
                    self.downloads.clear_all();
                    self.refresh_download_menu_items();
                    self.button_hint = Some("All downloads cleared".to_string());
                }
                if qs.split('&').any(|p| p == "open_dir=1" || p == "open_dir") {
                    if let Some(ref dir) = self.settings.downloads_dir {
                        let path = std::path::Path::new(dir);
                        match open_path(path) {
                            Err(e) => {
                                self.button_hint = Some(format!("Open folder failed: {e}"));
                            }
                            Ok(_) => {
                                self.button_hint = Some(format!("Opened {}", path.display()));
                            }
                        }
                    } else {
                        self.button_hint = Some("Downloads folder not set".to_string());
                    }
                }
                if qs
                    .split('&')
                    .any(|p| p == "retry_failed=1" || p == "retry_failed")
                {
                    let mut retried = 0;
                    let ids: Vec<u64> = self
                        .downloads
                        .items()
                        .iter()
                        .filter(|d| {
                            matches!(
                                d.status,
                                chrome_ui::DownloadStatus::Failed(_)
                                    | chrome_ui::DownloadStatus::Cancelled
                            )
                        })
                        .map(|d| d.id)
                        .collect();
                    for id in ids {
                        if self.downloads.retry(id) {
                            retried += 1;
                        }
                    }
                    self.refresh_download_menu_items();
                    self.button_hint = Some(format!("Retrying {retried} failed downloads"));
                    self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
                }
                for pair in qs.split('&') {
                    let mut it = pair.splitn(2, '=');
                    let key = it.next().unwrap_or("");
                    let value = it.next().unwrap_or("");
                    if let Ok(idx) = value.parse::<usize>() {
                        let maybe_id = self.downloads.items().get(idx).map(|d| d.id);
                        if let Some(id) = maybe_id {
                            match key {
                                "cancel" => {
                                    if self.downloads.cancel(id) {
                                        self.refresh_download_menu_items();
                                        self.button_hint = Some("Download cancelled".to_string());
                                    }
                                }
                                "retry" => {
                                    if self.downloads.retry(id) {
                                        self.refresh_download_menu_items();
                                        self.button_hint = Some("Retrying download...".to_string());
                                    }
                                }
                                "remove" => {
                                    if self.downloads.remove(id) {
                                        self.refresh_download_menu_items();
                                        self.button_hint = Some("Download removed".to_string());
                                    }
                                }
                                "open" => {
                                    if let Some(d) = self.downloads.items().get(idx) {
                                        let path = &d.path;
                                        match open_path(path) {
                                            Err(e) => {
                                                self.button_hint =
                                                    Some(format!("Open failed: {e}"));
                                            }
                                            Ok(_) => {
                                                self.button_hint =
                                                    Some(format!("Opened {}", path.display()));
                                            }
                                        }
                                    }
                                }
                                "show" => {
                                    if let Some(d) = self.downloads.items().get(idx) {
                                        if let Some(dir) = d.path.parent() {
                                            match open_path(dir) {
                                                Err(e) => {
                                                    self.button_hint =
                                                        Some(format!("Show failed: {e}"));
                                                }
                                                Ok(_) => {
                                                    self.button_hint =
                                                        Some(format!("Showing {}", dir.display()));
                                                }
                                            }
                                        }
                                    }
                                }
                                "copy_url" => {
                                    if let Some(d) = self.downloads.items().get(idx) {
                                        if let Some(cb) = self.clipboard.as_mut() {
                                            if let Err(e) = cb.set_text(d.url.clone()) {
                                                self.button_hint =
                                                    Some(format!("Copy failed: {e}"));
                                            } else {
                                                self.button_hint =
                                                    Some("Download URL copied".to_string());
                                            }
                                        } else {
                                            self.button_hint =
                                                Some("Clipboard unavailable".to_string());
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            // All downloads query strings are actions; redirect to the clean page.
            render_url = "about:downloads".to_string();
        }

        // Handle clear-browsing-data actions before rendering the page.
        if render_url.starts_with("about:clear-data?") {
            if let Some(qs) = render_url.splitn(2, '?').nth(1) {
                let mut go = false;
                let mut clear_history = false;
                let mut clear_downloads = false;
                let mut clear_bookmarks = false;
                let mut clear_closed = false;
                let mut range_hours: u64 = u64::MAX;
                for pair in qs.split('&') {
                    let mut it = pair.splitn(2, '=');
                    let key = it.next().unwrap_or("");
                    let value = it.next().unwrap_or("");
                    match key {
                        "go" if value == "1" => go = true,
                        "history" if value == "1" => clear_history = true,
                        "downloads" if value == "1" => clear_downloads = true,
                        "bookmarks" if value == "1" => clear_bookmarks = true,
                        "closed" if value == "1" => clear_closed = true,
                        "range" => {
                            if let Ok(h) = value.parse::<u64>() {
                                range_hours = h;
                            }
                        }
                        _ => {}
                    }
                }
                if go {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let mut parts: Vec<&'static str> = Vec::new();
                    if clear_history {
                        if range_hours == u64::MAX {
                            self.clear_history();
                        } else {
                            let cutoff = now.saturating_sub(range_hours * 3600);
                            let before = self.history_entries.len();
                            self.history_entries.retain(|e| e.visited_at < cutoff);
                            if self.history_entries.len() != before {
                                if let Err(e) = save_history(&self.history_entries) {
                                    eprintln!("Failed to save history: {e}");
                                }
                                self.refresh_history_menu_items();
                            }
                        }
                        parts.push("history");
                    }
                    if clear_downloads {
                        self.downloads.clear_all();
                        self.refresh_download_menu_items();
                        parts.push("downloads");
                    }
                    if clear_bookmarks {
                        self.clear_bookmarks();
                        parts.push("bookmarks");
                    }
                    if clear_closed {
                        self.closed_tabs.clear();
                        parts.push("closed tabs");
                    }
                    let hint = if parts.is_empty() {
                        "No data selected to clear".to_string()
                    } else {
                        format!("Cleared {}", parts.join(", "))
                    };
                    self.button_hint = Some(hint);
                    self.button_hint_until = Some(Instant::now() + Duration::from_secs(3));
                    render_url = "about:clear-data?done=1".to_string();
                }
            }
        }

        let mut clear_data_banner: Option<&str> = None;
        if render_url.starts_with("about:clear-data?") {
            if render_url
                .splitn(2, '?')
                .nth(1)
                .map(|q| q.split('&').any(|p| p == "done=1"))
                .unwrap_or(false)
            {
                clear_data_banner = Some("Browsing data cleared.");
            }
        }

        if render_url.starts_with("about:settings?") {
            let query = render_url.splitn(2, '?').nth(1).unwrap_or("").to_string();
            if query.split('&').any(|p| p == "reset=1") {
                self.button_hint = Some("Settings reset".to_string());
                render_url = "about:settings?saved=1&reset=1".to_string();
            }
            if query.split('&').any(|p| p == "export=1") {
                let hint = match serde_json::to_string_pretty(&self.settings) {
                    Ok(json) => {
                        if let Some(cb) = self.clipboard.as_mut() {
                            if cb.set_text(json).is_ok() {
                                "Settings exported to clipboard".to_string()
                            } else {
                                "Clipboard failed".to_string()
                            }
                        } else {
                            "Clipboard unavailable".to_string()
                        }
                    }
                    Err(e) => format!("Export failed: {e}"),
                };
                self.button_hint = Some(hint);
                self.button_hint_until = Some(Instant::now() + Duration::from_secs(3));
                render_url = "about:settings?saved=1".to_string();
                self.request_redraw();
            }
            if query.split('&').any(|p| p == "import=1") {
                let hint = match self.clipboard.as_mut().and_then(|cb| cb.get_text().ok()) {
                    Some(text) => match serde_json::from_str::<Settings>(text.trim()) {
                        Ok(imported) => {
                            self.settings = imported;
                            if let Err(e) = save_settings(&self.settings) {
                                eprintln!("Failed to save imported settings: {e}");
                            }
                            self.apply_theme();
                            self.layout_dirty = true;
                            "Settings imported".to_string()
                        }
                        Err(e) => format!("Import failed: {e}"),
                    },
                    None => "Clipboard unavailable".to_string(),
                };
                self.button_hint = Some(hint);
                self.button_hint_until = Some(Instant::now() + Duration::from_secs(3));
                render_url = "about:settings?saved=1".to_string();
                self.request_redraw();
            }
        }

        let html = if render_url == "about:downloads" || render_url.starts_with("about:downloads?")
        {
            chrome_ui::build_downloads_page(self.downloads.items(), &self.theme)
        } else if render_url == "about:clear-data" || render_url.starts_with("about:clear-data?") {
            chrome_ui::build_clear_data_page(
                &self.history_entries,
                self.downloads.items(),
                &self.bookmarks,
                &self.closed_tabs,
                &self.theme,
                clear_data_banner,
            )
        } else {
            match build_local_page(&render_url, &self.user_data(), Some(&self.html_content)) {
                Some(h) => h,
                None => return false,
            }
        };
        self.html_content = html;
        self.current_url = render_url.clone();
        self.address_text = render_url;
        self.cursor_pos = self.address_text.len();
        self.scroll_y = 0.0;
        self.update_window_title();
        self.image_cache.clear();
        self.external_css.clear();
        self.js_modified_doc = None;
        self.cached_layout = None;
        self.layout_dirty = true;
        self.render();
        self.request_redraw();
        true
    }

    fn execute_scripts(&mut self) {
        let doc = parse_html(&self.html_content);
        let scripts = collect_scripts(&doc, &self.current_url);
        if !scripts.is_empty() {
            let mut image_cache = std::collections::HashMap::new();
            let (viewport_width, viewport_height) = self
                .window
                .as_ref()
                .map(|w| {
                    let size = w.inner_size();
                    (size.width as f32, size.height as f32)
                })
                .unwrap_or((1024.0, 768.0));
            let modified_doc = incognidium_shell::execute_scripts_on_doc(
                doc,
                &scripts,
                &mut image_cache,
                &self.current_url,
                viewport_width,
                viewport_height,
            );
            self.image_cache.extend(image_cache);
            self.js_modified_doc = Some(modified_doc);
            // Drain any JS console output that was produced during script
            // execution and feed it into the in-app console overlay.
            for line in self.js_vm.console_output.lines.clone() {
                self.log_console(line);
            }
            // If the script requested a form submission (e.g. an anti-bot
            // challenge), perform the HTTP POST and navigate to the result.
            if let Some(submission) = take_pending_form_submission() {
                self.submit_form(&submission);
            }
        }
    }

    fn handle_input_key(&mut self, event: &KeyEvent) -> bool {
        let node_id = match self.focused_input {
            Some(id) => id,
            None => return false,
        };
        let doc = match &mut self.js_modified_doc {
            Some(d) => d,
            None => {
                self.focused_input = None;
                return false;
            }
        };

        match &event.logical_key {
            Key::Named(NamedKey::Enter) => {
                if let Some(form_id) = self.find_enclosing_form(node_id) {
                    self.submit_dom_form(form_id);
                }
                return true;
            }
            Key::Named(NamedKey::Escape) => {
                self.focused_input = None;
                self.request_redraw();
                return true;
            }
            Key::Named(NamedKey::Backspace) => {
                let value = input_value(doc, node_id);
                if self.input_cursor > 0 {
                    let mut chars: Vec<char> = value.chars().collect();
                    chars.remove(self.input_cursor - 1);
                    let new_value: String = chars.into_iter().collect();
                    set_input_value(doc, node_id, &new_value);
                    self.input_cursor -= 1;
                    self.layout_dirty = true;
                    self.render();
                    self.request_redraw();
                }
                return true;
            }
            Key::Named(NamedKey::Delete) => {
                let value = input_value(doc, node_id);
                let mut chars: Vec<char> = value.chars().collect();
                if self.input_cursor < chars.len() {
                    chars.remove(self.input_cursor);
                    let new_value: String = chars.into_iter().collect();
                    set_input_value(doc, node_id, &new_value);
                    self.layout_dirty = true;
                    self.render();
                    self.request_redraw();
                }
                return true;
            }
            Key::Named(NamedKey::ArrowLeft) => {
                if self.input_cursor > 0 {
                    self.input_cursor -= 1;
                    self.request_redraw();
                }
                return true;
            }
            Key::Named(NamedKey::ArrowRight) => {
                let value = input_value(doc, node_id);
                if self.input_cursor < value.chars().count() {
                    self.input_cursor += 1;
                    self.request_redraw();
                }
                return true;
            }
            Key::Named(NamedKey::Home) => {
                self.input_cursor = 0;
                self.request_redraw();
                return true;
            }
            Key::Named(NamedKey::End) => {
                let value = input_value(doc, node_id);
                self.input_cursor = value.chars().count();
                self.request_redraw();
                return true;
            }
            Key::Character(ref ch) if self.modifiers.is_empty() => {
                let value = input_value(doc, node_id);
                let mut chars: Vec<char> = value.chars().collect();
                for c in ch.chars() {
                    if c >= ' ' && c != '\x7f' {
                        chars.insert(self.input_cursor.min(chars.len()), c);
                        self.input_cursor += 1;
                    }
                }
                let new_value: String = chars.into_iter().collect();
                set_input_value(doc, node_id, &new_value);
                self.layout_dirty = true;
                self.render();
                self.request_redraw();
                return true;
            }
            _ => {}
        }
        false
    }

    fn submit_form(&mut self, submission: &FormSubmission) {
        let request = match incognidium_shell::form_submission_to_fetch_request(
            submission,
            &self.current_url,
        ) {
            Ok(req) => req,
            Err(e) => {
                eprintln!("Cannot resolve form action: {}", e);
                return;
            }
        };
        let action_url = request.url.clone();
        match incognidium_net::fetch_with_options(request) {
            Ok(resp) => {
                // Optionally log the post-challenge response body for analysis.
                if std::env::var_os("INCOGNIDIUM_DUMP_CHALLENGE_HTML").is_some() {
                    let _ = std::fs::write("/tmp/incognidium_after_challenge.html", &resp.body);
                }
                self.status_message = Some(format!("Form submission: HTTP {}", resp.status));
                self.history.push(self.current_url.clone());
                self.history_pos = self.history.len().saturating_sub(1);
                self.current_url = resp.url.clone();
                self.address_text = self.current_url.clone();
                self.address_all_selected = false;
                self.html_content = resp.body.clone();
                self.external_css.clear();
                self.images_loading.store(false, Ordering::SeqCst);
                self.images_cancel.store(true, Ordering::SeqCst);
                self.pending_images.lock().unwrap().clear();
                self.flat_boxes.clear();
                self.cached_layout = None;
                self.layout_dirty = true;
                self.scroll_y = 0.0;
                self.execute_scripts();
                self.render();
                self.request_redraw();
            }
            Err(e) => {
                eprintln!("Form submission failed for {}: {}", action_url, e);
            }
        }
    }

    fn request_redraw(&self) {
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    fn render(&mut self) {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.render_inner()))
            .unwrap_or_else(|_| {
                eprintln!("[chrome] render panicked; recovering");
            });
    }

    fn drain_log_lines_to_console(&mut self) {
        for line in drain_app_log_lines() {
            self.log_console(line);
        }
    }

    #[inline(never)]
    fn render_inner(&mut self) {
        self.drain_log_lines_to_console();
        let bookmarked = self.is_bookmarked();
        let window = match &self.window {
            Some(w) => w.clone(),
            None => return,
        };
        let size = window.inner_size();
        let scale = window.scale_factor() as f32 * self.zoom_factor;
        // Use physical size for the window buffer, logical size for layout/paint
        let phys_width = size.width.max(1);
        let phys_height = size.height.max(1);
        let (cursor_x, cursor_y) = self
            .last_cursor
            .map(|(x, y)| (x as f32 / scale, y as f32 / scale))
            .unwrap_or((-1.0, -1.0));
        let (phys_cursor_x, phys_cursor_y) = self
            .last_cursor
            .map(|(x, y)| (x as f32, y as f32))
            .unwrap_or((-1.0, -1.0));

        // Create full window pixmap at physical resolution early so that
        // drawing the menu dropdown (which borrows self) can happen before
        // the mutable borrow of self.surface required for presentation.
        let mut full = match Pixmap::new(phys_width, phys_height) {
            Some(p) => p,
            None => {
                eprintln!("[chrome] render: failed to allocate full pixmap");
                return;
            }
        };
        let chrome_bg = self.theme.chrome_bg;
        full.fill(Color::from_rgba8(
            chrome_bg.0,
            chrome_bg.1,
            chrome_bg.2,
            255,
        ));

        // Draw the menu dropdown before the surface borrow so the call to
        // self.draw_menu_dropdown does not conflict with &mut self.surface.
        if let Some(idx) = self.menu_active {
            let layout = Self::menu_bar_layout(scale);
            // When a nested submenu is open, keyboard hover belongs to the deepest
            // panel; the top-level dropdown should not accidentally highlight the
            // same index in its own list.
            let kb_hover = if self.menu_open_path.is_empty() {
                self.menu_item_hover
            } else {
                None
            };
            self.draw_menu_dropdown(
                &mut full,
                scale,
                idx,
                &layout,
                phys_cursor_x,
                phys_cursor_y,
                kb_hover,
            );
        }

        let address_suggestion_input = (
            self.address_focused,
            self.address_suggestions.clone(),
            self.address_suggestion_index,
        );
        let content_top = self.content_top_height();
        let chrome_h_px = self.chrome_height();
        let bookmarks_visible = self.bookmarks_bar_visible();
        let bbh_px = self.bookmarks_bar_height();
        let can_back = self.history_pos > 0;
        let can_fwd = self.history_pos + 1 < self.history.len();
        let navigating = self.is_navigating();
        let reloading = self.images_loading.load(Ordering::SeqCst) || navigating;
        let now = Instant::now();
        // Status bar label: hovered link URL takes priority; otherwise show
        // the current page title and URL when the title differs from the URL,
        // falling back to transient hints/status messages.
        let status_text: Option<String> = if self.hover_url.is_some() {
            None
        } else if self.button_hint_until.is_some() {
            self.button_hint.clone()
        } else if navigating {
            self.status_message.clone()
        } else {
            let active_downloads: Vec<_> = self
                .downloads
                .items()
                .iter()
                .filter(|d| {
                    matches!(
                        d.status,
                        chrome_ui::DownloadStatus::Pending | chrome_ui::DownloadStatus::InProgress
                    )
                })
                .collect();
            if !active_downloads.is_empty() {
                let active_count = active_downloads.len();
                let d = active_downloads[0];
                let name = if d.filename.len() > 40 {
                    format!("{}…", &d.filename[..39])
                } else {
                    d.filename.clone()
                };
                let progress = d.total_bytes.map(|t| {
                    if t == 0 {
                        0
                    } else {
                        (d.bytes_received * 100) / t
                    }
                });
                let file_status = match progress {
                    Some(pct) => format!("{} — {}%", name, pct),
                    None => format!("{}...", name),
                };
                Some(if active_count == 1 {
                    format!("Downloading {}", file_status)
                } else {
                    format!("{} active downloads — {}", active_count, file_status)
                })
            } else {
                let title = self.current_page_title();
                let url = &self.current_url;
                if !title.is_empty() && title != *url {
                    Some(format!("{} — {}", title, url))
                } else if !url.is_empty() {
                    Some(url.clone())
                } else {
                    self.button_hint
                        .as_deref()
                        .or(self.status_message.as_deref())
                        .map(|s| s.to_string())
                }
            }
        };
        // No hamburger menu; menu bar handles all actions.
        let width = (phys_width as f32 / scale).max(1.0) as u32;
        let height = (phys_height as f32 / scale).max(1.0) as u32;
        let _page_height = height.saturating_sub(content_top);

        // Re-layout when content changed, window resized, or no cached layout yet
        if self.layout_dirty || self.last_layout_width != width || self.cached_layout.is_none() {
            // Use JS-modified DOM if available, otherwise re-parse from HTML
            let mut doc = if let Some(ref modified) = self.js_modified_doc {
                modified.clone()
            } else {
                parse_html(&self.html_content)
            };
            // Repair any cycles / broken parent pointers from JS before layout.
            doc.sanitize_tree();
            let mut css_text = self.external_css.clone();
            // The shell executes scripts, so styles inside <noscript> are not
            // meant for this render and must be skipped.
            css_text.push_str(&doc.collect_style_text_skip_noscript());

            // Honor the user's chosen color scheme: rewrite prefers-color-scheme media blocks so pages with light/dark palettes render with the active theme.
            css_text = incognidium_shell::adjust_color_scheme_media_queries(
                &css_text,
                self.theme.prefers_color_scheme_media(),
            );

            if std::env::var_os("INCOGNIDIUM_DUMP_CSS").is_some() {
                eprintln!(
                    "[render] css_text len={} flex_rule={} from_js_doc={}",
                    css_text.len(),
                    css_text.contains(".flex{display:flex"),
                    self.js_modified_doc.is_some()
                );
                let _ = std::fs::write("/tmp/incognidium_render_css.css", &css_text);
            }

            let stylesheet = parse_css(&css_text);
            // Load @font-face web fonts so text measurement and painting use
            // the fonts the page declares instead of the built-in fallbacks.
            let page_url = self.current_url.clone();
            incognidium_css::webfonts::load_from_stylesheet(
                &stylesheet,
                &page_url,
                &|base, src| {
                    resolve_url(base, src)
                        .ok()
                        .and_then(|u| fetch_bytes(&u).ok())
                        .unwrap_or_default()
                },
            );
            let mut styles = resolve_styles(&doc, &stylesheet, width as f32, height as f32);

            // Rasterize inline SVGs after styles are resolved so `currentColor`
            // maps to the computed element color.
            incognidium_shell::rasterize_inline_svgs(
                &mut doc,
                &mut self.image_cache,
                Some(&mut styles),
                width as f32,
                height as f32,
                Some(&self.current_url),
            );

            let mut image_sizes = ImageSizes::new();
            for (src, img) in &self.image_cache {
                image_sizes.insert(src.clone(), (img.intrinsic_width, img.intrinsic_height));
            }

            // First layout pass produces real container sizes so that
            // `@container` queries can be evaluated in the second style pass.
            let layout_root =
                layout_with_images(&doc, &styles, width as f32, height as f32, &image_sizes);
            styles = resolve_styles_with_container_sizes(
                &doc,
                &stylesheet,
                width as f32,
                height as f32,
                &layout_root,
                &styles,
            );
            let layout_root =
                layout_with_images(&doc, &styles, width as f32, height as f32, &image_sizes);

            self.cached_layout = Some(CachedLayout {
                doc,
                styles,
                layout_root,
            });
            self.layout_dirty = false;
            self.last_layout_width = width;
        }

        let cached = match &self.cached_layout {
            Some(c) => c,
            None => return,
        };

        // Flatten with current scroll offset (cheap) — logical coordinates.
        // The flatten pass also hoists high-z-index interactive overlays (e.g.
        // modals rendered after a full-page background) into the viewport.
        let flat_boxes = flatten_layout(&cached.layout_root, 0.0, -self.scroll_y, &cached.styles);
        self.flat_boxes = flat_boxes.clone();

        // Keep the allowed scroll range in sync with the laid-out page height
        // so the user can always scroll to the actual content.
        let page_height = cached.layout_root.height.max(0.0);
        let viewport_height = height.saturating_sub(chrome_h_px) as f32;
        self.max_scroll_y = (page_height - viewport_height).max(0.0);
        if self.scroll_y > self.max_scroll_y {
            self.scroll_y = self.max_scroll_y;
        }

        // Scale flat boxes and styles for physical-resolution painting.
        let scaled_flat_boxes = scale_flat_boxes(&flat_boxes, scale);
        let scaled_styles = scale_styles(&cached.styles, scale);
        let chrome_h = (chrome_h_px as f32 * scale) as u32;
        let bbh = (bbh_px as f32 * scale) as u32;
        let phys_page_height = phys_height.saturating_sub(chrome_h);

        // Paint page content at physical resolution
        let canvas_bg = propagate_canvas_background(&cached.doc, &cached.styles);
        let mut pixmap = paint_with_images_and_canvas(
            &scaled_flat_boxes,
            &scaled_styles,
            phys_width,
            phys_page_height,
            &self.image_cache,
            canvas_bg,
        );
        // Draw address-bar autocomplete dropdown on top of the page content.
        let address_hover_idx = Self::draw_address_suggestions(
            &mut pixmap,
            scale,
            phys_width,
            phys_cursor_x,
            phys_cursor_y,
            &address_suggestion_input.0,
            &address_suggestion_input.1,
            address_suggestion_input.2,
            &self.theme,
        );
        if let Some(idx) = address_hover_idx {
            self.address_suggestion_index = Some(idx);
        }

        let th = TOOLBAR_HEIGHT as f32 * scale;
        let mbh = MENU_BAR_HEIGHT as f32 * scale;

        // Menu bar at the very top
        let toolbar_bg = self.theme.toolbar_bg;
        draw_toolbar_rect(
            &mut full,
            0.0,
            0.0,
            phys_width as f32,
            mbh,
            chrome_bg.0,
            chrome_bg.1,
            chrome_bg.2,
        );
        draw_shadow_band(
            &mut full,
            0.0,
            mbh - 1.0,
            phys_width as f32,
            4.0 * scale,
            self.theme.toolbar_shadow,
        );
        Self::draw_menu_bar(
            &mut full,
            scale,
            self.menu_active,
            phys_cursor_x,
            phys_cursor_y,
            self.modifiers.alt_key(),
            &self.theme,
        );

        // Toolbar below the menu bar
        self.frame_count = self.frame_count.wrapping_add(1);
        draw_toolbar_rect(
            &mut full,
            0.0,
            mbh,
            phys_width as f32,
            th,
            toolbar_bg.0,
            toolbar_bg.1,
            toolbar_bg.2,
        );
        // Toolbar bottom shadow
        draw_shadow_band(
            &mut full,
            0.0,
            mbh + th - 1.0,
            phys_width as f32,
            4.0 * scale,
            self.theme.toolbar_shadow,
        );
        // Bookmarks bar below the toolbar
        if bookmarks_visible {
            let toolbar_bottom = mbh + th;
            draw_toolbar_rect(
                &mut full,
                0.0,
                toolbar_bottom,
                phys_width as f32,
                bbh as f32,
                toolbar_bg.0,
                toolbar_bg.1,
                toolbar_bg.2,
            );
            draw_shadow_band(
                &mut full,
                0.0,
                toolbar_bottom + bbh as f32 - 1.0,
                phys_width as f32,
                4.0 * scale,
                self.theme.toolbar_shadow,
            );

            let mut bookmark_hit_rects: Vec<(String, f32, f32, f32, f32)> = Vec::new();
            let mut overflow_items: Vec<(String, String)> = Vec::new();

            let item_h = 18.0 * scale;
            let pill_radius = 4.0 * scale;
            let pad_x = 8.0 * scale;
            let gap = 8.0 * scale;
            let left_margin = 12.0 * scale;
            let right_margin = left_margin;
            let top_margin = 4.0 * scale;
            let text_scale = 0.85 * scale;
            let overflow_btn_w = 24.0 * scale;
            let mut bx = left_margin;
            let by = toolbar_bottom + top_margin;
            let max_text_w =
                ((phys_width as f32).max(left_margin + gap) - left_margin - gap).max(0.0);
            let right_edge = (phys_width as f32 - right_margin - 4.0 * scale)
                .max(left_margin + overflow_btn_w + gap);

            // Group bookmarks by folder so each folder occupies a single pill.
            // Folder placeholder entries (special about:bookmarks?folder= URLs) are
            // also shown as their own pill, even when empty, so users can organize
            // bookmarks into them later.
            #[derive(Clone)]
            struct BbGroup<'a> {
                folder: Option<String>,
                bookmarks: Vec<&'a Bookmark>,
                first_idx: usize,
            }
            let mut groups: Vec<BbGroup> = Vec::new();
            let mut seen_folders: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            for (idx, b) in self.bookmarks.iter().enumerate() {
                if is_bookmark_folder(&b.url) {
                    if let Some(name) = bookmark_folder_name(&b.url) {
                        let folder = name.trim().to_string();
                        if !folder.is_empty() && !seen_folders.contains(&folder) {
                            seen_folders.insert(folder.clone());
                            groups.push(BbGroup {
                                folder: Some(folder),
                                bookmarks: vec![b],
                                first_idx: idx,
                            });
                        }
                    }
                    continue;
                }
                if let Some(ref f) = b.folder {
                    let folder = f.trim().to_string();
                    if !folder.is_empty() {
                        if let Some(g) = groups
                            .iter_mut()
                            .find(|g| g.folder.as_deref() == Some(folder.as_str()))
                        {
                            g.bookmarks.push(b);
                            g.first_idx = g.first_idx.min(idx);
                            continue;
                        }
                        seen_folders.insert(folder.clone());
                        groups.push(BbGroup {
                            folder: Some(folder),
                            bookmarks: vec![b],
                            first_idx: idx,
                        });
                        continue;
                    }
                }
                groups.push(BbGroup {
                    folder: None,
                    bookmarks: vec![b],
                    first_idx: idx,
                });
            }
            for (i, group) in groups.iter().enumerate() {
                let title = if let Some(ref folder) = group.folder {
                    folder.clone()
                } else {
                    let b = group.bookmarks[0];
                    if b.title.is_empty() {
                        b.url.clone()
                    } else {
                        b.title.clone()
                    }
                };
                let mut display = title.to_string();
                while !display.is_empty()
                    && measure_toolbar_text(&format!("{}…", display), text_scale) > max_text_w
                {
                    display.pop();
                }
                if display.len() < title.len() {
                    display.push('…');
                }
                let is_folder = group.folder.is_some();
                let arrow_w = if is_folder {
                    measure_toolbar_text("▼", text_scale * 0.7)
                } else {
                    0.0
                };
                let text_w = measure_toolbar_text(&display, text_scale);
                let pill_w = (text_w + pad_x * 2.0 + arrow_w + 4.0 * scale).max(item_h);

                // Reserve space for the overflow button whenever there are
                // groups remaining after this one.
                let reserve = if i + 1 < groups.len() {
                    overflow_btn_w + gap
                } else {
                    0.0
                };

                if bx + pill_w + reserve > right_edge {
                    // Not enough room: collect the bookmarks from this group onward.
                    for ob in self.bookmarks.iter().skip(group.first_idx) {
                        let ob_title = if ob.title.is_empty() {
                            &ob.url
                        } else {
                            &ob.title
                        };
                        overflow_items.push((ob_title.to_string(), ob.url.clone()));
                    }
                    break;
                }

                let hovered = phys_cursor_x >= bx
                    && phys_cursor_x <= bx + pill_w
                    && phys_cursor_y >= by
                    && phys_cursor_y <= by + item_h;
                let bg = if hovered {
                    self.theme.button_hover
                } else {
                    toolbar_bg
                };
                let fg = self.theme.chrome_fg;
                draw_rounded_rect(
                    &mut full,
                    bx,
                    by,
                    pill_w,
                    item_h,
                    pill_radius,
                    bg.0,
                    bg.1,
                    bg.2,
                );
                draw_toolbar_text(
                    &mut full,
                    bx + pad_x,
                    by + item_h * 0.68,
                    &display,
                    fg.0,
                    fg.1,
                    fg.2,
                    text_scale,
                );
                if is_folder {
                    let arrow_x = bx + pad_x + text_w + 4.0 * scale;
                    draw_toolbar_text(
                        &mut full,
                        arrow_x,
                        by + item_h * 0.68,
                        "▼",
                        fg.0,
                        fg.1,
                        fg.2,
                        text_scale * 0.7,
                    );
                }
                let url = if let Some(ref folder) = group.folder {
                    folder_url(folder)
                } else {
                    group.bookmarks[0].url.clone()
                };
                bookmark_hit_rects.push((url, bx, by, pill_w, item_h));
                bx += pill_w + gap;
            }

            // If any bookmarks overflowed, draw the overflow chevron button.
            let overflow_btn_x = right_edge - overflow_btn_w;
            let overflow_btn_hovered = !overflow_items.is_empty()
                && phys_cursor_x >= overflow_btn_x
                && phys_cursor_x <= overflow_btn_x + overflow_btn_w
                && phys_cursor_y >= by
                && phys_cursor_y <= by + item_h;
            if !overflow_items.is_empty() {
                let ob_bg = if overflow_btn_hovered {
                    self.theme.button_hover
                } else {
                    toolbar_bg
                };
                draw_rounded_rect(
                    &mut full,
                    overflow_btn_x,
                    by,
                    overflow_btn_w,
                    item_h,
                    pill_radius,
                    ob_bg.0,
                    ob_bg.1,
                    ob_bg.2,
                );
                // Center a small downward-pointing chevron in the button.
                let chevron_cx = overflow_btn_x + overflow_btn_w * 0.5;
                let chevron_cy = by + item_h * 0.5;
                let chevron_s = 4.0 * scale;
                crate::draw_chevron(
                    &mut full,
                    chevron_cx,
                    chevron_cy - chevron_s * 0.35,
                    0.0,
                    chevron_s,
                    self.theme.chrome_fg,
                );
                bookmark_hit_rects.push((
                    String::new(),
                    overflow_btn_x,
                    by,
                    overflow_btn_w,
                    item_h,
                ));
                // Keep an already-open overflow menu in sync with the current
                // items, but do not reopen it automatically on every frame.
                if self.bookmark_overflow_menu.is_some() {
                    self.bookmark_overflow_menu = Some(BookmarkOverflowMenu {
                        items: overflow_items,
                        hover: None,
                    });
                }
            } else {
                self.bookmark_overflow_menu = None;
            }

            // Draw the overflow dropdown if it is open.
            if let Some(ref menu) = self.bookmark_overflow_menu {
                Self::draw_bookmark_overflow_dropdown(
                    &mut full,
                    scale,
                    phys_width,
                    phys_height,
                    overflow_btn_x,
                    by,
                    menu,
                    phys_cursor_x,
                    phys_cursor_y,
                    &self.theme,
                );
            }

            // Draw an open folder dropdown from the bookmarks bar.
            if let Some(ref menu) = self.bookmark_folder_menu {
                Self::draw_bookmark_folder_dropdown(
                    &mut full,
                    scale,
                    phys_width,
                    phys_height,
                    menu,
                    phys_cursor_x,
                    phys_cursor_y,
                    &self.theme,
                );
            }

            self.bookmark_hit_rects = bookmark_hit_rects;
        }
        let press = self
            .toolbar_button_press
            .as_ref()
            .map(|(b, t)| (*b, now.duration_since(*t)));
        for btn in ToolbarButton::all() {
            let enabled = match *btn {
                ToolbarButton::Back => can_back,
                ToolbarButton::Forward => can_fwd,
                ToolbarButton::Reload => true,
                _ => true,
            };
            // Treat the reload button as a stop button while a page is loading.
            let is_loading = matches!(btn, ToolbarButton::Reload) && reloading;
            let hovered = ToolbarButton::from_point(cursor_x, cursor_y) == Some(*btn);
            let elapsed = press
                .iter()
                .find(|(pb, _)| pb == btn)
                .map(|(_, d)| *d)
                .unwrap_or(Duration::ZERO);
            let active_progress = chrome_ui::download_progress_summary(self.downloads.items());
            chrome_ui::draw_toolbar_button(
                &mut full,
                btn.x() * scale,
                (MENU_BAR_HEIGHT as f32 + BTN_Y) * scale,
                *btn,
                enabled,
                hovered,
                elapsed,
                scale,
                is_loading,
                self.downloads.active_count(),
                active_progress,
                &self.theme,
            );
        }

        // Tooltip for hovered toolbar button
        if self.settings.show_toolbar_hints {
            if let Some(btn) = ToolbarButton::from_point(cursor_x, cursor_y) {
                chrome_ui::draw_tooltip(
                    &mut full,
                    phys_cursor_x,
                    phys_cursor_y,
                    btn.hint(),
                    scale,
                    &self.theme,
                );
            }
        }

        // Address bar
        let toolbar_right = (BTN_SETTINGS_X + BTN_SIZE + BTN_BACK_X) * scale;
        let min_addr_left = toolbar_right + 12.0 * scale;
        let natural_addr_width =
            phys_width as f32 - ADDR_BAR_LEFT * scale - ADDR_BAR_RIGHT_MARGIN * scale;
        let addr_width = natural_addr_width.max(min_addr_left - ADDR_BAR_LEFT * scale);
        let security_scheme = SecurityScheme::from_url(&self.current_url);
        draw_address_bar(
            &mut full,
            ADDR_BAR_LEFT * scale,
            (MENU_BAR_HEIGHT as f32 + ADDR_BAR_TOP) * scale,
            addr_width,
            ADDR_BAR_HEIGHT * scale,
            &self.address_text,
            self.address_focused,
            self.cursor_pos,
            self.address_all_selected,
            self.address_select_start,
            self.address_select_end,
            security_scheme,
            bookmarked,
            scale,
            &self.theme,
        );
        // Show a transient "Copied" hint next to the address bar after Ctrl+C.
        if let Some(until) = self.address_copy_hint_until {
            if Instant::now() < until {
                let hint = "Copied";
                let hint_scale = scale * 0.75;
                let hint_pad = 8.0 * scale;
                let hint_h = ADDR_BAR_HEIGHT * scale * 0.78;
                let hint_text_w = measure_toolbar_text(hint, hint_scale);
                let hint_w = hint_text_w + hint_pad * 2.0;
                let hint_x = ADDR_BAR_LEFT * scale + addr_width + 10.0 * scale;
                let hint_y = (MENU_BAR_HEIGHT as f32 + ADDR_BAR_TOP) * scale
                    + (ADDR_BAR_HEIGHT * scale - hint_h) * 0.5;
                let accent = self.theme.accent;
                draw_rounded_rect(
                    &mut full,
                    hint_x,
                    hint_y,
                    hint_w,
                    hint_h,
                    4.0 * scale,
                    accent.0,
                    accent.1,
                    accent.2,
                );
                draw_toolbar_text(
                    &mut full,
                    hint_x + hint_pad,
                    hint_y + hint_h * 0.68,
                    hint,
                    0xff,
                    0xff,
                    0xff,
                    hint_scale,
                );
            }
        }

        // Loading bar under toolbar when async resources are still fetching
        if reloading {
            let bar_y = mbh + th - 3.0 * scale;
            let bar_w = phys_width as f32 * 0.6;
            let bar_x = (phys_width as f32 - bar_w) * 0.5;
            let track = self.theme.toolbar_border;
            draw_toolbar_rect(
                &mut full,
                0.0,
                bar_y,
                phys_width as f32,
                3.0 * scale,
                track.0,
                track.1,
                track.2,
            );
            let progress = ((self.frame_count % 120) as f32 / 120.0) * bar_w * 1.4 - bar_w * 0.2;
            let p0 = progress.max(0.0);
            let p1 = (progress + bar_w * 0.4).min(phys_width as f32);
            if p1 > p0 {
                let accent = self.theme.accent;
                draw_toolbar_rect(
                    &mut full,
                    bar_x + p0,
                    bar_y,
                    p1 - p0,
                    3.0 * scale,
                    accent.0,
                    accent.1,
                    accent.2,
                );
            }
        }

        // Status-bar loading progress indicator: a small marquee bar and text
        // that appears over the status bar while a page or its resources load.
        if self.settings.show_status_bar && reloading {
            let status_bar_y = phys_height as f32 - (self.status_bar_height() as f32 * scale);
            let status_h = self.status_bar_height() as f32 * scale;
            let pad = 8.0 * scale;
            let progress_w = (120.0 * scale).min(phys_width as f32 * 0.25);
            let progress_h = status_h * 0.4;
            let progress_x = phys_width as f32 - progress_w - pad;
            let progress_y = status_bar_y + (status_h - progress_h) * 0.5;
            let track = self.theme.toolbar_border;
            draw_toolbar_rect(
                &mut full, progress_x, progress_y, progress_w, progress_h, track.0, track.1,
                track.2,
            );
            let marquee =
                ((self.frame_count % 90) as f32 / 90.0) * progress_w * 1.4 - progress_w * 0.2;
            let m0 = marquee.max(0.0);
            let m1 = (marquee + progress_w * 0.4).min(progress_w);
            if m1 > m0 {
                let accent = self.theme.accent;
                draw_toolbar_rect(
                    &mut full,
                    progress_x + m0,
                    progress_y,
                    m1 - m0,
                    progress_h,
                    accent.0,
                    accent.1,
                    accent.2,
                );
            }
        }

        // Highlight any active page text selection before compositing.
        draw_selection_highlight(
            &mut pixmap,
            &self.selection,
            &flat_boxes,
            scale,
            &self.theme,
        );

        // Copy physical-resolution page content directly below toolbar
        let page_data = pixmap.data();
        let full_data = full.data_mut();
        for y in 0..phys_page_height {
            for x in 0..phys_width {
                let src = ((y * phys_width + x) * 4) as usize;
                let dst = (((y + chrome_h) * phys_width + x) * 4) as usize;
                if src + 3 < page_data.len() && dst + 3 < full_data.len() {
                    full_data[dst] = page_data[src];
                    full_data[dst + 1] = page_data[src + 1];
                    full_data[dst + 2] = page_data[src + 2];
                    full_data[dst + 3] = page_data[src + 3];
                }
            }
        }

        // Draw find-in-page highlights on top of page content
        if self.find_bar_visible {
            Self::draw_find_highlights(
                &mut full,
                scale,
                &self.find_matches,
                self.find_current,
                &self.theme,
            );
        }

        // Compute status-bar height once so both the find bar and status bar use
        // the same value. When the status bar is hidden, the find bar sits at the
        // bottom of the window and the page viewport extends to the window edge.
        let status_bar_h = self.status_bar_height() as f32 * scale;

        // Draw find bar overlay at the bottom of the chrome
        if self.find_bar_visible {
            let show_cursor = self.find_cursor_blink_phase;
            let find_query = self.find_query.clone();
            let theme = self.theme.clone();
            self.draw_find_bar(
                &mut full,
                scale,
                phys_width,
                phys_cursor_x,
                phys_cursor_y,
                status_bar_h,
                &find_query,
                self.find_matches.len(),
                self.find_current,
                self.find_cursor_pos,
                self.find_all_selected,
                self.find_select_start,
                self.find_select_end,
                show_cursor,
                self.find_case_sensitive,
                &theme,
            );
        }

        // Draw the status bar at the bottom of the window, above the find bar.
        // It shows the hovered link URL (or download target) and is otherwise empty.
        if status_bar_h > 0.0 {
            let status_bar_y = phys_height as f32 - status_bar_h;
            draw_toolbar_rect(
                &mut full,
                0.0,
                status_bar_y,
                phys_width as f32,
                status_bar_h,
                self.theme.status_bar_bg.0,
                self.theme.status_bar_bg.1,
                self.theme.status_bar_bg.2,
            );
            if let Some(ref url) = self.hover_url {
                let pad = 8.0 * scale;
                let label = if url.len() > 120 {
                    format!("{}…", &url[..119])
                } else {
                    url.clone()
                };
                draw_toolbar_text(
                    &mut full,
                    pad,
                    status_bar_y + status_bar_h * 0.68,
                    &label,
                    self.theme.status_bar_fg.0,
                    self.theme.status_bar_fg.1,
                    self.theme.status_bar_fg.2,
                    scale,
                );
            }

            if self.hover_url.is_none() {
                if let Some(text) = status_text.as_deref() {
                    let pad = 8.0 * scale;
                    let label = if text.len() > 120 {
                        format!("{}…", &text[..119])
                    } else {
                        text.to_string()
                    };
                    draw_toolbar_text(
                        &mut full,
                        pad,
                        status_bar_y + status_bar_h * 0.68,
                        &label,
                        self.theme.status_bar_fg.0,
                        self.theme.status_bar_fg.1,
                        self.theme.status_bar_fg.2,
                        scale,
                    );
                }
            }
            // Show zoom percentage on the right when not at 100%.
            if (self.zoom_factor - 1.0).abs() > 0.001 {
                let pct = (self.zoom_factor * 100.0).round() as i32;
                let zoom_label = format!("{}%", pct);
                let zoom_w = measure_toolbar_text(&zoom_label, scale);
                let pad = 8.0 * scale;
                draw_toolbar_text(
                    &mut full,
                    phys_width as f32 - zoom_w - pad,
                    status_bar_y + status_bar_h * 0.68,
                    &zoom_label,
                    self.theme.status_bar_fg.0,
                    self.theme.status_bar_fg.1,
                    self.theme.status_bar_fg.2,
                    scale,
                );
            }
        }

        // Draw in-app console overlay at the bottom of the window when visible.
        if self.console_visible {
            let (copy_rect, clear_rect) = self.draw_console_overlay(
                &mut full,
                scale,
                phys_width,
                phys_height,
                &self.console_lines,
                self.console_scroll,
                &self.theme,
            );
            self.console_copy_button_rect = Some(copy_rect);
            self.console_clear_button_rect = Some(clear_rect);
        } else {
            self.console_copy_button_rect = None;
            self.console_clear_button_rect = None;
        }

        // Draw right-click context menu on top of everything.
        if let Some(ref menu) = self.context_menu {
            Self::draw_context_menu(&mut full, scale, phys_width, phys_height, menu, &self.theme);
        }

        // Save screenshot if requested (overlays are included).
        if let Some(path) = self.pending_screenshot.take() {
            match save_png_compressed(&full, std::path::Path::new(&path)) {
                Ok(_) => eprintln!("Screenshot saved to {path}"),
                Err(e) => eprintln!("Failed to save screenshot to {path}: {e}"),
            }
        }

        let chrome_h = self.chrome_height() as f32;
        draw_zoom_flash(
            &mut full,
            &mut self.zoom_flash,
            &self.theme,
            chrome_h,
            scale,
            phys_width,
            phys_height,
        );

        // Copy the fully composed frame (page + chrome + overlays) to the window
        // surface and present it. This must happen after every overlay is drawn,
        // otherwise the status bar, console, and context menu would never appear.
        let surface = match &mut self.surface {
            Some(s) => s,
            None => return,
        };
        if let Err(e) = surface.resize(
            NonZeroU32::new(phys_width).unwrap(),
            NonZeroU32::new(phys_height).unwrap(),
        ) {
            eprintln!("[chrome] render: resize failed: {e}");
            return;
        }

        let mut buffer = match surface.buffer_mut() {
            Ok(b) => b,
            Err(e) => {
                eprintln!("[chrome] render: buffer failed: {e}");
                return;
            }
        };
        let data = full.data();
        let buf_len = buffer.len();
        for y in 0..phys_height {
            for x in 0..phys_width {
                let idx = ((y * phys_width + x) * 4) as usize;
                let buf_idx = (y * phys_width + x) as usize;
                if idx + 3 < data.len() && buf_idx < buf_len {
                    let r = data[idx] as u32;
                    let g = data[idx + 1] as u32;
                    let b = data[idx + 2] as u32;
                    buffer[buf_idx] = (r << 16) | (g << 8) | b;
                }
            }
        }

        if let Err(e) = buffer.present() {
            eprintln!("[chrome] render: present failed: {e}");
            return;
        }
        self.sync_devtools(&full);
    }

    fn console_overlay_rect(&self) -> Option<(f32, f32, f32, f32)> {
        if !self.console_visible {
            return None;
        }
        let scale = self
            .window
            .as_ref()
            .map(|w| w.scale_factor() as f32)
            .unwrap_or(1.0)
            * self.zoom_factor;
        let size = self
            .window
            .as_ref()
            .map(|w| w.inner_size())
            .unwrap_or_else(|| winit::dpi::PhysicalSize::new(DEFAULT_WIDTH, DEFAULT_HEIGHT));
        let pad = 12.0 * scale;
        let overlay_w = (400.0 * scale)
            .min(size.width as f32 - pad * 2.0)
            .max(120.0);
        let overlay_h = (240.0 * scale)
            .min(size.height as f32 - self.chrome_height() as f32 * scale - pad * 2.0)
            .max(80.0);
        let x = size.width as f32 - overlay_w - pad;
        let y = size.height as f32 - self.status_bar_height() as f32 * scale - overlay_h - pad;
        Some((x, y, overlay_w, overlay_h))
    }

    fn handle_mouse_press(&mut self, x: f64, y: f64) {
        let scale = self
            .window
            .as_ref()
            .map(|w| w.scale_factor() as f32)
            .unwrap_or(1.0)
            * self.zoom_factor;
        let phys_x = x as f32;
        let phys_y = y as f32;
        let logical_x = phys_x / scale;
        let logical_y = phys_y / scale;
        let content_top = self.content_top_height();
        let chrome_h = self.chrome_height();

        self.mouse_down = true;
        // Store page-relative coordinates so the drag-distance calculation in
        // release compares the same coordinate space as the selection.
        self.mouse_press_pos = (logical_x, logical_y - content_top as f32);

        // Absorb presses inside an open menu or submenu so they activate on
        // release instead of dismissing the menu.
        let phys_width = self
            .window
            .as_ref()
            .map(|w| w.inner_size().width as f32)
            .unwrap_or(1400.0);
        let phys_height = self
            .window
            .as_ref()
            .map(|w| w.inner_size().height as f32)
            .unwrap_or(900.0);
        if let Some((top_idx, path, item_idx)) =
            self.menu_item_hit_at(scale, phys_x, phys_y, phys_width, phys_height)
        {
            self.menu_active = Some(top_idx);
            self.menu_open_path = path;
            self.menu_item_hover = Some(item_idx);
            self.request_redraw();
            return;
        }

        // Close an open menu when pressing anywhere outside it.
        let had_menu = self.menu_active.take().is_some();
        self.menu_open_path.clear();
        self.menu_item_hover = None;

        // Dismiss a context menu on left press without starting a selection.
        if self.context_menu.take().is_some() {
            self.bookmark_delete_confirm_url = None;
            self.request_redraw();
            return;
        }

        // Dismiss the bookmarks overflow dropdown when pressing outside it.
        // Presses inside the dropdown are absorbed here and resolved on release;
        // the overflow chevron itself toggles the dropdown in the bookmarks bar
        // handling below.
        if self.bookmarks_bar_visible() && self.bookmark_overflow_menu.is_some() {
            let on_overflow_chevron = self
                .bookmark_hit_rects
                .iter()
                .find(|(url, _, _, _, _)| url.is_empty())
                .map(|(_, bx, by, bw, bh)| {
                    phys_x >= *bx && phys_x <= bx + bw && phys_y >= *by && phys_y <= by + bh
                })
                .unwrap_or(false);
            if !on_overflow_chevron {
                if let Some((dx, dy, dw, dh)) = self.bookmark_overflow_dropdown_rect() {
                    let inside_dropdown =
                        phys_x >= dx && phys_x <= dx + dw && phys_y >= dy && phys_y <= dy + dh;
                    if inside_dropdown {
                        return;
                    }
                    self.bookmark_overflow_menu = None;
                    self.request_redraw();
                }
            }
        }
        // Focus the console overlay when pressing inside it, unfocus when pressing outside.
        if self.console_visible {
            if let Some((cx, cy, cw, ch)) = self.console_overlay_rect() {
                let inside = phys_x >= cx && phys_x <= cx + cw && phys_y >= cy && phys_y <= cy + ch;
                if inside {
                    self.console_focused = true;
                    self.request_redraw();
                    return;
                } else if self.console_focused {
                    self.console_focused = false;
                    self.request_redraw();
                }
            }
        }

        if logical_y >= MENU_BAR_HEIGHT as f32 && logical_y < content_top as f32 {
            if let Some(btn) = ToolbarButton::from_point(logical_x, logical_y) {
                self.toolbar_button_press = Some((btn, Instant::now()));
                self.button_hint = Some(btn.hint().to_string());
                self.request_redraw();
                return;
            }
            // Find bar click: close button takes priority.
            if self.find_bar_visible {
                if let Some((cx, cy, cw, ch)) = self.find_close_rect {
                    if phys_x >= cx && phys_x <= cx + cw && phys_y >= cy && phys_y <= cy + ch {
                        self.close_find_bar();
                        return;
                    }
                }
            }
            // Find bar click: clear-query button clears the query but keeps the bar open.
            if self.find_bar_visible {
                if let Some((cx, cy, cw, ch)) = self.find_clear_rect {
                    if phys_x >= cx && phys_x <= cx + cw && phys_y >= cy && phys_y <= cy + ch {
                        self.clear_find_query();
                        return;
                    }
                }
            }
            // Find bar click: focus and place the text cursor.
            if self.find_bar_visible {
                let phys_width = self
                    .window
                    .as_ref()
                    .map(|w| w.inner_size().width)
                    .unwrap_or(1400);
                let phys_height = self
                    .window
                    .as_ref()
                    .map(|w| w.inner_size().height)
                    .unwrap_or(900);
                let (idx, in_text) = find_bar_cursor_index(
                    &self.find_query,
                    phys_x,
                    phys_y,
                    scale,
                    self.status_bar_height(),
                    phys_width,
                    phys_height,
                );
                if in_text {
                    self.find_select_start = idx;
                    self.find_select_end = idx;
                    self.find_all_selected = false;
                    self.find_cursor_pos = idx;
                    self.find_cursor_blink_start = Instant::now();
                    self.find_cursor_blink_phase = true;
                    self.request_redraw();
                    return;
                }
            }
            // Bookmarks bar click: navigate if a bookmark pill was hit.
            if self.bookmarks_bar_visible() {
                // If the overflow dropdown is open, absorb presses inside it so
                // item selection is handled on release.
                if self.bookmark_overflow_menu.is_some()
                    && self.bookmark_overflow_item_at(phys_x, phys_y).is_some()
                {
                    return;
                }
                if self.bookmark_folder_menu.is_some()
                    && self.bookmark_folder_item_at(phys_x, phys_y).is_some()
                {
                    return;
                }
                for (url, bx, by, bw, bh) in &self.bookmark_hit_rects {
                    if phys_x >= *bx && phys_x <= bx + bw && phys_y >= *by && phys_y <= by + bh {
                        if url.is_empty() {
                            // Overflow chevron button: toggle the dropdown.
                            if self.bookmark_overflow_menu.take().is_some() {
                                self.request_redraw();
                                return;
                            }
                            // Compute overflow items now so the dropdown appears
                            // immediately on press, using the same fit logic as render.
                            let scale = self
                                .window
                                .as_ref()
                                .map(|w| w.scale_factor() as f32)
                                .unwrap_or(1.0)
                                * self.zoom_factor;
                            let phys_width = self
                                .window
                                .as_ref()
                                .map(|w| w.inner_size().width as f32)
                                .unwrap_or(1400.0);
                            let item_h = 18.0 * scale;
                            let pad_x = 8.0 * scale;
                            let gap = 8.0 * scale;
                            let left_margin = 12.0 * scale;
                            let right_margin = left_margin;
                            let overflow_btn_w = 24.0 * scale;
                            let text_scale = 0.85 * scale;
                            let right_edge = (phys_width - right_margin - 4.0 * scale)
                                .max(left_margin + overflow_btn_w + gap);
                            let mut bx = left_margin;
                            let max_text_w =
                                ((phys_width).max(left_margin + gap) - left_margin - gap).max(0.0);
                            let mut overflow_items: Vec<(String, String)> = Vec::new();
                            for (i, b) in self.bookmarks.iter().enumerate() {
                                let title = if b.title.is_empty() { &b.url } else { &b.title };
                                let mut display = title.to_string();
                                while !display.is_empty()
                                    && measure_toolbar_text(&format!("{}…", display), text_scale)
                                        > max_text_w
                                {
                                    display.pop();
                                }
                                if display.len() < title.len() {
                                    display.push('…');
                                }
                                let text_w = measure_toolbar_text(&display, text_scale);
                                let pill_w = (text_w + pad_x * 2.0).max(item_h);
                                let reserve = if i + 1 < self.bookmarks.len() {
                                    overflow_btn_w + gap
                                } else {
                                    0.0
                                };
                                if bx + pill_w + reserve > right_edge {
                                    for ob in self.bookmarks.iter().skip(i) {
                                        let ob_title = if ob.title.is_empty() {
                                            &ob.url
                                        } else {
                                            &ob.title
                                        };
                                        overflow_items.push((ob_title.to_string(), ob.url.clone()));
                                    }
                                    break;
                                }
                                bx += pill_w + gap;
                            }
                            self.bookmark_folder_menu = None;
                            self.bookmark_overflow_menu = Some(BookmarkOverflowMenu {
                                items: overflow_items,
                                hover: None,
                            });
                            self.request_redraw();
                            return;
                        }

                        let is_folder_url = url.starts_with("about:bookmarks?folder=");
                        if is_folder_url {
                            if let Some(folder) = url.strip_prefix("about:bookmarks?folder=") {
                                if let Ok(decoded) = urlencoding::decode(folder) {
                                    if let Some(ref menu) = self.bookmark_folder_menu {
                                        if menu.folder == decoded.as_ref() {
                                            self.bookmark_folder_menu = None;
                                            self.request_redraw();
                                            return;
                                        }
                                    }
                                    let items: Vec<(String, String)> = self
                                        .bookmarks
                                        .iter()
                                        .filter(|b| b.folder.as_deref() == Some(decoded.as_ref()))
                                        .map(|b| {
                                            let title = if b.title.is_empty() {
                                                b.url.clone()
                                            } else {
                                                b.title.clone()
                                            };
                                            (title, b.url.clone())
                                        })
                                        .collect();
                                    self.bookmark_overflow_menu = None;
                                    self.bookmark_folder_menu = Some(BookmarkFolderMenu {
                                        folder: decoded.into_owned(),
                                        items,
                                        hover: None,
                                        pill_x: *bx,
                                        pill_y: *by,
                                        pill_w: *bw,
                                    });
                                    self.request_redraw();
                                    return;
                                }
                            }
                        }

                        let url = url.clone();
                        self.bookmark_overflow_menu = None;
                        self.bookmark_folder_menu = None;
                        self.navigate(&url);
                        return;
                    }
                }
                // Dismiss any open bookmark dropdowns when the press lands outside
                // both the dropdowns and the bookmark pills.
                if self.bookmark_overflow_menu.is_some() {
                    self.bookmark_overflow_menu = None;
                    self.request_redraw();
                }
                if self.bookmark_folder_menu.is_some() {
                    self.bookmark_folder_menu = None;
                    self.request_redraw();
                }
            }
            let addr_y = MENU_BAR_HEIGHT as f32 + ADDR_BAR_TOP;
            if self.address_focused
                && logical_x >= ADDR_BAR_LEFT
                && (addr_y..addr_y + ADDR_BAR_HEIGHT).contains(&logical_y)
            {
                let idx = address_bar_cursor_index(&self.address_text, logical_x, scale);
                self.address_select_start = idx;
                self.address_select_end = idx;
                self.address_all_selected = false;
                self.cursor_pos = idx;
                self.request_redraw();
                return;
            }
        }

        // A press that only dismissed the menu should not also start page selection.
        if had_menu && logical_y >= chrome_h as f32 {
            self.request_redraw();
            return;
        }

        if logical_y >= chrome_h as f32 {
            let page_y = logical_y - content_top as f32;
            self.selection.begin(logical_x, page_y);
            self.request_redraw();
        }
    }

    fn handle_mouse_right_release(&mut self, x: f64, y: f64) {
        let scale = self
            .window
            .as_ref()
            .map(|w| w.scale_factor() as f32)
            .unwrap_or(1.0)
            * self.zoom_factor;
        let phys_x = x as f32;
        let phys_y = y as f32;
        let logical_x = phys_x / scale;
        let logical_y = phys_y / scale;
        let content_top = self.content_top_height();
        let chrome_h = self.chrome_height();

        // If a context menu is already open, dismiss it.
        if self.context_menu.take().is_some() {
            self.bookmark_delete_confirm_url = None;
            self.request_redraw();
            return;
        }
        // Close an open bookmarks overflow dropdown when right-clicking outside it.
        if let Some((dx, dy, dw, dh)) = self.bookmark_overflow_dropdown_rect() {
            let px = phys_x;
            let py = phys_y;
            let inside = px >= dx && px <= dx + dw && py >= dy && py <= dy + dh;
            if !inside {
                self.bookmark_overflow_menu = None;
                self.request_redraw();
            }
        }
        // Close an open bookmarks folder dropdown when right-clicking outside it.
        if let Some((dx, dy, dw, dh)) = self.bookmark_folder_dropdown_rect() {
            let px = phys_x;
            let py = phys_y;
            let inside = px >= dx && px <= dx + dw && py >= dy && py <= dy + dh;
            if !inside {
                self.bookmark_folder_menu = None;
                self.request_redraw();
            }
        }

        // Bookmark bar right-click shows a tailored context menu.
        if self.bookmarks_bar_visible() {
            let toolbar_bottom = (MENU_BAR_HEIGHT + TOOLBAR_HEIGHT) as f32;
            let bb_bottom = toolbar_bottom + self.bookmarks_bar_height() as f32;
            if logical_y >= toolbar_bottom && logical_y <= bb_bottom {
                for (url, bx, by, bw, bh) in &self.bookmark_hit_rects {
                    if url.is_empty() {
                        continue; // overflow chevron has its own handling
                    }
                    if phys_x >= *bx && phys_x <= bx + bw && phys_y >= *by && phys_y <= by + bh {
                        let is_folder = url.starts_with("about:bookmarks?folder=");
                        let decoded_folder = if is_folder {
                            self.decode_bookmark_folder_url(url)
                        } else {
                            None
                        };
                        let items = if is_folder {
                            if decoded_folder.is_some() {
                                vec![
                                    ContextMenuItem::Item("New Folder"),
                                    ContextMenuItem::Separator,
                                    ContextMenuItem::Item("Show Folder in Bookmarks"),
                                    ContextMenuItem::Separator,
                                    ContextMenuItem::Item("Show Bookmarks"),
                                ]
                            } else {
                                vec![
                                    ContextMenuItem::Item("New Folder"),
                                    ContextMenuItem::Separator,
                                    ContextMenuItem::Item("Show Bookmarks"),
                                ]
                            }
                        } else {
                            vec![
                                ContextMenuItem::Item("Open"),
                                ContextMenuItem::Separator,
                                ContextMenuItem::Item("Edit"),
                                ContextMenuItem::Item("Copy URL"),
                                ContextMenuItem::Item("Delete"),
                                ContextMenuItem::Separator,
                                ContextMenuItem::Item("New Folder"),
                                ContextMenuItem::Separator,
                                ContextMenuItem::Item("Show Bookmarks"),
                            ]
                        };
                        self.bookmark_overflow_menu = None;
                        self.bookmark_folder_menu = None;
                        self.context_menu = Some(ContextMenu {
                            x: phys_x,
                            y: phys_y,
                            items,
                            hover: None,
                            link_href: None,
                            link_node_id: None,
                            link_text: None,
                            image_src: None,
                            address_bar: false,
                            bookmark_url: if is_folder { None } else { Some(url.clone()) },
                            bookmark_folder: if is_folder { decoded_folder } else { None },
                        });
                        self.bookmark_delete_confirm_url = None;
                        self.request_redraw();
                        return;
                    }
                }
            }
        }

        // Address bar right-click shows a text-editing context menu.
        let addr_y = MENU_BAR_HEIGHT as f32 + ADDR_BAR_TOP;
        if logical_y >= addr_y
            && logical_y <= addr_y + ADDR_BAR_HEIGHT
            && logical_x >= ADDR_BAR_LEFT
        {
            self.focus_address_bar();
            self.context_menu = Some(ContextMenu {
                x: phys_x,
                y: phys_y,
                items: vec![
                    ContextMenuItem::Item("Cut"),
                    ContextMenuItem::Item("Copy"),
                    ContextMenuItem::Item("Paste"),
                    ContextMenuItem::Item("Paste and Go"),
                    ContextMenuItem::Separator,
                    ContextMenuItem::Item("Select All"),
                    ContextMenuItem::Item("Copy Page Address"),
                ],
                hover: None,
                link_href: None,
                link_node_id: None,
                link_text: None,
                image_src: None,
                address_bar: true,
                bookmark_url: None,
                bookmark_folder: None,
            });
            self.request_redraw();
            return;
        }

        // Only show a context menu over the page area, not on the chrome.
        if logical_y < chrome_h as f32 {
            return;
        }

        let page_y = logical_y - content_top as f32;
        let link_fbox = self.flat_box_at(logical_x, page_y);
        let link_href = link_fbox.and_then(|fb| fb.link_href.clone());
        let link_node_id = link_fbox.map(|fb| fb.node_id);
        let link_text = link_href.as_ref().map(|href| {
            self.flat_boxes
                .iter()
                .filter(|fb| fb.link_href.as_ref() == Some(href))
                .filter_map(|fb| fb.text.as_deref())
                .collect::<Vec<_>>()
                .join("")
                .trim()
                .to_string()
        });
        let image_fbox = self.image_at(logical_x, page_y);
        let image_src = image_fbox.and_then(|fb| fb.image_src.clone());
        let reloading = self.is_navigating() || self.images_loading.load(Ordering::SeqCst);
        let items: Vec<ContextMenuItem> = if link_href.is_some() {
            let mut link_items = vec![
                ContextMenuItem::Item("Open Link"),
                ContextMenuItem::Item("Save Link As..."),
                ContextMenuItem::Item("Copy Link Address"),
            ];
            if link_text.as_ref().map(|t| !t.is_empty()).unwrap_or(false) {
                link_items.push(ContextMenuItem::Item("Copy Link Text"));
            }
            link_items.push(ContextMenuItem::Separator);
            link_items.push(ContextMenuItem::Item("Bookmark This Link"));
            link_items
        } else if image_src.is_some() {
            vec![
                ContextMenuItem::Item("Open Image"),
                ContextMenuItem::Item("Save Image As..."),
                ContextMenuItem::Item("Copy Image"),
                ContextMenuItem::Item("Copy Image Address"),
            ]
        } else {
            let mut page_items = vec![
                ContextMenuItem::Item("Back"),
                ContextMenuItem::Item("Forward"),
                ContextMenuItem::Item("Reopen Closed Tab"),
            ];
            if reloading {
                page_items.push(ContextMenuItem::Item("Stop"));
            } else {
                page_items.push(ContextMenuItem::Item("Reload"));
            }
            page_items.push(ContextMenuItem::Separator);
            if !self.selection.text.is_empty() {
                page_items.push(ContextMenuItem::Item("Copy"));
                page_items.push(ContextMenuItem::Item("Search for Selection"));
            }
            page_items.push(ContextMenuItem::Item("Select All"));
            page_items.push(ContextMenuItem::Item("Copy Page Address"));
            page_items.push(ContextMenuItem::Item("Save Page As..."));
            page_items.push(ContextMenuItem::Item("View Page Source"));
            page_items.push(ContextMenuItem::Separator);
            page_items.push(ContextMenuItem::Item("Bookmark This Page"));
            page_items
        };
        self.context_menu = Some(ContextMenu {
            x: phys_x,
            y: phys_y,
            items,
            hover: None,
            link_href,
            link_node_id,
            link_text,
            image_src,
            address_bar: false,
            bookmark_url: None,
            bookmark_folder: None,
        });
        self.request_redraw();
    }

    fn handle_mouse_release(&mut self, x: f64, y: f64) {
        let scale = self
            .window
            .as_ref()
            .map(|w| w.scale_factor() as f32)
            .unwrap_or(1.0)
            * self.zoom_factor;
        let phys_x = x as f32;
        let phys_y = y as f32;
        let logical_x = phys_x / scale;
        let logical_y = phys_y / scale;
        let content_top = self.content_top_height();
        let chrome_h = self.chrome_height();

        self.mouse_down = false;

        // If a context menu is open, either execute a clicked item or close it.
        if let Some(idx) = self.context_menu_item_rect(phys_x, phys_y) {
            let item = self
                .context_menu
                .as_ref()
                .and_then(|m| m.items.get(idx))
                .map(|item| *item);
            self.context_menu = None;
            // Close an open bookmarks overflow dropdown when clicking outside it.
            if let Some((dx, dy, dw, dh)) = self.bookmark_overflow_dropdown_rect() {
                let px = phys_x;
                let py = phys_y;
                let inside = px >= dx && px <= dx + dw && py >= dy && py <= dy + dh;
                if !inside {
                    self.bookmark_overflow_menu = None;
                    self.request_redraw();
                    // Allow page clicks below the chrome to proceed; absorb chrome-area clicks.
                    if logical_y < chrome_h as f32 {
                        return;
                    }
                }
            }
            if let Some(item) = item {
                self.execute_context_menu_item(item);
            }
            self.request_redraw();
            return;
        }
        self.context_menu = None;
        self.bookmark_delete_confirm_url = None;
        // Close an open bookmarks overflow dropdown when clicking outside it.
        if let Some((dx, dy, dw, dh)) = self.bookmark_overflow_dropdown_rect() {
            let px = phys_x;
            let py = phys_y;
            let inside = px >= dx && px <= dx + dw && py >= dy && py <= dy + dh;
            if !inside {
                self.bookmark_overflow_menu = None;
                self.request_redraw();
                // Allow page clicks below the chrome to proceed; absorb chrome-area clicks.
                if logical_y < chrome_h as f32 {
                    return;
                }
            }
        }

        // Bookmarks bar overflow dropdown item click.
        if let Some(idx) = self.bookmark_overflow_item_at(phys_x, phys_y) {
            if let Some(ref menu) = self.bookmark_overflow_menu {
                if let Some((_, url)) = menu.items.get(idx) {
                    let url = url.clone();
                    self.bookmark_overflow_menu = None;
                    self.bookmark_folder_menu = None;
                    self.navigate(&url);
                    return;
                }
            }
        }

        // Bookmarks bar folder dropdown item click.
        if let Some(idx) = self.bookmark_folder_item_at(phys_x, phys_y) {
            if let Some(ref menu) = self.bookmark_folder_menu {
                if let Some((_, url)) = menu.items.get(idx) {
                    let url = url.clone();
                    self.bookmark_folder_menu = None;
                    self.bookmark_overflow_menu = None;
                    self.navigate(&url);
                    return;
                }
            }
        }

        let window_width = self
            .window
            .as_ref()
            .map(|w| w.inner_size().width as f32 / scale)
            .unwrap_or(1024.0);

        let was_dragging = self.selection.is_dragging();
        let drag_dist = if was_dragging {
            let (px, py) = self.mouse_press_pos;
            let dx = logical_x - px;
            let dy = (logical_y - content_top as f32) - py;
            (dx * dx + dy * dy).sqrt()
        } else {
            0.0
        };

        // Toolbar button release: execute if released on the same button.

        if logical_y >= MENU_BAR_HEIGHT as f32 && logical_y < content_top as f32 {
            if let Some((pressed_btn, _)) = self.toolbar_button_press.take() {
                if ToolbarButton::from_point(logical_x, logical_y) == Some(pressed_btn) {
                    self.execute_toolbar_button(pressed_btn);
                }
                self.button_hint = None;
                self.button_hint_until = None;
                self.request_redraw();
                return;
            }
        }
        self.toolbar_button_press = None;
        self.button_hint = None;
        self.button_hint_until = None;

        // Console overlay copy button click.
        if self.console_visible {
            if let Some((bx, by, bw, bh)) = self.console_copy_button_rect {
                if phys_x >= bx && phys_x <= bx + bw && phys_y >= by && phys_y <= by + bh {
                    self.copy_console_to_clipboard();
                    return;
                }
            }
        }

        // Console overlay clear button click.
        if self.console_visible {
            if let Some((bx, by, bw, bh)) = self.console_clear_button_rect {
                if phys_x >= bx && phys_x <= bx + bw && phys_y >= by && phys_y <= by + bh {
                    self.console_lines.clear();
                    self.console_scroll = 0.0;
                    self.button_hint = Some("Console cleared".to_string());
                    self.request_redraw();
                    return;
                }
            }
        }

        // Find bar button clicks: previous / next match, close.
        if self.find_bar_visible {
            let phys_width = self
                .window
                .as_ref()
                .map(|w| w.inner_size().width as f32)
                .unwrap_or(1400.0);
            let phys_height = self
                .window
                .as_ref()
                .map(|w| w.inner_size().height as f32)
                .unwrap_or(900.0);
            let h = 32.0 * scale;
            let pad = 8.0 * scale;
            let bar_w = (360.0 * scale).min(phys_width);
            let x = phys_width - bar_w - pad;
            let y = phys_height - self.status_bar_height() as f32 * scale - h;
            let btn_size = h * 0.55;
            let btn_y = y + (h - btn_size) * 0.5;
            let gap = 4.0 * scale;
            let close_x = x + bar_w - pad - btn_size;
            let case_x = close_x - btn_size - gap;
            let count_label = if self.find_matches.is_empty() {
                "0/0".to_string()
            } else {
                format!("{}/{}", self.find_current + 1, self.find_matches.len())
            };
            let count_scale = scale * 0.65;
            let count_text_w = measure_toolbar_text(&count_label, count_scale);
            let count_w = (count_text_w + 8.0 * scale).max(btn_size);
            let count_x = case_x - count_w - gap;
            let next_x = count_x - btn_size - gap;
            let prev_x = next_x - btn_size - gap;
            let in_button = |bx: f32, by: f32| {
                phys_x >= bx && phys_x <= bx + btn_size && phys_y >= by && phys_y <= by + btn_size
            };
            if in_button(close_x, btn_y) {
                self.close_find_bar();
                return;
            }
            if in_button(case_x, btn_y) {
                self.find_case_sensitive = !self.find_case_sensitive;
                self.update_find_matches();
                self.scroll_to_find_match();
                self.request_redraw();
                return;
            }
            if !self.find_matches.is_empty() {
                if in_button(next_x, btn_y) {
                    self.find_current = (self.find_current + 1) % self.find_matches.len();
                    self.scroll_to_find_match();
                    return;
                }
                if in_button(prev_x, btn_y) {
                    self.find_current = if self.find_current == 0 {
                        self.find_matches.len() - 1
                    } else {
                        self.find_current - 1
                    };
                    self.scroll_to_find_match();
                    return;
                }
            }
            // Absorb any other click inside the find bar so it doesn't pass through
            // to the page content behind it.
            if phys_y >= y && phys_y <= y + h {
                return;
            }
        }

        if was_dragging && drag_dist > 5.0 {
            let text = self.selection.collect_text(&self.flat_boxes);
            if !text.is_empty() {
                if let Some(cb) = self.clipboard.as_mut() {
                    let _ = cb.set_text(text.clone());
                }
                self.button_hint = Some(format!("Copied {} characters", text.chars().count()));
            }
            self.selection.text = text;
            self.selection.clear();
            self.request_redraw();
            return;
        }
        self.selection.text.clear();
        self.selection.clear();

        // If a menu dropdown is open, handle (or close) it first so clicks don't
        // pass through to the address bar or page content behind the menu.
        if self.menu_active.is_some() {
            let phys_width = self
                .window
                .as_ref()
                .map(|w| w.inner_size().width as f32)
                .unwrap_or(1400.0);
            let phys_height = self
                .window
                .as_ref()
                .map(|w| w.inner_size().height as f32)
                .unwrap_or(900.0);
            if let Some((top_idx, mut path, item_idx)) =
                self.menu_item_hit_at(scale, phys_x, phys_y, phys_width, phys_height)
            {
                let mut current_items = self.dropdown_items(top_idx);
                for &p in &path {
                    if let MenuItem::Submenu(_, _, children) = &current_items[p] {
                        current_items = children.to_vec();
                    } else {
                        break;
                    }
                }
                if item_idx < current_items.len() {
                    match &current_items[item_idx] {
                        MenuItem::Item(label, _, _, _, display_override, _) => {
                            let label = *label;
                            if display_override.is_some() {
                                self.navigate(label);
                            } else {
                                self.execute_menu_item(label);
                            }
                            self.menu_active = None;
                            self.menu_open_path.clear();
                            self.menu_item_hover = None;
                        }
                        MenuItem::Submenu(_, _, children) => {
                            path.push(item_idx);
                            self.menu_open_path = path;
                            self.menu_item_hover =
                                Self::next_selectable_menu_item(children, None, 1);
                        }
                    }
                }
                self.request_redraw();
                return;
            }
            // Click outside dropdown closes it; let the rest of release handle
            // toolbar/address bar/page clicks so buttons work while a menu was open.
            self.menu_active = None;
            self.menu_open_path.clear();
            self.menu_item_hover = None;
            self.request_redraw();
            // If the click landed on a menu-bar label, open that menu instead.
            if phys_y < MENU_BAR_HEIGHT as f32 * scale {
                self.handle_menu_bar_click(phys_x, phys_y);
                return;
            }
        }

        // Menu bar at the very top (physical coordinates)
        if phys_y < MENU_BAR_HEIGHT as f32 * scale {
            self.handle_menu_bar_click(phys_x, phys_y);
            return;
        }

        let _x = phys_x / scale;
        let _y = phys_y / scale;

        // Check if click is in toolbar
        if logical_y >= MENU_BAR_HEIGHT as f32 && logical_y < content_top as f32 {
            let addr_y = MENU_BAR_HEIGHT as f32 + ADDR_BAR_TOP;
            // Address bar
            if logical_x >= ADDR_BAR_LEFT && (addr_y..addr_y + ADDR_BAR_HEIGHT).contains(&logical_y)
            {
                let idx = address_bar_cursor_index(&self.address_text, logical_x, scale);
                self.handle_address_bar_click(logical_x, logical_y, idx, scale, window_width);
                return;
            }
            return;
        }

        // Click outside address bar unfocuses it, but keep the menu state if it
        // was just opened by a menu-bar click above; that path already returned.
        self.address_focused = false;
        self.address_all_selected = false;
        self.address_select_start = 0;
        self.address_select_end = 0;
        self.menu_active = None;
        self.menu_item_hover = None;
        self.address_suggestions.clear();
        self.address_suggestion_index = None;

        // Check for link and form-control clicks (logical coordinates are
        // relative to the window; flat_boxes are relative to the page).
        let page_y = logical_y - content_top as f32;
        if let Some(fbox) = self.flat_box_at(logical_x, page_y) {
            // Direct hit on a flat box that already carries a propagated href.
            if let Some(ref href) = fbox.link_href {
                if !href.is_empty() {
                    if self.should_download_link(fbox.node_id, href) {
                        if let Ok(resolved) = resolve_url(&self.current_url, href) {
                            let suggested = self.link_download_attr(fbox.node_id);
                            self.start_download(&resolved, suggested.as_deref());
                        }
                        return;
                    }
                    let resolved = match resolve_url(&self.current_url, href) {
                        Ok(u) => u,
                        Err(_) => href.to_string(),
                    };
                    log::info!("[click] navigating from flat_box link_href to {resolved}");
                    self.navigate(&resolved);
                    return;
                }
            }

            // Robust fallback: the precise hit box may be a non-link container
            // (e.g. <li> padding around an <a>) whose own link_href is unset.
            // Scan every flat box under the cursor for any propagated href.
            if let Some(href) = self.find_link_href_at(logical_x, page_y) {
                if !href.is_empty() {
                    let resolved = match resolve_url(&self.current_url, &href) {
                        Ok(u) => u,
                        Err(_) => href,
                    };
                    log::info!("[click] navigating from scanned link_href to {resolved}");
                    self.navigate(&resolved);
                    return;
                }
            }

            // DOM ancestor fallback for cases where layout did not flatten a
            // link box at this coordinate at all.
            if let Some(href) = self.find_enclosing_link_href_for_click(fbox.node_id) {
                if !href.is_empty() {
                    let resolved = match resolve_url(&self.current_url, &href) {
                        Ok(u) => u,
                        Err(_) => href,
                    };
                    log::info!("[click] navigating from ancestor <a> to {resolved}");
                    self.navigate(&resolved);
                    return;
                }
            }

            if self.try_focus_or_submit_form_control(fbox.node_id) {
                return;
            }
        }

        // Clicking blank page area unfocuses any active input.
        self.focused_input = None;
        self.request_redraw();
    }

    fn handle_console_key(&mut self, event: &KeyEvent) -> bool {
        if !(self.console_visible
            && self.console_focused
            && !self.address_focused
            && !self.find_bar_visible
            && self.focused_input.is_none())
        {
            return false;
        }
        let (line_h, content_h, _visible_lines, max_scroll) = self.console_metrics();
        match &event.logical_key {
            Key::Named(NamedKey::ArrowUp) => {
                self.console_scroll = (self.console_scroll - line_h).max(0.0);
                self.clamp_console_scroll();
                self.request_redraw();
                true
            }
            Key::Named(NamedKey::ArrowDown) => {
                self.console_scroll = (self.console_scroll + line_h).min(max_scroll);
                self.clamp_console_scroll();
                self.request_redraw();
                true
            }
            Key::Named(NamedKey::PageUp) => {
                self.console_scroll = (self.console_scroll - content_h).max(0.0);
                self.clamp_console_scroll();
                self.request_redraw();
                true
            }
            Key::Named(NamedKey::PageDown) => {
                self.console_scroll = (self.console_scroll + content_h).min(max_scroll);
                self.clamp_console_scroll();
                self.request_redraw();
                true
            }
            Key::Named(NamedKey::Home) => {
                self.console_scroll = 0.0;
                self.clamp_console_scroll();
                self.request_redraw();
                true
            }
            Key::Named(NamedKey::End) => {
                self.console_scroll = max_scroll;
                self.clamp_console_scroll();
                self.request_redraw();
                true
            }
            Key::Named(NamedKey::Escape) => {
                self.console_focused = false;
                self.request_redraw();
                true
            }
            _ => false,
        }
    }

    fn handle_key(&mut self, event: &KeyEvent) {
        if event.state != ElementState::Pressed {
            return;
        }
        // Escape closes an open bookmarks dropdown before other handling.
        if matches!(&event.logical_key, Key::Named(NamedKey::Escape)) {
            if self.bookmark_overflow_menu.take().is_some() {
                self.request_redraw();
                return;
            }
            if self.bookmark_folder_menu.take().is_some() {
                self.request_redraw();
                return;
            }
        }

        if self.menu_active.is_some() {
            if self.handle_menu_keys(event) {
                return;
            }
        }
        if self.handle_global_shortcut(event) {
            return;
        }
        if self.handle_console_key(event) {
            return;
        }

        if !self.address_focused && self.focused_input.is_some() {
            if self.handle_input_key(event) {
                return;
            }
        }
        if !self.address_focused {
            // Page scrolling
            match &event.logical_key {
                Key::Named(NamedKey::ArrowDown) => {
                    self.scroll_y = (self.scroll_y + 40.0).min(self.max_scroll_y);
                    self.request_redraw();
                }
                Key::Named(NamedKey::ArrowUp) => {
                    self.scroll_y = (self.scroll_y - 40.0).max(0.0);
                    self.request_redraw();
                }
                Key::Named(NamedKey::PageDown) => {
                    self.scroll_y = (self.scroll_y + 400.0).min(self.max_scroll_y);
                    self.request_redraw();
                }
                Key::Named(NamedKey::PageUp) => {
                    self.scroll_y = (self.scroll_y - 400.0).max(0.0);
                    self.request_redraw();
                }
                Key::Named(NamedKey::End) => {
                    self.scroll_y = self.max_scroll_y;
                    self.request_redraw();
                }
                Key::Named(NamedKey::Home) => {
                    self.scroll_y = 0.0;
                    self.request_redraw();
                }
                Key::Named(NamedKey::F12) => {
                    self.navigate("about:source");
                }
                Key::Named(NamedKey::F3) => {
                    if self.find_bar_visible && !self.find_matches.is_empty() {
                        self.find_current = (self.find_current + 1) % self.find_matches.len();
                        self.scroll_to_find_match();
                    }
                }
                Key::Character(ch)
                    if self.modifiers.shift_key()
                        && (ch.eq_ignore_ascii_case("f3") || ch == "F3") =>
                {
                    if self.find_bar_visible && !self.find_matches.is_empty() {
                        self.find_current = if self.find_current == 0 {
                            self.find_matches.len() - 1
                        } else {
                            self.find_current - 1
                        };
                        self.scroll_to_find_match();
                    }
                }
                Key::Character(ch)
                    if self.modifiers.control_key()
                        && ch.eq_ignore_ascii_case("f")
                        && !self.modifiers.shift_key() =>
                {
                    self.find_bar_visible = true;
                    let selected = self.selection.text.trim();
                    if !selected.is_empty() && selected.chars().count() <= 120 {
                        self.find_query = selected.to_string();
                        self.selection.clear();
                    }
                    self.find_all_selected = true;
                    self.find_select_start = 0;
                    self.find_select_end = self.find_query.chars().count();
                    self.find_cursor_pos = self.find_select_end;
                    self.find_cursor_blink_start = Instant::now();
                    self.find_cursor_blink_phase = true;
                    self.request_redraw();
                    self.update_find_matches();
                    return;
                }
                Key::Character(ch) if self.modifiers.control_key() && ch == "g" => {
                    if self.find_bar_visible && !self.find_matches.is_empty() {
                        self.find_current = (self.find_current + 1) % self.find_matches.len();
                        self.scroll_to_find_match();
                    }
                }
                Key::Character(ch)
                    if self.modifiers.control_key()
                        && self.modifiers.shift_key()
                        && ch.eq_ignore_ascii_case("g") =>
                {
                    if self.find_bar_visible && !self.find_matches.is_empty() {
                        self.find_current = if self.find_current == 0 {
                            self.find_matches.len() - 1
                        } else {
                            self.find_current - 1
                        };
                        self.scroll_to_find_match();
                    }
                }
                _ => {}
            }
            return;
        }

        // Find bar keyboard handling
        if self.find_bar_visible {
            match &event.logical_key {
                Key::Named(NamedKey::Escape) => {
                    self.close_find_bar();
                    return;
                }
                Key::Named(NamedKey::Enter) => {
                    if self.find_query.is_empty() {
                        self.close_find_bar();
                    } else if !self.find_matches.is_empty() {
                        // Shift+Enter moves to the previous match.
                        if self.modifiers.shift_key() {
                            self.find_current = if self.find_current == 0 {
                                self.find_matches.len() - 1
                            } else {
                                self.find_current - 1
                            };
                        } else {
                            self.find_current = (self.find_current + 1) % self.find_matches.len();
                        }
                        self.scroll_to_find_match();
                    }
                    return;
                }
                Key::Named(NamedKey::F3) => {
                    if !self.find_matches.is_empty() {
                        if self.modifiers.shift_key() {
                            self.find_current = if self.find_current == 0 {
                                self.find_matches.len() - 1
                            } else {
                                self.find_current - 1
                            };
                        } else {
                            self.find_current = (self.find_current + 1) % self.find_matches.len();
                        }
                        self.scroll_to_find_match();
                    }
                    return;
                }
                Key::Named(NamedKey::ArrowDown) => {
                    if !self.find_matches.is_empty() {
                        self.find_current = (self.find_current + 1) % self.find_matches.len();
                        self.scroll_to_find_match();
                    }
                    return;
                }
                Key::Named(NamedKey::ArrowUp) => {
                    if !self.find_matches.is_empty() {
                        self.find_current = if self.find_current == 0 {
                            self.find_matches.len() - 1
                        } else {
                            self.find_current - 1
                        };
                        self.scroll_to_find_match();
                    }
                    return;
                }
                Key::Named(NamedKey::Backspace) => {
                    let chars: Vec<char> = self.find_query.chars().collect();
                    let len = chars.len();
                    if self.find_all_selected {
                        self.find_query.clear();
                        self.find_cursor_pos = 0;
                        self.find_all_selected = false;
                        self.find_select_start = 0;
                        self.find_select_end = 0;
                        self.update_find_matches();
                        self.request_redraw();
                    } else if self.find_select_start != self.find_select_end {
                        let start = self.find_select_start.min(self.find_select_end);
                        let end = self.find_select_start.max(self.find_select_end).min(len);
                        let mut chars = chars;
                        chars.drain(start..end);
                        self.find_query = chars.into_iter().collect();
                        self.find_cursor_pos = start.min(self.find_query.chars().count());
                        self.find_select_start = self.find_cursor_pos;
                        self.find_select_end = self.find_cursor_pos;
                        self.update_find_matches();
                        self.request_redraw();
                    } else if (self.modifiers.control_key() || self.modifiers.super_key())
                        && self.find_cursor_pos > 0
                    {
                        let new_pos = Self::prev_word_boundary(&chars, self.find_cursor_pos);
                        if new_pos < self.find_cursor_pos {
                            let mut chars = chars;
                            chars.drain(new_pos..self.find_cursor_pos);
                            self.find_query = chars.into_iter().collect();
                        }
                        self.find_cursor_pos = new_pos;
                        self.find_all_selected = false;
                        self.find_select_start = new_pos;
                        self.find_select_end = new_pos;
                        self.update_find_matches();
                        self.request_redraw();
                    } else if self.find_cursor_pos > 0 {
                        let mut chars = chars;
                        chars.remove(self.find_cursor_pos - 1);
                        self.find_query = chars.into_iter().collect();
                        self.find_cursor_pos -= 1;
                        self.find_select_start = self.find_cursor_pos;
                        self.find_select_end = self.find_cursor_pos;
                        self.update_find_matches();
                        self.request_redraw();
                    }
                    return;
                }
                Key::Character(ch)
                    if (self.modifiers.control_key() || self.modifiers.super_key())
                        && ch.eq_ignore_ascii_case("h") =>
                {
                    self.find_query.clear();
                    self.find_cursor_pos = 0;
                    self.find_all_selected = false;
                    self.find_select_start = 0;
                    self.find_select_end = 0;
                    self.update_find_matches();
                    self.request_redraw();
                    return;
                }
                Key::Character(ch)
                    if (self.modifiers.control_key() || self.modifiers.super_key())
                        && ch.eq_ignore_ascii_case("w") =>
                {
                    let chars: Vec<char> = self.find_query.chars().collect();
                    let pos = self.find_cursor_pos.min(chars.len());
                    let start = if pos == 0 {
                        0
                    } else {
                        let mut i = pos;
                        while i > 0 && chars[i - 1].is_whitespace() {
                            i -= 1;
                        }
                        while i > 0 && !chars[i - 1].is_whitespace() {
                            i -= 1;
                        }
                        i
                    };
                    if start < pos {
                        let mut chars = chars;
                        chars.drain(start..pos);
                        self.find_query = chars.into_iter().collect();
                    }
                    self.find_cursor_pos = start;
                    self.find_all_selected = false;
                    self.find_select_start = start;
                    self.find_select_end = start;
                    self.update_find_matches();
                    self.request_redraw();
                    return;
                }
                Key::Named(NamedKey::Delete) => {
                    let chars: Vec<char> = self.find_query.chars().collect();
                    let len = chars.len();
                    if self.find_all_selected {
                        self.find_query.clear();
                        self.find_cursor_pos = 0;
                        self.find_all_selected = false;
                        self.find_select_start = 0;
                        self.find_select_end = 0;
                        self.update_find_matches();
                        self.request_redraw();
                    } else if self.find_select_start != self.find_select_end {
                        let start = self.find_select_start.min(self.find_select_end);
                        let end = self.find_select_start.max(self.find_select_end).min(len);
                        let mut chars = chars;
                        chars.drain(start..end);
                        self.find_query = chars.into_iter().collect();
                        self.find_cursor_pos = start.min(self.find_query.chars().count());
                        self.find_select_start = self.find_cursor_pos;
                        self.find_select_end = self.find_cursor_pos;
                        self.update_find_matches();
                        self.request_redraw();
                    } else if self.find_cursor_pos < len {
                        let mut chars = chars;
                        chars.remove(self.find_cursor_pos);
                        self.find_query = chars.into_iter().collect();
                        self.find_select_start = self.find_cursor_pos;
                        self.find_select_end = self.find_cursor_pos;
                        self.update_find_matches();
                        self.request_redraw();
                    }
                    return;
                }
                Key::Named(NamedKey::ArrowLeft) => {
                    let len = self.find_query.chars().count();
                    let shift = self.modifiers.shift_key();
                    if self.find_all_selected {
                        self.find_all_selected = false;
                        self.find_cursor_pos = len;
                        self.find_select_start = len;
                        self.find_select_end = len;
                    }
                    if shift {
                        if self.find_select_start == self.find_select_end {
                            self.find_select_start = self.find_cursor_pos;
                            self.find_select_end = self.find_cursor_pos;
                        }
                        if self.find_cursor_pos > 0 {
                            self.find_cursor_pos -= 1;
                            self.find_select_end = self.find_cursor_pos;
                            self.find_cursor_blink_start = Instant::now();
                            self.find_cursor_blink_phase = true;
                            self.request_redraw();
                        }
                    } else {
                        self.find_select_start = 0;
                        self.find_select_end = 0;
                        if self.find_cursor_pos > 0 {
                            self.find_cursor_pos -= 1;
                            self.find_cursor_blink_start = Instant::now();
                            self.find_cursor_blink_phase = true;
                            self.request_redraw();
                        }
                    }
                    return;
                }
                Key::Named(NamedKey::ArrowRight) => {
                    let len = self.find_query.chars().count();
                    let shift = self.modifiers.shift_key();
                    if self.find_all_selected {
                        self.find_all_selected = false;
                        self.find_cursor_pos = 0;
                        self.find_select_start = 0;
                        self.find_select_end = 0;
                    }
                    if shift {
                        if self.find_select_start == self.find_select_end {
                            self.find_select_start = self.find_cursor_pos;
                            self.find_select_end = self.find_cursor_pos;
                        }
                        if self.find_cursor_pos < len {
                            self.find_cursor_pos += 1;
                            self.find_select_end = self.find_cursor_pos;
                            self.find_cursor_blink_start = Instant::now();
                            self.find_cursor_blink_phase = true;
                            self.request_redraw();
                        }
                    } else {
                        self.find_select_start = 0;
                        self.find_select_end = 0;
                        if self.find_cursor_pos < len {
                            self.find_cursor_pos += 1;
                            self.find_cursor_blink_start = Instant::now();
                            self.find_cursor_blink_phase = true;
                            self.request_redraw();
                        }
                    }
                    return;
                }
                Key::Named(NamedKey::Home) => {
                    let len = self.find_query.chars().count();
                    let shift = self.modifiers.shift_key();
                    if self.find_all_selected {
                        self.find_all_selected = false;
                        self.find_select_start = len;
                        self.find_select_end = len;
                    }
                    if shift {
                        if self.find_select_start == self.find_select_end {
                            self.find_select_start = self.find_cursor_pos;
                            self.find_select_end = self.find_cursor_pos;
                        }
                        self.find_select_end = 0;
                        self.find_cursor_pos = 0;
                    } else {
                        self.find_select_start = 0;
                        self.find_select_end = 0;
                        self.find_cursor_pos = 0;
                    }
                    self.find_cursor_blink_start = Instant::now();
                    self.find_cursor_blink_phase = true;
                    self.request_redraw();
                    return;
                }
                Key::Named(NamedKey::End) => {
                    let len = self.find_query.chars().count();
                    let shift = self.modifiers.shift_key();
                    if self.find_all_selected {
                        self.find_all_selected = false;
                        self.find_select_start = 0;
                        self.find_select_end = 0;
                    }
                    if shift {
                        if self.find_select_start == self.find_select_end {
                            self.find_select_start = self.find_cursor_pos;
                            self.find_select_end = self.find_cursor_pos;
                        }
                        self.find_select_end = len;
                        self.find_cursor_pos = len;
                    } else {
                        self.find_select_start = 0;
                        self.find_select_end = 0;
                        self.find_cursor_pos = len;
                    }
                    self.find_cursor_blink_start = Instant::now();
                    self.find_cursor_blink_phase = true;
                    self.request_redraw();
                    return;
                }
                Key::Character(ch)
                    if (self.modifiers.control_key() || self.modifiers.super_key())
                        && ch.eq_ignore_ascii_case("a") =>
                {
                    self.find_all_selected = true;
                    self.find_cursor_pos = self.find_query.chars().count();
                    self.find_select_start = 0;
                    self.find_select_end = self.find_cursor_pos;
                    self.find_cursor_blink_start = Instant::now();
                    self.find_cursor_blink_phase = true;
                    self.request_redraw();
                    return;
                }
                Key::Character(ch)
                    if (self.modifiers.control_key() || self.modifiers.super_key())
                        && ch.eq_ignore_ascii_case("c") =>
                {
                    let selected = if self.find_all_selected {
                        self.find_query.clone()
                    } else {
                        let chars: Vec<char> = self.find_query.chars().collect();
                        let start = self.find_select_start.min(self.find_select_end);
                        let end = self
                            .find_select_start
                            .max(self.find_select_end)
                            .min(chars.len());
                        chars[start..end].iter().collect()
                    };
                    if let Some(cb) = self.clipboard.as_mut() {
                        let _ = cb.set_text(selected);
                    }
                    return;
                }
                Key::Character(ch)
                    if (self.modifiers.control_key() || self.modifiers.super_key())
                        && ch.eq_ignore_ascii_case("v") =>
                {
                    if let Some(text) = self.clipboard.as_mut().and_then(|cb| cb.get_text().ok()) {
                        let chars: Vec<char> = self.find_query.chars().collect();
                        let len = chars.len();
                        let start = if self.find_all_selected {
                            0
                        } else {
                            self.find_select_start.min(self.find_select_end)
                        };
                        let end = if self.find_all_selected {
                            len
                        } else {
                            self.find_select_start.max(self.find_select_end).min(len)
                        };
                        let mut new_chars = chars[..start].to_vec();
                        new_chars.extend(text.chars().filter(|c| *c >= ' ' && *c != '\x7f'));
                        new_chars.extend(&chars[end..]);
                        self.find_query = new_chars.into_iter().collect();
                        self.find_cursor_pos =
                            start + text.chars().filter(|c| *c >= ' ' && *c != '\x7f').count();
                        self.find_all_selected = false;
                        self.find_select_start = self.find_cursor_pos;
                        self.find_select_end = self.find_cursor_pos;
                        self.update_find_matches();
                        self.request_redraw();
                    }
                    return;
                }
                Key::Character(ch)
                    if (self.modifiers.control_key() || self.modifiers.super_key())
                        && ch.eq_ignore_ascii_case("x") =>
                {
                    let chars: Vec<char> = self.find_query.chars().collect();
                    let len = chars.len();
                    let start = if self.find_all_selected {
                        0
                    } else {
                        self.find_select_start.min(self.find_select_end)
                    };
                    let end = if self.find_all_selected {
                        len
                    } else {
                        self.find_select_start.max(self.find_select_end).min(len)
                    };
                    let selected: String = chars[start..end].iter().collect();
                    if let Some(cb) = self.clipboard.as_mut() {
                        let _ = cb.set_text(selected);
                    }
                    let mut new_chars = chars[..start].to_vec();
                    new_chars.extend(&chars[end..]);
                    self.find_query = new_chars.into_iter().collect();
                    self.find_cursor_pos = start;
                    self.find_all_selected = false;
                    self.find_select_start = self.find_cursor_pos;
                    self.find_select_end = self.find_cursor_pos;
                    self.update_find_matches();
                    self.request_redraw();
                    return;
                }
                Key::Character(ch)
                    if !self.modifiers.control_key() && !self.modifiers.super_key() =>
                {
                    if self.find_all_selected {
                        self.find_query.clear();
                        self.find_cursor_pos = 0;
                        self.find_all_selected = false;
                        self.find_select_start = 0;
                        self.find_select_end = 0;
                    } else if self.find_select_start != self.find_select_end {
                        let chars: Vec<char> = self.find_query.chars().collect();
                        let start = self.find_select_start.min(self.find_select_end);
                        let end = self
                            .find_select_start
                            .max(self.find_select_end)
                            .min(chars.len());
                        let mut chars = chars;
                        chars.drain(start..end);
                        self.find_query = chars.into_iter().collect();
                        self.find_cursor_pos = start.min(self.find_query.chars().count());
                        self.find_select_start = self.find_cursor_pos;
                        self.find_select_end = self.find_cursor_pos;
                    }
                    for c in ch.chars() {
                        if c >= ' ' && c != '\x7f' {
                            let byte_pos = self
                                .find_query
                                .char_indices()
                                .nth(self.find_cursor_pos)
                                .map(|(i, _)| i)
                                .unwrap_or(self.find_query.len());
                            self.find_query.insert(byte_pos, c);
                            self.find_cursor_pos += 1;
                        }
                    }
                    self.find_select_start = self.find_cursor_pos;
                    self.find_select_end = self.find_cursor_pos;
                    self.update_find_matches();
                    self.request_redraw();
                    return;
                }
                _ => {}
            }
        }

        // Address bar keyboard handling
        match &event.logical_key {
            Key::Named(NamedKey::Enter) => {
                if let Some(idx) = self.address_suggestion_index {
                    if idx < self.address_suggestions.len() {
                        let url = self.address_suggestions[idx].url.clone();
                        self.address_focused = false;
                        self.address_all_selected = false;
                        self.address_select_start = 0;
                        self.address_select_end = 0;
                        self.address_suggestions.clear();
                        self.address_suggestion_index = None;
                        self.navigate(&url);
                        return;
                    }
                }
                let resolved = resolve_search_or_url(&self.settings, &self.address_text);
                self.address_focused = false;
                self.address_all_selected = false;
                self.address_select_start = 0;
                self.address_select_end = 0;
                self.address_suggestions.clear();
                self.address_suggestion_index = None;
                self.navigate(&resolved);
            }
            Key::Named(NamedKey::Backspace) => {
                if self.address_all_selected {
                    self.address_text.clear();
                    self.cursor_pos = 0;
                    self.address_all_selected = false;
                    self.address_select_start = 0;
                    self.address_select_end = 0;
                    self.request_redraw();
                } else if self.address_select_start != self.address_select_end {
                    let start = self.address_select_start.min(self.address_select_end);
                    let end = self.address_select_start.max(self.address_select_end);
                    let mut chars: Vec<char> = self.address_text.chars().collect();
                    chars.drain(start..end);
                    self.address_text = chars.into_iter().collect();
                    self.cursor_pos = start;
                    self.address_select_start = start;
                    self.address_select_end = start;
                    self.request_redraw();
                } else if self.modifiers.control_key() || self.modifiers.super_key() {
                    let chars: Vec<char> = self.address_text.chars().collect();
                    let new_pos = Self::prev_word_boundary(&chars, self.cursor_pos);
                    if new_pos < self.cursor_pos {
                        let mut chars = chars;
                        chars.drain(new_pos..self.cursor_pos);
                        self.address_text = chars.into_iter().collect();
                        self.cursor_pos = new_pos;
                    }
                    self.request_redraw();
                } else if self.cursor_pos > 0 {
                    let mut chars: Vec<char> = self.address_text.chars().collect();
                    chars.remove(self.cursor_pos - 1);
                    self.address_text = chars.into_iter().collect();
                    self.cursor_pos -= 1;
                    self.request_redraw();
                }
            }
            Key::Named(NamedKey::Delete) => {
                if self.address_all_selected {
                    self.address_text.clear();
                    self.cursor_pos = 0;
                    self.address_all_selected = false;
                    self.address_select_start = 0;
                    self.address_select_end = 0;
                    self.request_redraw();
                } else if self.address_select_start != self.address_select_end {
                    let start = self.address_select_start.min(self.address_select_end);
                    let end = self.address_select_start.max(self.address_select_end);
                    let mut chars: Vec<char> = self.address_text.chars().collect();
                    chars.drain(start..end);
                    self.address_text = chars.into_iter().collect();
                    self.cursor_pos = start;
                    self.address_select_start = start;
                    self.address_select_end = start;
                    self.request_redraw();
                } else if self.modifiers.control_key() || self.modifiers.super_key() {
                    let chars: Vec<char> = self.address_text.chars().collect();
                    let end = Self::next_word_boundary(&chars, self.cursor_pos);
                    if end > self.cursor_pos {
                        let mut chars = chars;
                        chars.drain(self.cursor_pos..end);
                        self.address_text = chars.into_iter().collect();
                    }
                    self.request_redraw();
                } else if self.cursor_pos < self.address_text.len() {
                    let mut chars: Vec<char> = self.address_text.chars().collect();
                    chars.remove(self.cursor_pos);
                    self.address_text = chars.into_iter().collect();
                    self.request_redraw();
                }
            }
            Key::Named(NamedKey::ArrowLeft) if self.modifiers.shift_key() => {
                if self.address_select_start == self.address_select_end {
                    self.address_select_start = self.cursor_pos;
                }
                self.address_select_end = self.address_select_end.saturating_sub(1);
                self.cursor_pos = self.address_select_end;
                self.address_all_selected = false;
                self.request_redraw();
            }
            Key::Named(NamedKey::ArrowRight) if self.modifiers.shift_key() => {
                if self.address_select_start == self.address_select_end {
                    self.address_select_start = self.cursor_pos;
                }
                self.address_select_end =
                    (self.address_select_end + 1).min(self.address_text.len());
                self.cursor_pos = self.address_select_end;
                self.address_all_selected = false;
                self.request_redraw();
            }
            Key::Named(NamedKey::Home) if self.modifiers.shift_key() => {
                if self.address_select_start == self.address_select_end {
                    self.address_select_start = self.cursor_pos;
                }
                self.address_select_end = 0;
                self.cursor_pos = 0;
                self.address_all_selected = false;
                self.request_redraw();
            }
            Key::Named(NamedKey::End) if self.modifiers.shift_key() => {
                if self.address_select_start == self.address_select_end {
                    self.address_select_start = self.cursor_pos;
                }
                self.address_select_end = self.address_text.len();
                self.cursor_pos = self.address_text.len();
                self.address_all_selected = false;
                self.request_redraw();
            }
            Key::Named(NamedKey::ArrowDown) => {
                if !self.address_suggestions.is_empty() {
                    self.address_suggestion_index = match self.address_suggestion_index {
                        Some(i) => Some((i + 1).min(self.address_suggestions.len() - 1)),
                        None => Some(0),
                    };
                }
                self.request_redraw();
            }
            Key::Named(NamedKey::ArrowUp) => {
                if let Some(i) = self.address_suggestion_index {
                    self.address_suggestion_index = if i == 0 { None } else { Some(i - 1) };
                }
                self.request_redraw();
            }
            Key::Named(NamedKey::ArrowLeft) => {
                self.address_all_selected = false;
                self.address_select_start = 0;
                self.address_select_end = 0;
                if self.cursor_pos > 0 {
                    self.cursor_pos -= 1;
                    self.request_redraw();
                }
            }
            Key::Named(NamedKey::ArrowRight) => {
                self.address_all_selected = false;
                self.address_select_start = 0;
                self.address_select_end = 0;
                if self.cursor_pos < self.address_text.len() {
                    self.cursor_pos += 1;
                    self.request_redraw();
                }
            }
            Key::Named(NamedKey::Home) => {
                self.address_all_selected = false;
                self.address_select_start = 0;
                self.address_select_end = 0;
                self.cursor_pos = 0;
                self.request_redraw();
            }
            Key::Named(NamedKey::End) => {
                self.address_all_selected = false;
                self.address_select_start = 0;
                self.address_select_end = 0;
                self.cursor_pos = self.address_text.len();
                self.request_redraw();
            }
            Key::Named(NamedKey::Escape) => {
                self.address_text = self.current_url.clone();
                self.cursor_pos = self.address_text.len();
                self.address_focused = false;
                self.address_all_selected = false;
                self.address_select_start = 0;
                self.address_select_end = 0;
                self.request_redraw();
            }
            Key::Character(ref ch)
                if self.address_focused
                    && (self.modifiers.control_key() || self.modifiers.super_key())
                    && self.modifiers.shift_key()
                    && ch.eq_ignore_ascii_case("v") =>
            {
                // Paste and go: paste clipboard into the address bar and navigate.
                let pasted = self.clipboard.as_mut().and_then(|cb| cb.get_text().ok());
                if let Some(text) = pasted {
                    let text = text.trim().to_string();
                    if !text.is_empty() {
                        self.address_text = text.clone();
                        self.cursor_pos = self.address_text.len();
                        self.address_all_selected = false;
                        self.address_select_start = 0;
                        self.address_select_end = 0;
                        self.address_suggestions.clear();
                        self.address_suggestion_index = None;
                        let resolved = resolve_search_or_url(&self.settings, &self.address_text);
                        self.address_focused = false;
                        self.navigate(&resolved);
                    }
                }
                return;
            }
            Key::Character(ref ch)
                if self.modifiers.control_key() || self.modifiers.super_key() =>
            {
                let lower = ch.to_lowercase();
                match lower.as_str() {
                    "a" => {
                        self.address_all_selected = true;
                        self.address_select_start = 0;
                        self.address_select_end = self.address_text.len();
                        self.cursor_pos = self.address_text.len();
                        self.request_redraw();
                    }
                    "c" => {
                        if self.address_focused && self.address_all_selected {
                            let to_copy = self.address_text.clone();
                            if let Some(cb) = self.clipboard.as_mut() {
                                let _ = cb.set_text(to_copy);
                            }
                            self.address_copy_hint_until =
                                Some(Instant::now() + Duration::from_millis(1500));
                            self.request_redraw();
                        } else if !self.selection.text.is_empty() {
                            let to_copy = self.selection.text.clone();
                            if let Some(cb) = self.clipboard.as_mut() {
                                let _ = cb.set_text(to_copy);
                            }
                            self.button_hint = Some("Copied selection".to_string());
                            self.request_redraw();
                        }
                    }
                    "x" => {
                        if self.address_all_selected {
                            let to_copy = self.address_text.clone();
                            if let Some(cb) = self.clipboard.as_mut() {
                                let _ = cb.set_text(to_copy);
                            }
                            self.address_text.clear();
                            self.cursor_pos = 0;
                            self.address_all_selected = false;
                            self.request_redraw();
                        }
                    }
                    "v" => {
                        let pasted = self.clipboard.as_mut().and_then(|cb| cb.get_text().ok());
                        if let Some(text) = pasted {
                            if self.address_all_selected {
                                self.address_text.clear();
                                self.cursor_pos = 0;
                                self.address_all_selected = false;
                            }
                            for c in text.chars() {
                                if c >= ' ' && c != '\x7f' {
                                    self.address_text.insert(self.cursor_pos, c);
                                    self.cursor_pos += 1;
                                }
                            }
                            self.request_redraw();
                        }
                    }
                    _ => {}
                }
            }
            Key::Character(ref ch) if self.modifiers.is_empty() => {
                if self.address_all_selected {
                    self.address_text.clear();
                    self.cursor_pos = 0;
                    self.address_all_selected = false;
                } else if self.address_select_start != self.address_select_end {
                    let start = self.address_select_start.min(self.address_select_end);
                    let end = self.address_select_start.max(self.address_select_end);
                    let mut chars: Vec<char> = self.address_text.chars().collect();
                    chars.drain(start..end);
                    self.address_text = chars.into_iter().collect();
                    self.cursor_pos = start;
                }
                for c in ch.chars() {
                    if c >= ' ' && c != '\x7f' {
                        self.address_text.insert(self.cursor_pos, c);
                        self.cursor_pos += 1;
                    }
                }
                self.address_select_start = self.cursor_pos;
                self.address_select_end = self.cursor_pos;
                self.request_redraw();
            }
            _ => {}
        }
    }

    fn handle_scroll(&mut self, delta_y: f32) {
        self.scroll_y = (self.scroll_y - delta_y * 30.0).clamp(0.0, self.max_scroll_y);
        self.request_redraw();
    }

    /// Return the flat box that encloses the given page-local point, preferring
    /// interactive controls and links over plain containers.
    fn flat_box_at(&self, page_x: f32, page_y: f32) -> Option<&incognidium_layout::FlatBox> {
        let mut best: Option<&incognidium_layout::FlatBox> = None;
        for fbox in &self.flat_boxes {
            let hit = page_x >= fbox.x
                && page_x <= fbox.x + fbox.width
                && page_y >= fbox.y
                && page_y <= fbox.y + fbox.height;
            if !hit {
                continue;
            }
            let interactive = fbox.input_type.is_some()
                || fbox
                    .link_href
                    .as_deref()
                    .map(|s| !s.is_empty())
                    .unwrap_or(false);
            let replace = match best {
                None => true,
                Some(b) if interactive && b.input_type.is_none() && b.link_href.is_none() => true,
                _ => false,
            };
            if replace {
                best = Some(fbox);
            }
        }
        best
    }

    /// Scan every flat box that contains the given page-local point and return
    /// the first non-empty link href. This catches cases where the best hit box
    /// is a non-link container (e.g. `<li>` padding around an `<a>`) but a
    /// child or nearby inline link box at the same coordinate does carry a href.
    fn find_link_href_at(&self, page_x: f32, page_y: f32) -> Option<String> {
        for fbox in &self.flat_boxes {
            let hit = page_x >= fbox.x
                && page_x <= fbox.x + fbox.width
                && page_y >= fbox.y
                && page_y <= fbox.y + fbox.height;
            if hit {
                if let Some(ref href) = fbox.link_href {
                    if !href.is_empty() {
                        return Some(href.clone());
                    }
                }
            }
        }
        None
    }

    fn hover_status_text(&self, page_x: f32, page_y: f32) -> Option<String> {
        if let Some(fbox) = self.flat_box_at(page_x, page_y) {
            if let Some(ref href) = fbox.link_href {
                if !href.is_empty() {
                    return match resolve_url(&self.current_url, href) {
                        Ok(u) => Some(u),
                        Err(_) => Some(href.clone()),
                    };
                }
            }
        }
        if let Some(href) = self.find_link_href_at(page_x, page_y) {
            if !href.is_empty() {
                return match resolve_url(&self.current_url, &href) {
                    Ok(u) => Some(u),
                    Err(_) => Some(href),
                };
            }
        }
        None
    }

    /// Return the first image flat box under the given page-local point.
    fn image_at(&self, page_x: f32, page_y: f32) -> Option<&incognidium_layout::FlatBox> {
        for fbox in &self.flat_boxes {
            let hit = page_x >= fbox.x
                && page_x <= fbox.x + fbox.width
                && page_y >= fbox.y
                && page_y <= fbox.y + fbox.height;
            if hit
                && fbox
                    .image_src
                    .as_deref()
                    .map(|s| !s.is_empty())
                    .unwrap_or(false)
            {
                return Some(fbox);
            }
        }
        None
    }

    fn find_hover_url(&self, phys_x: f64, phys_y: f64) -> Option<String> {
        let scale = self
            .window
            .as_ref()
            .map(|w| w.scale_factor() as f32)
            .unwrap_or(1.0);
        let x = phys_x as f32 / scale;
        let y = phys_y as f32 / scale;
        let viewport_h = self
            .window
            .as_ref()
            .map(|w| w.inner_size().height as f32 / scale)
            .unwrap_or(600.0)
            - self.content_top_height() as f32
            - self.status_bar_height() as f32;
        let content_top = self.content_top_height() as f32;
        if y < content_top || y > content_top + viewport_h {
            return None;
        }
        let page_y = y - content_top;
        self.hover_status_text(x, page_y)
    }

    fn update_hover(&mut self, phys_x: f64, phys_y: f64) {
        if self.find_bar_visible {
            if let Some(w) = &self.window {
                let scale = w.scale_factor() as f32 * self.zoom_factor;
                let size = w.inner_size();
                let phys_width = size.width as f32;
                let phys_height = size.height as f32;
                let h = 32.0 * scale;
                let pad = 8.0 * scale;
                let bar_w = (320.0 * scale).min(phys_width);
                let x = phys_width - bar_w - pad;
                let y = phys_height - self.status_bar_height() as f32 * scale - h;
                let btn_size = h * 0.55;
                let btn_x = x + bar_w - pad - btn_size;
                let btn_y = y + (h - btn_size) * 0.5;
                let px = phys_x as f32;
                let py = phys_y as f32;
                if px >= btn_x && px <= btn_x + btn_size && py >= btn_y && py <= btn_y + btn_size {
                    w.set_cursor(CursorIcon::Pointer);
                    return;
                }
            }
        }

        let new_hover = self.find_hover_url(phys_x, phys_y);
        let changed = self.hover_url.as_deref() != new_hover.as_deref();
        if changed {
            self.hover_url = new_hover;
            if let Some(w) = &self.window {
                let cursor = if self.hover_url.is_some() {
                    CursorIcon::Pointer
                } else {
                    CursorIcon::Default
                };
                w.set_cursor(cursor);
            }
            self.request_redraw();
        }
    }

    /// Focus or activate the form control at `node_id`.
    ///
    /// - Text/password/textarea inputs become the focused control.
    /// - Button and submit clicks submit the containing form.
    /// - Label clicks focus the associated control.
    fn try_focus_or_submit_form_control(&mut self, node_id: incognidium_dom::NodeId) -> bool {
        let parsed_doc;
        let doc = match &self.js_modified_doc {
            Some(d) => d,
            None => {
                parsed_doc = parse_html(&self.html_content);
                &parsed_doc
            }
        };
        let node = match doc.nodes.get(node_id) {
            Some(n) => n,
            None => return false,
        };
        let el = match &node.data {
            incognidium_dom::NodeData::Element(e) => e,
            _ => return false,
        };

        if el.tag_name == "label" {
            if let Some(for_id) = el
                .get_attr("for")
                .and_then(|v| Self::find_node_by_id_static(doc, v))
            {
                return self.try_focus_or_submit_form_control(for_id);
            }
            return false;
        }

        let is_text_input = el.tag_name == "input"
            && matches!(
                el.get_attr("type").as_deref().unwrap_or("text"),
                "text" | "password" | "email" | "search" | "url" | "tel"
            );
        let is_textarea = el.tag_name == "textarea";

        if is_text_input || is_textarea {
            self.focused_input = Some(node_id);
            let value = input_value(doc, node_id);
            self.input_cursor = value.chars().count();
            self.request_redraw();
            return true;
        }

        let is_button = el.tag_name == "button"
            || (el.tag_name == "input"
                && matches!(
                    el.get_attr("type").as_deref().unwrap_or("submit"),
                    "button" | "submit" | "reset"
                ));

        if is_button {
            if let Some(form_id) = self.find_enclosing_form(node_id) {
                self.submit_dom_form(form_id);
                return true;
            }
        }

        // A click on a non-interactive element inside a link should still
        // follow the link. Try to find an ancestor <a> and navigate to its href.
        if let Some(href) = Self::find_enclosing_link_href(doc, node_id) {
            let resolved = match resolve_url(&self.current_url, &href) {
                Ok(u) => u,
                Err(_) => href,
            };
            self.navigate(&resolved);
            return true;
        }

        false
    }

    fn find_enclosing_link_href(
        doc: &incognidium_dom::Document,
        mut node_id: incognidium_dom::NodeId,
    ) -> Option<String> {
        while let Some(node) = doc.nodes.get(node_id) {
            if let incognidium_dom::NodeData::Element(el) = &node.data {
                if el.tag_name == "a" {
                    if let Some(href) = el.get_attr("href") {
                        return Some(href.to_string());
                    }
                }
            }
            node_id = node.parent?;
        }
        None
    }

    /// Walk up from a flat-box node to find an enclosing `<a href=...>`.
    /// Uses the JS-modified DOM if available; otherwise parses the current HTML.
    fn find_enclosing_link_href_for_click(
        &self,
        node_id: incognidium_dom::NodeId,
    ) -> Option<String> {
        if let Some(doc) = &self.js_modified_doc {
            return Self::find_enclosing_link_href(doc, node_id);
        }
        let doc = parse_html(&self.html_content);
        Self::find_enclosing_link_href(&doc, node_id)
    }

    /// Find the first element in `doc` with `id == target_id`.
    fn find_node_by_id_static(
        doc: &incognidium_dom::Document,
        target_id: &str,
    ) -> Option<incognidium_dom::NodeId> {
        for (id, node) in doc.nodes.iter().enumerate() {
            if let incognidium_dom::NodeData::Element(el) = &node.data {
                if el.get_attr("id").as_deref() == Some(target_id) {
                    return Some(id);
                }
            }
        }
        None
    }

    /// Walk up the DOM from `node_id` to find the nearest ancestor `<form>`.
    fn find_enclosing_form(
        &self,
        node_id: incognidium_dom::NodeId,
    ) -> Option<incognidium_dom::NodeId> {
        let doc = self.js_modified_doc.as_ref()?;
        let mut current = node_id;
        while let Some(node) = doc.nodes.get(current) {
            if let incognidium_dom::NodeData::Element(el) = &node.data {
                if el.tag_name == "form" {
                    return Some(current);
                }
            }
            let parent = node.parent?;
            if parent == current {
                break;
            }
            current = parent;
        }
        None
    }

    /// Build a `FormSubmission` from a `\u003cform\u003e` element in the live DOM and
    /// submit it through the shared network path.
    fn submit_dom_form(&mut self, form_id: incognidium_dom::NodeId) {
        let doc = match &self.js_modified_doc {
            Some(d) => d,
            None => return,
        };
        let (action, method) = match doc.nodes.get(form_id) {
            Some(n) => match &n.data {
                incognidium_dom::NodeData::Element(el) => (
                    el.get_attr("action").unwrap_or("").to_string(),
                    el.get_attr("method").unwrap_or("get").to_string(),
                ),
                _ => return,
            },
            None => return,
        };

        let mut fields: Vec<(String, String)> = Vec::new();
        collect_form_fields(doc, form_id, &mut fields);

        let submission = FormSubmission {
            action,
            method,
            fields,
        };
        self.submit_form(&submission);
        self.focused_input = None;
    }

    fn refresh_address_suggestions(&mut self) {
        let selected_url = self
            .address_suggestion_index
            .and_then(|i| self.address_suggestions.get(i).map(|s| s.url.clone()));
        self.address_suggestions.clear();
        if !self.address_focused || self.address_text.is_empty() {
            self.address_suggestion_index = None;
            return;
        }
        let query_lower = self.address_text.to_lowercase();
        let trimmed = self.address_text.trim();
        let looks_like_url = trimmed.starts_with("about:")
            || trimmed.starts_with("http://")
            || trimmed.starts_with("https://")
            || trimmed.starts_with("file://")
            || (!trimmed.contains(' ')
                && (trimmed.contains('.') || trimmed.eq_ignore_ascii_case("localhost")));
        let mut seen = std::collections::HashSet::new();
        let mut results = Vec::new();
        if !looks_like_url {
            let search_url = resolve_search_or_url(&self.settings, &self.address_text);
            let display_query = if trimmed.len() > 40 {
                format!("{}…", &trimmed[..39])
            } else {
                trimmed.to_string()
            };
            results.push(AddressSuggestion {
                title: format!("Search for {}", display_query),
                url: search_url.clone(),
            });
            seen.insert(search_url);
        }
        for b in &self.bookmarks {
            let matches = b.url.to_lowercase().contains(&query_lower)
                || b.title.to_lowercase().contains(&query_lower);
            if matches && seen.insert(b.url.clone()) {
                results.push(AddressSuggestion {
                    title: b.title.clone(),
                    url: b.url.clone(),
                });
            }
        }
        for h in &self.history_entries {
            let matches = h.url.to_lowercase().contains(&query_lower)
                || h.title.to_lowercase().contains(&query_lower);
            if matches && seen.insert(h.url.clone()) {
                results.push(AddressSuggestion {
                    title: h.title.clone(),
                    url: h.url.clone(),
                });
            }
        }
        const MAX_SUGGESTIONS: usize = 6;
        results.truncate(MAX_SUGGESTIONS);
        self.address_suggestions = results;
        self.address_suggestion_index =
            selected_url.and_then(|url| self.address_suggestions.iter().position(|s| s.url == url));
    }

    fn address_suggestion_dropdown_rect(
        address_focused: bool,
        address_suggestions: &[AddressSuggestion],
        scale: f32,
        phys_width: u32,
    ) -> Option<(f32, f32, f32, f32)> {
        if !address_focused || address_suggestions.is_empty() {
            return None;
        }
        let dw = phys_width as f32 - ADDR_BAR_LEFT * scale - ADDR_BAR_RIGHT_MARGIN * scale;
        let dx = ADDR_BAR_LEFT * scale;
        let dy = (MENU_BAR_HEIGHT as f32 + ADDR_BAR_TOP + ADDR_BAR_HEIGHT + 4.0) * scale;
        let item_h = 24.0 * scale;
        let pad = 4.0 * scale;
        let dh = address_suggestions.len() as f32 * item_h + pad * 2.0;
        Some((dx, dy, dw, dh))
    }

    fn draw_address_suggestions(
        pixmap: &mut Pixmap,
        scale: f32,
        phys_width: u32,
        phys_cursor_x: f32,
        phys_cursor_y: f32,
        address_focused: &bool,
        address_suggestions: &[AddressSuggestion],
        address_suggestion_index: Option<usize>,
        theme: &Theme,
    ) -> Option<usize> {
        let Some((dx, dy, dw, dh)) = Self::address_suggestion_dropdown_rect(
            *address_focused,
            address_suggestions,
            scale,
            phys_width,
        ) else {
            return None;
        };
        let item_h = 24.0 * scale;
        let pad = 8.0 * scale;
        let gap = 12.0 * scale;
        let bg = theme.dropdown_bg;
        let border = theme.dropdown_border;
        let fg = theme.chrome_fg;
        let muted = theme.button_disabled;
        let hover_bg = theme.dropdown_hover_bg;
        let hover_fg = theme.dropdown_hover_fg;

        draw_rounded_rect(pixmap, dx, dy, dw, dh, 6.0 * scale, bg.0, bg.1, bg.2);
        draw_rounded_rect_stroke(
            pixmap,
            dx,
            dy,
            dw,
            dh,
            6.0 * scale,
            1.0,
            border.0,
            border.1,
            border.2,
        );

        let hover_idx = if phys_cursor_x >= dx
            && phys_cursor_x <= dx + dw
            && phys_cursor_y >= dy
            && phys_cursor_y <= dy + dh
        {
            let rel_y = phys_cursor_y - dy;
            let idx = (rel_y / item_h).floor() as usize;
            if idx < address_suggestions.len() {
                Some(idx)
            } else {
                None
            }
        } else {
            None
        };
        let effective = hover_idx.or(address_suggestion_index);

        for (i, sug) in address_suggestions.iter().enumerate() {
            let iy = dy + i as f32 * item_h;
            let hovered = effective == Some(i);
            if hovered {
                draw_rounded_rect(
                    pixmap,
                    dx + 2.0 * scale,
                    iy,
                    dw - 4.0 * scale,
                    item_h,
                    3.0 * scale,
                    hover_bg.0,
                    hover_bg.1,
                    hover_bg.2,
                );
            }

            let url_scale = 0.75 * scale;
            let display_url = if sug.url.len() > 120 {
                format!("{}…", &sug.url[..119])
            } else {
                sug.url.clone()
            };
            let url_w = measure_toolbar_text(&display_url, url_scale);
            let max_title_w = (dw - pad * 2.0 - gap - url_w).max(0.0);

            let title = if sug.title.is_empty() {
                &sug.url
            } else {
                &sug.title
            };
            let mut display_title = title.to_string();
            while measure_toolbar_text(&display_title, scale) > max_title_w
                && display_title.len() > 1
            {
                display_title.remove(0);
            }

            let text_y = iy + item_h * 0.65;
            let (r, g, b) = if hovered { hover_fg } else { fg };
            draw_toolbar_text(pixmap, dx + pad, text_y, &display_title, r, g, b, scale);

            let url_x = dx + dw - pad - url_w;
            draw_toolbar_text(
                pixmap,
                url_x,
                text_y,
                &display_url,
                muted.0,
                muted.1,
                muted.2,
                url_scale,
            );

            // Draw a thin separator under every item except the last.
            if i + 1 < address_suggestions.len() {
                let border = theme.toolbar_border;
                draw_rect_alpha(
                    pixmap,
                    dx + 4.0 * scale,
                    iy + item_h - 1.0 * scale,
                    dw - 8.0 * scale,
                    1.0 * scale,
                    (border.0, border.1, border.2, 40),
                );
            }
        }
        return hover_idx;
    }

    fn focus_address_bar(&mut self) {
        self.address_focused = true;
        self.address_all_selected = true;
        self.address_select_start = 0;
        self.address_select_end = 0;
        self.cursor_pos = self.address_text.len();
        self.refresh_address_suggestions();
        self.request_redraw();
    }

    #[rustfmt::skip]
    fn handle_address_bar_click(&mut self, logical_x: f32, logical_y: f32, idx: usize, _scale: f32, window_width: f32) {
        let addr_y = MENU_BAR_HEIGHT as f32 + ADDR_BAR_TOP;
        let addr_w = window_width - ADDR_BAR_LEFT - ADDR_BAR_RIGHT_MARGIN;
        let star_size = ADDR_BAR_STAR_SIZE;
        let star_margin = ADDR_BAR_STAR_MARGIN;
        let clear_size = ADDR_BAR_CLEAR_SIZE;
        let clear_margin = ADDR_BAR_CLEAR_MARGIN;
        let clear_x0 = ADDR_BAR_LEFT + addr_w - star_margin - star_size - clear_margin - clear_size;
        let clear_y0 = addr_y + (ADDR_BAR_HEIGHT - clear_size) / 2.0;
        if self.address_focused
            && !self.address_text.is_empty()
            && logical_x >= clear_x0
            && logical_x <= clear_x0 + clear_size
            && logical_y >= clear_y0
            && logical_y <= clear_y0 + clear_size
        {
            self.address_text.clear();
            self.cursor_pos = 0;
            self.address_select_start = 0;
            self.address_select_end = 0;
            self.address_all_selected = false;
            self.refresh_address_suggestions();
            self.request_redraw();
            return;
        }
        let star_x0 = ADDR_BAR_LEFT + addr_w - star_margin - star_size;
        let star_y0 = addr_y + (ADDR_BAR_HEIGHT - star_size) / 2.0;
        if logical_x >= star_x0
            && logical_x <= star_x0 + star_size
            && logical_y >= star_y0
            && logical_y <= star_y0 + star_size
        {
            self.toggle_bookmark();
            return;
        }

        let now = Instant::now();
        const MULTI_CLICK_MS: u128 = 500;
        const MULTI_CLICK_DIST: f32 = 5.0;
        let dx = logical_x - self.last_address_click_pos.0;
        let dy = logical_y - self.last_address_click_pos.1;
        let elapsed = now.duration_since(self.last_address_click_time).as_millis();
        let within_time = elapsed < MULTI_CLICK_MS;
        let within_dist = (dx * dx + dy * dy).sqrt() < MULTI_CLICK_DIST;

        if self.address_select_start != self.address_select_end && self.mouse_down {
            self.address_focused = true;
            self.address_all_selected = false;
            self.address_click_count = 0;
            self.cursor_pos = idx;
            self.focused_input = None;
            self.refresh_address_suggestions();
            self.last_address_click_time = now;
            self.last_address_click_pos = (logical_x, logical_y);
            self.request_redraw();
            return;
        }

        self.address_focused = true;
        self.focused_input = None;

        if within_time && within_dist {
            self.address_click_count += 1;
        } else {
            self.address_click_count = 1;
            self.last_address_click_pos = (logical_x, logical_y);
        }
        self.last_address_click_time = now;

        match self.address_click_count {
            2 => {
                let (start, end) = address_word_range(&self.address_text, idx);
                self.address_select_start = start;
                self.address_select_end = end;
                self.address_all_selected = false;
                self.cursor_pos = end;
            }
            3 => {
                self.address_select_start = 0;
                self.address_select_end = self.address_text.len();
                self.address_all_selected = true;
                self.cursor_pos = self.address_text.len();
            }
            _ => {
                self.address_select_start = 0;
                self.address_select_end = 0;
                self.address_all_selected = false;
                self.cursor_pos = idx;
            }
        }

        self.refresh_address_suggestions();
        self.request_redraw();
    }

    fn zoom_in(&mut self) {
        self.zoom_factor = (self.zoom_factor + 0.1).min(3.0);
        self.zoom_flash = Some((self.zoom_factor, Instant::now()));
        self.render();
        self.request_redraw();
    }
    fn zoom_out(&mut self) {
        self.zoom_factor = (self.zoom_factor - 0.1).max(0.5);
        self.zoom_flash = Some((self.zoom_factor, Instant::now()));
        self.render();
        self.request_redraw();
    }
    fn zoom_reset(&mut self) {
        self.zoom_factor = 1.0;
        self.zoom_flash = Some((self.zoom_factor, Instant::now()));
        self.render();
        self.request_redraw();
    }

    fn toggle_theme(&mut self) {
        let new_theme = match self.theme.name {
            incognidium_chrome::ThemeName::Light => incognidium_chrome::ThemeName::Dark,
            incognidium_chrome::ThemeName::Dark => incognidium_chrome::ThemeName::System,
            incognidium_chrome::ThemeName::System => incognidium_chrome::ThemeName::Light,
        };
        self.settings.theme = new_theme;
        self.apply_theme();
        if let Err(e) = save_settings(&self.settings) {
            eprintln!("Failed to save theme: {e}");
        }
    }

    /// Resolve the effective theme from settings and the current OS preference.
    fn resolve_theme(&self) -> Theme {
        Theme::from_name(self.settings.theme, self.system_theme_light)
            .with_accent_color(self.settings.accent_color.as_deref())
    }

    fn apply_theme(&mut self) {
        self.theme = self.resolve_theme();
        self.render();
        self.request_redraw();
    }
    fn set_theme_and_reload(&mut self, theme: incognidium_chrome::ThemeName) {
        if self.settings.theme == theme {
            return;
        }
        self.settings.theme = theme;
        self.apply_theme();
        if let Err(e) = save_settings(&self.settings) {
            eprintln!("Failed to save theme: {e}");
        }
        self.reload();
    }

    fn reset_settings(&mut self) {
        if let Err(e) = reset_settings_to_defaults() {
            eprintln!("Failed to reset settings: {e}");
            self.button_hint = Some("Failed to reset settings".to_string());
            self.request_redraw();
            return;
        }
        self.settings = load_settings();
        self.zoom_factor = self.settings.default_zoom;
        self.settings.window_width = None;
        self.settings.window_height = None;
        self.settings.window_x = None;
        self.settings.window_y = None;
        self.settings.is_maximized = None;
        self.settings.is_fullscreen = None;
        self.apply_theme();
        self.navigate("about:settings?reset=1");
    }

    fn selectable_menu_item_indices(items: &[MenuItem<'static>]) -> Vec<usize> {
        items
            .iter()
            .enumerate()
            .filter(|(_, item)| match item {
                MenuItem::Item(_, _, _, disabled, _, _) => !disabled,
                MenuItem::Submenu(_, _, _) => false,
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn next_selectable_menu_item(
        items: &[MenuItem<'static>],
        current: Option<usize>,
        direction: i8,
    ) -> Option<usize> {
        let selectable = Self::selectable_menu_item_indices(items);
        if selectable.is_empty() {
            return None;
        }
        if let Some(cur) = current {
            let pos = selectable.iter().position(|&i| i == cur).unwrap_or(0);
            let next = if direction > 0 {
                (pos + 1) % selectable.len()
            } else {
                pos.checked_sub(1).unwrap_or(selectable.len() - 1)
            };
            Some(selectable[next])
        } else if direction > 0 {
            Some(selectable[0])
        } else {
            Some(*selectable.last().unwrap())
        }
    }

    fn find_menu_item_by_letter(
        items: &[MenuItem<'static>],
        letter: char,
        current: Option<usize>,
    ) -> Option<usize> {
        let selectable = Self::selectable_menu_item_indices(items);
        if selectable.is_empty() {
            return None;
        }
        let needle = letter.to_lowercase().next().unwrap_or(letter);
        let start = current
            .and_then(|cur| selectable.iter().position(|&i| i == cur))
            .unwrap_or(0);
        for offset in 1..=selectable.len() {
            let pos = (start + offset) % selectable.len();
            let idx = selectable[pos];
            if Self::menu_item_access_key(&items[idx])
                .and_then(|c| c.to_lowercase().next())
                .map(|c| c == needle)
                .unwrap_or(false)
            {
                return Some(idx);
            }
        }
        for offset in 1..=selectable.len() {
            let pos = (start + offset) % selectable.len();
            let idx = selectable[pos];
            if let MenuItem::Item(label, _, _, _, display_override, _) = &items[idx] {
                let text = display_override.unwrap_or(label);
                let first_lower = text.chars().next().and_then(|c| c.to_lowercase().next());
                if first_lower == Some(needle) {
                    return Some(idx);
                }
            }
        }
        None
    }

    fn find_top_level_menu_by_letter(letter: char) -> Option<usize> {
        let needle = letter.to_lowercase().next().unwrap_or(letter);
        MENU_BAR
            .iter()
            .position(|item| {
                Self::menu_item_access_key(item)
                    .and_then(|c| c.to_lowercase().next())
                    .map(|c| c == needle)
                    .unwrap_or(false)
            })
            .or_else(|| {
                MENU_BAR.iter().position(|item| {
                    let label = match item {
                        MenuItem::Submenu(label, _, _) | MenuItem::Item(label, _, _, _, _, _) => {
                            label
                        }
                    };
                    let first_lower = label.chars().next().and_then(|c| c.to_lowercase().next());
                    first_lower == Some(needle)
                })
            })
    }

    fn handle_menu_keys(&mut self, event: &KeyEvent) -> bool {
        let idx = match self.menu_active {
            Some(i) => i,
            None => return false,
        };
        let count = MENU_BAR.len();
        let items: Vec<MenuItem<'static>> = match &MENU_BAR[idx] {
            MenuItem::Submenu("History", _, _) => self.history_dropdown_items(),
            MenuItem::Submenu("Bookmarks", _, _) => self.bookmark_dropdown_items(),
            MenuItem::Submenu("Tools", _, _) => self.tools_dropdown_items(),
            MenuItem::Submenu(_, _, children) => children.to_vec(),
            _ => Vec::new(),
        };

        // When a submenu is open, navigation operates on the deepest open level.
        if !self.menu_open_path.is_empty() {
            return self.handle_submenu_keys(event, &items);
        }

        match &event.logical_key {
            Key::Named(NamedKey::ArrowLeft) => {
                self.menu_active = Some(if idx == 0 { count - 1 } else { idx - 1 });
                self.menu_item_hover = None;
                self.request_redraw();
                true
            }
            Key::Named(NamedKey::ArrowRight) => {
                if let Some(hover) = self.menu_item_hover {
                    if let MenuItem::Submenu(_, _, children) = &items[hover] {
                        if !children.is_empty() {
                            self.menu_open_path.push(hover);
                            self.menu_item_hover =
                                Self::next_selectable_menu_item(children, None, 1);
                            self.request_redraw();
                            return true;
                        }
                    }
                }
                self.menu_active = Some((idx + 1) % count);
                self.menu_item_hover = None;
                self.request_redraw();
                true
            }
            Key::Named(NamedKey::ArrowDown) => {
                self.menu_item_hover =
                    Self::next_selectable_menu_item(&items, self.menu_item_hover, 1);
                self.request_redraw();
                true
            }
            Key::Named(NamedKey::ArrowUp) => {
                self.menu_item_hover =
                    Self::next_selectable_menu_item(&items, self.menu_item_hover, -1);
                self.request_redraw();
                true
            }
            Key::Named(NamedKey::Enter) | Key::Named(NamedKey::Space) => {
                if let Some(item_idx) = self.menu_item_hover {
                    if let MenuItem::Item(label, _, _, _, display_override, _) = &items[item_idx] {
                        if display_override.is_some() {
                            self.navigate(label);
                        } else {
                            self.execute_menu_item(label);
                        }
                        self.menu_active = None;
                        self.menu_item_hover = None;
                    } else if let MenuItem::Submenu(_, _, children) = &items[item_idx] {
                        if !children.is_empty() {
                            self.menu_open_path.push(item_idx);
                            self.menu_item_hover =
                                Self::next_selectable_menu_item(children, None, 1);
                        }
                    }
                    self.request_redraw();
                }
                true
            }
            Key::Named(NamedKey::Escape) => {
                self.menu_active = None;
                self.menu_item_hover = None;
                self.request_redraw();
                true
            }
            Key::Character(ch) if ch.chars().count() == 1 => {
                if let Some(c) = ch.chars().next() {
                    if self.modifiers.alt_key() {
                        if let Some(idx) = Self::find_top_level_menu_by_letter(c) {
                            self.menu_active = Some(idx);
                            self.menu_open_path.clear();
                            self.menu_item_hover = Self::next_selectable_menu_item(
                                Self::item_children(&MENU_BAR[idx]),
                                None,
                                1,
                            );
                            self.request_redraw();
                            return true;
                        }
                    } else if !self.modifiers.control_key() && !self.modifiers.super_key() {
                        self.menu_item_hover =
                            Self::find_menu_item_by_letter(&items, c, self.menu_item_hover);
                        self.request_redraw();
                        return true;
                    }
                }
                false
            }
            _ => false,
        }
    }

    fn handle_submenu_keys(&mut self, event: &KeyEvent, root_items: &[MenuItem<'static>]) -> bool {
        let mut items = root_items;
        let mut _parent_items: Option<&[MenuItem<'static>]> = None;
        for (depth, &idx) in self.menu_open_path.iter().enumerate() {
            _parent_items = Some(items);
            if let MenuItem::Submenu(_, _, children) = &items[idx] {
                items = children;
            } else {
                // Path points to a leaf; close invalid submenu state.
                self.menu_open_path.truncate(depth);
                self.menu_item_hover = None;
                self.request_redraw();
                return true;
            }
        }
        match &event.logical_key {
            Key::Named(NamedKey::ArrowLeft) => {
                self.menu_open_path.pop();
                self.menu_item_hover = self.menu_open_path.last().copied();
                self.request_redraw();
                true
            }
            Key::Named(NamedKey::ArrowRight) => {
                if let Some(hover) = self.menu_item_hover {
                    if let MenuItem::Submenu(_, _, children) = &items[hover] {
                        if !children.is_empty() {
                            self.menu_open_path.push(hover);
                            self.menu_item_hover =
                                Self::next_selectable_menu_item(children, None, 1);
                            self.request_redraw();
                            return true;
                        }
                    }
                }
                true
            }
            Key::Named(NamedKey::ArrowDown) => {
                self.menu_item_hover =
                    Self::next_selectable_menu_item(items, self.menu_item_hover, 1);
                self.request_redraw();
                true
            }
            Key::Named(NamedKey::ArrowUp) => {
                self.menu_item_hover =
                    Self::next_selectable_menu_item(items, self.menu_item_hover, -1);
                self.request_redraw();
                true
            }
            Key::Named(NamedKey::Enter) | Key::Named(NamedKey::Space) => {
                if let Some(item_idx) = self.menu_item_hover {
                    if let MenuItem::Item(label, _, _, _, display_override, _) = &items[item_idx] {
                        if display_override.is_some() {
                            self.navigate(label);
                        } else {
                            self.execute_menu_item(label);
                        }
                        self.menu_active = None;
                        self.menu_item_hover = None;
                        self.menu_open_path.clear();
                    } else if let MenuItem::Submenu(_, _, children) = &items[item_idx] {
                        if !children.is_empty() {
                            self.menu_open_path.push(item_idx);
                            self.menu_item_hover =
                                Self::next_selectable_menu_item(children, None, 1);
                        }
                    }
                    self.request_redraw();
                }
                true
            }
            Key::Named(NamedKey::Escape) => {
                self.menu_active = None;
                self.menu_item_hover = None;
                self.menu_open_path.clear();
                self.request_redraw();
                true
            }
            Key::Character(ch) if ch.chars().count() == 1 => {
                if let Some(c) = ch.chars().next() {
                    if self.modifiers.alt_key() {
                        if let Some(idx) = Self::find_top_level_menu_by_letter(c) {
                            self.menu_active = Some(idx);
                            self.menu_open_path.clear();
                            self.menu_item_hover = Self::next_selectable_menu_item(
                                Self::item_children(&MENU_BAR[idx]),
                                None,
                                1,
                            );
                            self.request_redraw();
                            return true;
                        }
                    } else if !self.modifiers.control_key() && !self.modifiers.super_key() {
                        self.menu_item_hover =
                            Self::find_menu_item_by_letter(items, c, self.menu_item_hover);
                        self.request_redraw();
                        return true;
                    }
                }
                false
            }
            _ => false,
        }
    }

    fn clear_history(&mut self) {
        self.history_entries.clear();
        self.refresh_history_menu_items();
        self.history.clear();
        self.history_pos = 0;
        let _ = std::fs::remove_file(
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."))
                .join(".config/incognidium/history.json"),
        );
        if self.current_url.starts_with("about:history") {
            self.navigate("about:history");
        }
        self.request_redraw();
    }

    fn clear_recent_history(&mut self) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let cutoff = now.saturating_sub(3600);
        self.history_entries.retain(|e| e.visited_at < cutoff);
        if let Err(e) = save_history(&self.history_entries) {
            eprintln!("Failed to save history: {e}");
        }
        self.refresh_history_menu_items();
        self.button_hint = Some("Last hour of history cleared".to_string());
        self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
        if self.current_url.starts_with("about:history") {
            self.navigate("about:history");
        }
        self.request_redraw();
    }

    fn record_closed_tab(&mut self) {
        if self.current_url.starts_with("about:") {
            return;
        }
        let url = self.current_url.clone();
        // Remove existing duplicate so the most recent is at the end.
        self.closed_tabs.retain(|u| u != &url);
        self.closed_tabs.push(url);
        while self.closed_tabs.len() > 10 {
            self.closed_tabs.remove(0);
        }
    }

    fn reopen_closed_tab(&mut self) {
        if let Some(url) = self.closed_tabs.pop() {
            self.navigate(&url);
        }
    }

    fn clear_bookmarks(&mut self) {
        self.bookmarks.clear();
        if let Err(e) = save_bookmarks(&self.bookmarks) {
            eprintln!("Failed to clear bookmarks: {e}");
        }
        self.refresh_bookmark_menu_items();
        self.button_hint = Some("Bookmarks cleared".to_string());
        self.request_redraw();
    }
    fn handle_global_shortcut(&mut self, event: &KeyEvent) -> bool {
        let ctrl = self.modifiers.control_key();
        let alt = self.modifiers.alt_key();
        match &event.logical_key {
            Key::Named(NamedKey::F5) => {
                if self.modifiers.shift_key() {
                    self.hard_reload();
                } else {
                    self.reload();
                }
                true
            }
            Key::Character(ch)
                if ctrl && self.modifiers.shift_key() && ch.eq_ignore_ascii_case("r") =>
            {
                self.hard_reload();
                true
            }
            Key::Character(ch) if ctrl && ch.eq_ignore_ascii_case("r") => {
                self.reload();
                true
            }
            Key::Character(ch) if ctrl && ch.eq_ignore_ascii_case("l") => {
                self.focus_address_bar();
                true
            }
            Key::Character(ch)
                if ctrl && self.modifiers.shift_key() && ch.eq_ignore_ascii_case("n") =>
            {
                let home = self.settings.homepage.clone();
                self.navigate(&home);
                true
            }
            Key::Character(ch) if ctrl && ch.eq_ignore_ascii_case("q") => {
                if self.confirm_exit() {
                    if let Some(ref w) = self.window {
                        w.request_redraw();
                    }
                    std::process::exit(0);
                }
                true
            }
            Key::Character(ch) if ctrl && ch.eq_ignore_ascii_case("n") => {
                let home = self.settings.homepage.clone();
                self.navigate(&home);
                true
            }
            Key::Named(NamedKey::Home) if alt => {
                let home = self.settings.homepage.clone();
                self.navigate(&home);
                true
            }
            Key::Character(ch) if ctrl && ch.eq_ignore_ascii_case("w") => {
                let force = self.modifiers.shift_key();
                if force || self.confirm_exit() {
                    if let Some(ref w) = self.window {
                        w.request_redraw();
                    }
                    std::process::exit(0);
                }
                true
            }
            Key::Character(ch) if ctrl && ch.eq_ignore_ascii_case("d") => {
                self.add_bookmark();
                self.button_hint = Some("Bookmark added".to_string());
                self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
                self.request_redraw();
                true
            }
            Key::Character(ch) if ctrl && ch.eq_ignore_ascii_case("s") => {
                self.save_current_page();
                true
            }
            Key::Character(ch) if ctrl && ch == "," => {
                self.navigate("about:settings");
                true
            }
            Key::Character(ch)
                if ctrl && self.modifiers.shift_key() && ch.eq_ignore_ascii_case("b") =>
            {
                self.settings.show_bookmarks_bar = !self.settings.show_bookmarks_bar;
                if let Err(e) = save_settings(&self.settings) {
                    eprintln!("Failed to save settings: {e}");
                }
                self.layout_dirty = true;
                self.button_hint = Some(if self.settings.show_bookmarks_bar {
                    "Bookmarks bar shown".to_string()
                } else {
                    "Bookmarks bar hidden".to_string()
                });
                self.request_redraw();
                true
            }
            Key::Character(ch)
                if ctrl && self.modifiers.shift_key() && ch.eq_ignore_ascii_case("v") =>
            {
                if let Some(text) = self.clipboard.as_mut().and_then(|cb| cb.get_text().ok()) {
                    let query: String =
                        text.chars().filter(|c| *c >= ' ' && *c != '\x7f').collect();
                    if !query.is_empty() {
                        let url = resolve_search_or_url(&self.settings, &query);
                        self.navigate(&url);
                    }
                }
                true
            }
            Key::Character(ch) if ctrl && ch.eq_ignore_ascii_case("j") => {
                self.navigate("about:downloads");
                true
            }
            Key::Character(ch) if ctrl && ch.eq_ignore_ascii_case("h") => {
                self.navigate("about:history");
                true
            }
            Key::Character(ch)
                if ctrl && ch.eq_ignore_ascii_case("t") && !self.modifiers.shift_key() =>
            {
                // Ctrl+T opens the built-in start page.
                self.navigate("about:home");
                true
            }
            Key::Character(ch)
                if ctrl && self.modifiers.shift_key() && ch.eq_ignore_ascii_case("o") =>
            {
                self.navigate("about:bookmarks");
                true
            }
            Key::Character(ch)
                if ctrl && self.modifiers.shift_key() && ch.eq_ignore_ascii_case("t") =>
            {
                self.reopen_closed_tab();
                true
            }
            Key::Named(NamedKey::ArrowLeft) if alt => {
                self.go_back();
                true
            }
            Key::Named(NamedKey::ArrowRight) if alt => {
                self.go_forward();
                true
            }
            Key::Character(ch)
                if ch == "/"
                    && !self.address_focused
                    && self.focused_input.is_none()
                    && !self.find_bar_visible =>
            {
                self.find_bar_visible = true;
                self.find_query.clear();
                self.find_cursor_pos = 0;
                self.find_all_selected = true;
                self.find_select_start = 0;
                self.find_select_end = 0;
                self.find_cursor_blink_start = Instant::now();
                self.find_cursor_blink_phase = true;
                self.update_find_matches();
                self.request_redraw();
                true
            }
            Key::Named(NamedKey::Escape) if self.context_menu.is_some() => {
                self.context_menu = None;
                self.bookmark_delete_confirm_url = None;
                self.request_redraw();
                true
            }
            Key::Named(NamedKey::Escape) if self.find_bar_visible => {
                self.close_find_bar();
                true
            }
            Key::Character(ch)
                if self.find_bar_visible
                    && self.modifiers.alt_key()
                    && ch.eq_ignore_ascii_case("c") =>
            {
                self.find_case_sensitive = !self.find_case_sensitive;
                self.update_find_matches();
                self.scroll_to_find_match();
                self.request_redraw();
                true
            }
            Key::Character(ch) if alt && ch.chars().count() == 1 => {
                // Alt+letter opens the matching top-level menu (e.g. Alt+F for File).
                if let Some(c) = ch.chars().next() {
                    if let Some(idx) = Self::find_top_level_menu_by_letter(c) {
                        self.menu_active = Some(idx);
                        self.menu_open_path.clear();
                        self.menu_item_hover = Self::next_selectable_menu_item(
                            Self::item_children(&MENU_BAR[idx]),
                            None,
                            1,
                        );
                        self.request_redraw();
                        return true;
                    }
                }
                false
            }
            Key::Named(NamedKey::Escape) if self.menu_active.is_some() => {
                self.menu_active = None;
                self.menu_open_path.clear();
                self.menu_item_hover = None;
                self.request_redraw();
                true
            }
            Key::Named(NamedKey::Escape) if self.images_loading.load(Ordering::SeqCst) => {
                self.stop_loading();
                true
            }
            Key::Named(NamedKey::Escape) if self.is_fullscreen => {
                self.toggle_fullscreen();
                true
            }
            Key::Named(NamedKey::F11) => {
                self.toggle_fullscreen();
                true
            }
            Key::Named(NamedKey::F10) => {
                // F10 focuses the menu bar so keyboard users can navigate menus.
                self.menu_active = Some(0);
                self.menu_item_hover = None;
                self.request_redraw();
                true
            }
            Key::Named(NamedKey::F6) => {
                self.focus_address_bar();
                true
            }
            Key::Character(ch) if alt && ch.eq_ignore_ascii_case("d") => {
                self.focus_address_bar();
                true
            }

            Key::Character(ch) if ctrl && ch.eq_ignore_ascii_case("u") => {
                self.navigate("about:source");
                true
            }
            Key::Character(ch) if ctrl && ch.eq_ignore_ascii_case("0") => {
                self.zoom_reset();
                true
            }
            Key::Character(ch) if ctrl && (ch == "+" || ch == "=") => {
                self.zoom_in();
                true
            }
            Key::Character(ch)
                if ctrl && (ch.eq_ignore_ascii_case("minus") || ch == "-" || ch == "_") =>
            {
                self.zoom_out();
                true
            }
            Key::Character(ch)
                if ctrl && ch.eq_ignore_ascii_case("t") && self.modifiers.shift_key() =>
            {
                self.reopen_closed_tab();
                true
            }
            Key::Character(ch)
                if ctrl && self.modifiers.shift_key() && ch.eq_ignore_ascii_case("i") =>
            {
                self.console_lines.clear();
                self.console_scroll = 0.0;
                self.button_hint = Some("Console cleared".to_string());
                self.request_redraw();
                true
            }
            Key::Character(ch) if ctrl && ch.eq_ignore_ascii_case("k") => {
                self.console_lines.clear();
                self.console_scroll = 0.0;
                self.button_hint = Some("Console cleared".to_string());
                self.request_redraw();
                true
            }
            Key::Character(ch) if ctrl && ch.eq_ignore_ascii_case("i") => {
                self.console_visible = !self.console_visible;
                self.request_redraw();
                true
            }
            _ => false,
        }
    }

    fn stop_loading(&mut self) {
        self.images_cancel.store(true, Ordering::SeqCst);
        self.images_loading.store(false, Ordering::SeqCst);
        self.pending_images.lock().unwrap().clear();
        // Increment the navigation generation so any in-flight background page
        // fetch is treated as stale when it finally returns.
        self.navigation_generation += 1;
        self.pending_navigation.lock().unwrap().take();
        self.pending_initial_load.lock().unwrap().take();
        self.status_message = Some("Loading stopped".to_string());
        self.request_redraw();
    }

    /// True when the main document navigation is still in flight.
    fn is_navigating(&self) -> bool {
        // A navigation is active if the result slot is occupied and has the
        // current generation. Older generations are stale and ignored.
        self.pending_navigation
            .lock()
            .unwrap()
            .as_ref()
            .map(|(gen, _)| *gen == self.navigation_generation)
            .unwrap_or(false)
    }

    fn current_page_title(&self) -> String {
        if let Some(ref cached) = self.cached_layout {
            extract_title(&cached.doc)
        } else {
            self.current_url.clone()
        }
    }

    /// Save the current page HTML to the configured downloads directory.
    fn save_current_page(&mut self) {
        let dir = downloads_dir(self.settings.downloads_dir.as_deref());
        let _ = std::fs::create_dir_all(&dir);
        let title = self.current_page_title();
        let mut name = pick_filename(Some(&title), &self.current_url);
        if !name.to_ascii_lowercase().ends_with(".html")
            && !name.to_ascii_lowercase().ends_with(".htm")
        {
            name.push_str(".html");
        }
        let path = unique_path(&dir, &name);
        match std::fs::write(&path, &self.html_content) {
            Ok(_) => {
                self.button_hint = Some(format!("Saved page to {}", path.display()));
            }
            Err(e) => {
                self.button_hint = Some(format!("Save failed: {e}"));
            }
        }
        self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
        self.request_redraw();
    }

    fn is_bookmarked(&self) -> bool {
        self.bookmarks.iter().any(|b| b.url == self.current_url)
    }

    fn toggle_bookmark(&mut self) {
        let url = self.current_url.clone();
        if self.bookmarks.iter().any(|b| b.url == url) {
            self.bookmarks.retain(|b| b.url != url);
            self.button_hint = Some("Bookmark removed".to_string());
            self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
            log::info!("Bookmark removed: {}", url);
        } else {
            let title = self.current_page_title();
            let created = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            log::info!("Bookmark added: {}", url);
            self.bookmarks.push(Bookmark {
                title,
                url,
                created_at: created,
                folder: None,
            });
            self.button_hint = Some("Bookmarked".to_string());
            self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
        }
        if let Err(e) = save_bookmarks(&self.bookmarks) {
            log::warn!("Failed to save bookmarks: {e}");
        }
        self.refresh_bookmark_menu_items();
        self.request_redraw();
    }
    fn add_bookmark(&mut self) {
        let title = self.current_page_title();
        let url = self.current_url.clone();
        let created = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let entry = Bookmark {
            title,
            url,
            created_at: created,
            folder: None,
        };
        // Avoid duplicates: replace existing entry with same URL
        self.bookmarks.retain(|b| b.url != entry.url);
        self.bookmarks.push(entry);
        if let Err(e) = save_bookmarks(&self.bookmarks) {
            log::warn!("Failed to save bookmarks: {e}");
        }
        self.refresh_bookmark_menu_items();
    }

    fn record_current_history(&mut self) {
        let title = self.current_page_title();
        record_history_entry(&mut self.history_entries, &self.current_url, &title);
        if let Err(e) = save_history(&self.history_entries) {
            log::warn!("Failed to save history: {e}");
        }
        self.refresh_history_menu_items();
    }

    fn update_window_title(&self) {
        if let Some(w) = &self.window {
            let page_title = self.current_page_title();
            let label = if page_title.is_empty() {
                &self.current_url
            } else {
                &page_title
            };
            w.set_title(&format!("{label} - Incognidium"));
        }
    }

    fn toggle_fullscreen(&mut self) {
        self.is_fullscreen = !self.is_fullscreen;
        if let Some(w) = &self.window {
            if self.is_fullscreen {
                w.set_fullscreen(Some(Fullscreen::Borderless(None)));
            } else {
                w.set_fullscreen(None);
                self.settings.is_fullscreen = Some(self.is_fullscreen);
                self.save_window_geometry_if_needed();
            }
        }
    }
    /// Exit the process, but warn first if downloads are still active.
    /// A second call within the confirmation window will exit anyway.
    fn confirm_exit(&mut self) -> bool {
        if self.downloads.active_count() == 0 {
            return true;
        }
        let now = Instant::now();
        let confirm = self
            .last_close_attempt
            .is_some_and(|t| now.duration_since(t) < Duration::from_secs(4));
        if confirm {
            return true;
        }
        self.last_close_attempt = Some(now);
        let count = self.downloads.active_count();
        self.button_hint = Some(format!(
            "{} download{} active — close again to exit",
            count,
            if count == 1 { "" } else { "s" }
        ));
        self.button_hint_until = Some(now + Duration::from_secs(4));
        self.request_redraw();
        false
    }

    fn save_window_geometry_if_needed(&mut self) {
        let window = match &self.window {
            Some(w) => w,
            None => return,
        };
        if self.is_fullscreen {
            return;
        }
        let now = Instant::now();
        if let Some(last) = self.last_window_geometry_save {
            if now.duration_since(last) < Duration::from_millis(500) {
                return;
            }
        }

        let scale = window.scale_factor();
        let size: winit::dpi::LogicalSize<f32> = window.inner_size().to_logical(scale);
        let pos: winit::dpi::LogicalPosition<f32> = window
            .outer_position()
            .unwrap_or_default()
            .to_logical(scale);
        let maximized = window.is_maximized();

        if !maximized {
            self.settings.window_width = Some(size.width as u32);
            self.settings.window_height = Some(size.height as u32);
            self.settings.window_x = Some(pos.x as i32);
            self.settings.window_y = Some(pos.y as i32);
        }
        self.settings.is_maximized = Some(maximized);
        self.settings.is_fullscreen = Some(false);

        if let Err(e) = save_settings(&self.settings) {
            log::warn!("Failed to save window geometry: {e}");
        }
        self.last_window_geometry_save = Some(now);
    }

    fn log_network(
        &self,
        method: &str,
        url: &str,
        status: Option<u16>,
        content_type: &str,
        size: usize,
        error: Option<&str>,
    ) {
        if let Some(ref dt) = self.devtools {
            dt.log_network(NetworkEntry {
                method: method.to_string(),
                url: url.to_string(),
                status,
                content_type: content_type.to_string(),
                size,
                error: error.map(|e| e.to_string()),
            });
        }
    }

    fn sync_devtools(&mut self, full_pixmap: &Pixmap) {
        let dt = match &self.devtools {
            Some(dt) => dt.clone(),
            None => return,
        };

        let cached = match &self.cached_layout {
            Some(c) => c,
            None => return,
        };

        let viewport = self
            .window
            .as_ref()
            .map(|w| {
                let s = w.inner_size();
                (s.width, s.height)
            })
            .unwrap_or((1024, 768));

        let title = extract_title(&cached.doc);
        let page_text = extract_page_text(&self.flat_boxes);
        let links = extract_links(&self.flat_boxes);
        // The in-app console overlay keeps both JS console.* calls and Rust
        // env_logger output in self.console_lines, so expose that same unified
        // view to the DevTools/MCP get_console tool.
        let console_lines: Vec<String> = self.console_lines.clone();

        dt.update_page_state(
            &self.current_url,
            &title,
            &self.html_content,
            &page_text,
            &console_lines,
            links,
            self.scroll_y,
            cached.layout_root.height,
            viewport,
            self.history_pos > 0,
            self.history_pos + 1 < self.history.len(),
        );

        dt.update_dom(&cached.doc);
        dt.update_layout(&cached.layout_root);
        dt.update_styles(&cached.doc, &cached.styles);

        let mut png_data = Vec::new();
        if encode_png_compressed(&full_pixmap, std::io::Cursor::new(&mut png_data)).is_ok() {
            dt.update_screenshot(png_data);
        }
    }

    fn process_devtools_commands(&mut self) {
        let dt = match &self.devtools {
            Some(dt) => dt.clone(),
            None => return,
        };

        if let Some(cmd) = dt.take_pending_command() {
            match cmd {
                DevToolsCommand::Navigate(url) => {
                    self.navigate(&url);
                    self.render();
                    dt.complete_command(format!("Navigated to {}", self.current_url), None);
                }
                DevToolsCommand::Back => {
                    self.go_back();
                    self.render();
                    dt.complete_command(format!("Back to {}", self.current_url), None);
                }
                DevToolsCommand::Forward => {
                    self.go_forward();
                    self.render();
                    dt.complete_command(format!("Forward to {}", self.current_url), None);
                }
                DevToolsCommand::Reload => {
                    self.reload();
                    self.render();
                    dt.complete_command(format!("Reloaded {}", self.current_url), None);
                }
                DevToolsCommand::Scroll(y) => {
                    self.scroll_y = y.max(0.0);
                    self.render();
                    dt.complete_command(format!("Scrolled to y={}", self.scroll_y), None);
                }
                DevToolsCommand::Click { x, y } => {
                    // Simulate click on page content (add toolbar offset for handle_click)
                    self.handle_mouse_release(x as f64, (y + CONTENT_TOP_HEIGHT as f32) as f64);
                    self.render();
                    dt.complete_command(format!("Clicked at ({x}, {y})"), None);
                }
                DevToolsCommand::ExecuteJs(code) => {
                    let result = match self.js_vm.eval(&code) {
                        Ok(val) => format!("{val}"),
                        Err(e) => format!("Error: {e}"),
                    };
                    let console = self.js_vm.console_output.lines.join("\n");
                    dt.complete_command(console, Some(result));
                }
            }
        }
    }

    fn menu_bar_layout(
        scale: f32,
    ) -> Vec<(
        f32,
        f32,
        &'static str,
        &'static [MenuItem<'static>],
        Option<char>,
    )> {
        let start = 14.0 * scale;
        let pad_x = 16.0 * scale;
        let mut x = start;
        let mut out = Vec::new();
        for entry in MENU_BAR {
            match entry {
                MenuItem::Submenu(label, _, _) | MenuItem::Item(label, _, _, _, _, _) => {
                    let text_w = measure_toolbar_text(label, scale);
                    let width = text_w + pad_x * 2.0;
                    out.push((
                        x,
                        width,
                        *label,
                        Self::item_children(entry),
                        Self::menu_item_access_key(entry),
                    ));
                    x += width;
                }
            }
        }
        out
    }

    fn item_children(item: &'static MenuItem<'static>) -> &'static [MenuItem<'static>] {
        const EMPTY: &[MenuItem<'static>] = &[];
        match item {
            MenuItem::Submenu(_, _, children) => children,
            MenuItem::Item(_, _, _, _, _, _) => EMPTY,
        }
    }

    /// Return the dropdown items for a top-level menu, including dynamic recent
    /// entries for History, Bookmarks, and Tools.
    fn dropdown_items(&self, top_idx: usize) -> Vec<MenuItem<'static>> {
        let base = Self::item_children(&MENU_BAR[top_idx]);
        match &MENU_BAR[top_idx] {
            MenuItem::Submenu("History", _, _) => self.history_dropdown_items(),
            MenuItem::Submenu("Bookmarks", _, _) => self.bookmark_dropdown_items(),
            MenuItem::Submenu("Tools", _, _) => self.tools_dropdown_items(),
            _ => base.to_vec(),
        }
    }

    /// Compute the rectangle of a submenu panel given its parent item rect.
    fn submenu_panel_rect_from_parent(
        scale: f32,
        parent_rect: (f32, f32, f32, f32),
        items: &[MenuItem<'static>],
        phys_width: f32,
        phys_height: f32,
    ) -> (f32, f32, f32, f32) {
        let line_h = 24.0 * scale;
        let pad = 14.0 * scale;
        let check_col = 16.0 * scale;
        let check_gap = 4.0 * scale;
        let max_text_w = items
            .iter()
            .map(|item| match item {
                MenuItem::Item(label, shortcut, _, _, display_override, _) => {
                    let display = display_override.unwrap_or(label);
                    let label_w = measure_toolbar_text(display, scale);
                    let base = check_col + check_gap + label_w;
                    match shortcut {
                        Some(shortcut) => base + pad + measure_toolbar_text(*shortcut, scale),
                        None => base,
                    }
                }
                MenuItem::Submenu(label, _, _) => {
                    let label_w = measure_toolbar_text(*label, scale);
                    check_col + check_gap + label_w + pad + measure_toolbar_text("▶", scale)
                }
            })
            .fold(0.0f32, f32::max);
        let dw = (max_text_w + pad * 4.0).max(120.0 * scale);
        let dh = (items.len() as f32 * line_h + 12.0) * scale;
        let gap = 2.0 * scale;
        let mut dx = parent_rect.0 + parent_rect.2 + gap;
        let mut dy = parent_rect.1;
        if dx + dw > phys_width - gap {
            dx = (parent_rect.0 - dw - gap).max(gap);
        }
        if dy + dh > phys_height - gap {
            dy = (phys_height - dh - gap).max(gap);
        }
        (dx, dy, dw, dh)
    }

    /// Find the menu item actually under the cursor without auto-opening new
    /// submenus. The returned tuple is (top-level menu index, path of submenu
    /// indices from the top-level dropdown down to the containing panel, item
    /// index inside that panel). Only currently open submenus are checked.
    fn menu_item_hit_at(
        &self,
        scale: f32,
        phys_x: f32,
        phys_y: f32,
        phys_width: f32,
        phys_height: f32,
    ) -> Option<(usize, Vec<usize>, usize)> {
        let top_idx = self.menu_active?;
        let layout = Self::menu_bar_layout(scale);
        let (dx, dy, dw, dh) = self.menu_dropdown_rect(scale, top_idx, &layout);
        let line_h = 24.0 * scale;
        if phys_x >= dx && phys_x <= dx + dw && phys_y >= dy && phys_y <= dy + dh {
            let item_idx = ((phys_y - dy - 6.0 * scale) / line_h).floor() as usize;
            let items = self.dropdown_items(top_idx);
            if item_idx < items.len() {
                return Some((top_idx, Vec::new(), item_idx));
            }
            return None;
        }

        let items = self.dropdown_items(top_idx);
        let mut current_items = items;
        let mut parent_rect: Option<(f32, f32, f32, f32)> = None;
        let mut path = Vec::new();
        for &p in &self.menu_open_path {
            let item_rect = if let Some(rect) = parent_rect {
                let (dx, dy, pw, _ph) = rect;
                (dx, dy + 6.0 * scale + p as f32 * line_h, pw, line_h)
            } else {
                (dx, dy + 6.0 * scale + p as f32 * line_h, dw, line_h)
            };
            if let MenuItem::Submenu(_, _, children) = &current_items[p] {
                let rect = Self::submenu_panel_rect_from_parent(
                    scale,
                    item_rect,
                    children,
                    phys_width,
                    phys_height,
                );
                if phys_x >= rect.0
                    && phys_x <= rect.0 + rect.2
                    && phys_y >= rect.1
                    && phys_y <= rect.1 + rect.3
                {
                    let item_idx = ((phys_y - rect.1 - 6.0 * scale) / line_h).floor() as usize;
                    if item_idx < children.len() {
                        return Some((top_idx, path.clone(), item_idx));
                    }
                    return None;
                }
                parent_rect = Some(rect);
                current_items = children.to_vec();
                path.push(p);
            } else {
                break;
            }
        }
        None
    }

    /// Find the deepest menu item under the cursor, automatically opening a
    /// submenu when the cursor rests on a folder item. Used for mouse hover.
    fn menu_hover_at(
        &self,
        scale: f32,
        phys_x: f32,
        phys_y: f32,
        phys_width: f32,
        phys_height: f32,
    ) -> Option<(usize, Vec<usize>, usize)> {
        let top_idx = self.menu_active?;
        let layout = Self::menu_bar_layout(scale);
        let (dx, dy, dw, dh) = self.menu_dropdown_rect(scale, top_idx, &layout);
        let line_h = 24.0 * scale;
        if phys_x < dx || phys_x > dx + dw || phys_y < dy || phys_y > dy + dh {
            return None;
        }
        let item_idx = ((phys_y - dy - 6.0 * scale) / line_h).floor() as usize;
        let items = self.dropdown_items(top_idx);
        if item_idx >= items.len() {
            return None;
        }
        if let MenuItem::Submenu(_, _, children) = &items[item_idx] {
            if !children.is_empty() {
                let parent_rect = (dx, dy + 6.0 * scale + item_idx as f32 * line_h, dw, line_h);
                let rect = Self::submenu_panel_rect_from_parent(
                    scale,
                    parent_rect,
                    children,
                    phys_width,
                    phys_height,
                );
                if phys_x >= rect.0
                    && phys_x <= rect.0 + rect.2
                    && phys_y >= rect.1
                    && phys_y <= rect.1 + rect.3
                {
                    if let Some((sub_path, sub_item)) = Self::submenu_hover_at(
                        scale,
                        children,
                        rect,
                        phys_x,
                        phys_y,
                        phys_width,
                        phys_height,
                    ) {
                        let mut path = vec![item_idx];
                        path.extend(sub_path);
                        return Some((top_idx, path, sub_item));
                    }
                }
                // Cursor is on a folder but not inside its submenu panel yet;
                // open the submenu and hover its first selectable child.
                let first_child = Self::next_selectable_menu_item(children, None, 1).unwrap_or(0);
                return Some((top_idx, vec![item_idx], first_child));
            }
        }
        Some((top_idx, Vec::new(), item_idx))
    }

    fn submenu_hover_at(
        scale: f32,
        items: &[MenuItem<'static>],
        panel_rect: (f32, f32, f32, f32),
        phys_x: f32,
        phys_y: f32,
        phys_width: f32,
        phys_height: f32,
    ) -> Option<(Vec<usize>, usize)> {
        let line_h = 24.0 * scale;
        let (dx, dy, dw, dh) = panel_rect;
        if phys_x < dx || phys_x > dx + dw || phys_y < dy || phys_y > dy + dh {
            return None;
        }
        let item_idx = ((phys_y - dy - 6.0 * scale) / line_h).floor() as usize;
        if item_idx >= items.len() {
            return None;
        }
        if let MenuItem::Submenu(_, _, children) = &items[item_idx] {
            if !children.is_empty() {
                let parent_rect = (dx, dy + 6.0 * scale + item_idx as f32 * line_h, dw, line_h);
                let rect = Self::submenu_panel_rect_from_parent(
                    scale,
                    parent_rect,
                    children,
                    phys_width,
                    phys_height,
                );
                if phys_x >= rect.0
                    && phys_x <= rect.0 + rect.2
                    && phys_y >= rect.1
                    && phys_y <= rect.1 + rect.3
                {
                    if let Some((sub_path, sub_item)) = Self::submenu_hover_at(
                        scale,
                        children,
                        rect,
                        phys_x,
                        phys_y,
                        phys_width,
                        phys_height,
                    ) {
                        let mut path = vec![item_idx];
                        path.extend(sub_path);
                        return Some((path, sub_item));
                    }
                }
                let first_child = Self::next_selectable_menu_item(children, None, 1).unwrap_or(0);
                return Some((vec![item_idx], first_child));
            }
        }
        Some((Vec::new(), item_idx))
    }

    fn draw_menu_label(
        pixmap: &mut Pixmap,
        x: f32,
        y: f32,
        label: &str,
        fg: (u8, u8, u8),
        accent: (u8, u8, u8),
        scale: f32,
        access_key: Option<char>,
    ) {
        draw_toolbar_text(pixmap, x, y, label, fg.0, fg.1, fg.2, scale);
        if let Some(key) = access_key {
            let key_lower = key.to_lowercase().next().unwrap_or(key);
            if let Some((pos, key_char)) = label.chars().enumerate().find(|(_, c)| {
                c.to_lowercase()
                    .next()
                    .map(|lc| lc == key_lower)
                    .unwrap_or(false)
            }) {
                let before: String = label.chars().take(pos).collect();
                let before_w = measure_toolbar_text(&before, scale);
                let key_char_w = measure_toolbar_text(&key_char.to_string(), scale);
                let line_y = y + 3.0 * scale;
                let line_h = (1.0 * scale).max(1.0);
                draw_toolbar_rect(
                    pixmap,
                    x + before_w,
                    line_y,
                    key_char_w,
                    line_h,
                    accent.0,
                    accent.1,
                    accent.2,
                );
            }
        }
    }

    fn menu_item_access_key(item: &MenuItem<'_>) -> Option<char> {
        match item {
            MenuItem::Item(_, _, _, _, _, access_key) => *access_key,
            MenuItem::Submenu(_, access_key, _) => *access_key,
        }
    }

    fn draw_menu_bar(
        full: &mut Pixmap,
        scale: f32,
        menu_active: Option<usize>,
        cursor_x: f32,
        cursor_y: f32,
        alt_held: bool,
        theme: &Theme,
    ) {
        let _ = alt_held;
        let layout = Self::menu_bar_layout(scale);
        let (cx, cy) = (cursor_x, cursor_y);
        let hover_idx = if cy >= 0.0 && cy <= MENU_BAR_HEIGHT as f32 * scale {
            layout
                .iter()
                .position(|(x, w, _, _, _)| cx >= *x && cx <= x + w)
        } else {
            None
        };
        let line_h = 14.0 * scale;
        let text_pad = 16.0 * scale;
        let text_y = (MENU_BAR_HEIGHT as f32 * scale - line_h) * 0.5 + line_h * 0.62;
        for (i, (x, width, label, _, access_key)) in layout.iter().enumerate() {
            let active = menu_active == Some(i);
            let hovered = hover_idx == Some(i);
            let pill_h = MENU_BAR_HEIGHT as f32 * scale - 8.0 * scale;
            let pill_y = 4.0 * scale;
            if active {
                let bg = theme.menu_active_bg;
                let fg = theme.menu_active_fg;
                draw_rounded_rect(
                    full,
                    *x + 2.0 * scale,
                    pill_y,
                    *width - 4.0 * scale,
                    pill_h,
                    pill_h / 2.0,
                    bg.0,
                    bg.1,
                    bg.2,
                );
                Self::draw_menu_label(
                    full,
                    x + text_pad,
                    text_y,
                    label,
                    fg,
                    theme.accent,
                    scale,
                    *access_key,
                );
            } else if hovered {
                let bg = theme.menu_hover_bg;
                let fg = theme.menu_hover_fg;
                draw_rounded_rect(
                    full,
                    *x + 2.0 * scale,
                    pill_y,
                    *width - 4.0 * scale,
                    pill_h,
                    pill_h / 2.0,
                    bg.0,
                    bg.1,
                    bg.2,
                );
                Self::draw_menu_label(
                    full,
                    x + text_pad,
                    text_y,
                    label,
                    fg,
                    theme.accent,
                    scale,
                    *access_key,
                );
            } else {
                let fg = theme.chrome_fg;
                Self::draw_menu_label(
                    full,
                    x + text_pad,
                    text_y,
                    label,
                    fg,
                    theme.accent,
                    scale,
                    *access_key,
                );
            }
        }
    }

    fn draw_menu_dropdown(
        &self,
        full: &mut Pixmap,
        scale: f32,
        idx: usize,
        layout: &[(f32, f32, &str, &[MenuItem<'static>], Option<char>)],
        cursor_x: f32,
        cursor_y: f32,
        kb_hover: Option<usize>,
    ) {
        let (dx, dy, dw, dh) = self.menu_dropdown_rect(scale, idx, layout);
        let line_h = 24.0 * scale;
        let pad = 14.0 * scale;
        let check_col = 16.0 * scale;
        let check_gap = 4.0 * scale;
        let items = self.dropdown_items(idx);
        let theme = &self.theme;
        let shadow = theme.menu_shadow;
        let dropdown_bg = theme.dropdown_bg;
        let dropdown_border = theme.dropdown_border;
        let dropdown_hover_bg = theme.dropdown_hover_bg;
        let dropdown_hover_fg = theme.dropdown_hover_fg;
        // Soft drop shadow beneath the dropdown.
        draw_shadow_band(full, dx, dy + dh, dw, 5.0 * scale, shadow);
        draw_rounded_rect(
            full,
            dx,
            dy,
            dw,
            dh,
            8.0 * scale,
            dropdown_bg.0,
            dropdown_bg.1,
            dropdown_bg.2,
        );
        draw_rounded_rect_stroke(
            full,
            dx,
            dy,
            dw,
            dh,
            8.0 * scale,
            1.0,
            dropdown_border.0,
            dropdown_border.1,
            dropdown_border.2,
        );
        let hover_item = if let Some(i) = kb_hover {
            Some(i)
        } else if cursor_x >= dx && cursor_x <= dx + dw && cursor_y >= dy && cursor_y <= dy + dh {
            let rel_y = cursor_y - dy - 6.0 * scale;
            let idx = (rel_y / line_h).floor() as usize;
            if idx < items.len() {
                Some(idx)
            } else {
                None
            }
        } else {
            None
        };
        let mut open_submenu_path: &[usize] = &self.menu_open_path;
        for (i, item) in items.iter().enumerate() {
            let iy = dy + 6.0 * scale + i as f32 * line_h;
            let item_y = iy + line_h * 0.68;
            let hovered = hover_item == Some(i);
            let label_x = dx + pad + check_col + check_gap;
            let item_is_submenu = matches!(item, MenuItem::Submenu(_, _, _));
            let mut submenu_open = false;
            if item_is_submenu && !open_submenu_path.is_empty() && open_submenu_path[0] == i {
                submenu_open = true;
            }
            match item {
                MenuItem::Item(
                    label,
                    shortcut,
                    separator_after,
                    _disabled,
                    display_override,
                    access_key,
                ) => {
                    let display = display_override.unwrap_or(label);
                    if hovered {
                        draw_rounded_rect(
                            full,
                            dx + 4.0 * scale,
                            iy,
                            dw - 8.0 * scale,
                            line_h,
                            4.0 * scale,
                            dropdown_hover_bg.0,
                            dropdown_hover_bg.1,
                            dropdown_hover_bg.2,
                        );
                    }
                    let is_wired = display_override.is_some()
                        || matches!(
                            *label,
                            "Back"
                                | "Forward"
                                | "Reload"
                                | "Hard Reload"
                                | "Stop"
                                | "Home"
                                | "Add Bookmark"
                                | "Use Current Page as Homepage"
                                | "Show Bookmarks"
                                | "Show All History"
                                | "Settings"
                                | "Downloads"
                                | "Open Downloads Folder"
                                | "Clear Browsing Data..."
                                | "Developer Tools"
                                | "Console"
                                | "About"
                                | "Keyboard Shortcuts"
                                | "Select All"
                                | "Full Screen"
                                | "View Page Source"
                                | "Toggle Theme"
                                | "Quit"
                                | "Light"
                                | "Dark"
                                | "System"
                                | "Zoom In"
                                | "Zoom Out"
                                | "Reset Zoom"
                                | "Bookmarks Bar"
                                | "Save Page As..."
                                | "Reopen Closed Tab"
                        );
                    let (r, g, b) = if hovered {
                        (
                            dropdown_hover_fg.0,
                            dropdown_hover_fg.1,
                            dropdown_hover_fg.2,
                        )
                    } else if is_wired {
                        let fg = theme.chrome_fg;
                        (fg.0, fg.1, fg.2)
                    } else {
                        let fg = theme.button_disabled;
                        (fg.0, fg.1, fg.2)
                    };
                    Self::draw_menu_label(
                        full,
                        label_x,
                        item_y,
                        display,
                        (r, g, b),
                        theme.accent,
                        scale,
                        *access_key,
                    );
                    if self.is_menu_item_checked(label) {
                        let check = "✓";
                        let check_w = measure_toolbar_text(check, scale);
                        let check_x = dx + pad + (check_col - check_w) * 0.5;
                        draw_toolbar_text(full, check_x, item_y, check, r, g, b, scale);
                    }
                    if let Some(shortcut) = *shortcut {
                        let shortcut_w = measure_toolbar_text(shortcut, scale);
                        let shortcut_x = dx + dw - pad - shortcut_w;
                        let disabled = theme.button_disabled;
                        draw_toolbar_text(
                            full, shortcut_x, item_y, shortcut, disabled.0, disabled.1, disabled.2,
                            scale,
                        );
                    }
                    if i + 1 < items.len() && *separator_after {
                        let sep = theme.toolbar_border;
                        draw_toolbar_rect(
                            full,
                            dx + pad * 0.6,
                            iy + line_h - 1.0 * scale,
                            dw - pad * 1.2,
                            1.0,
                            sep.0,
                            sep.1,
                            sep.2,
                        );
                    }
                }
                MenuItem::Submenu(label, access_key, _children) => {
                    if hovered || submenu_open {
                        draw_rounded_rect(
                            full,
                            dx + 4.0 * scale,
                            iy,
                            dw - 8.0 * scale,
                            line_h,
                            4.0 * scale,
                            dropdown_hover_bg.0,
                            dropdown_hover_bg.1,
                            dropdown_hover_bg.2,
                        );
                    }
                    let fg: (u8, u8, u8) = if hovered || submenu_open {
                        dropdown_hover_fg
                    } else {
                        theme.chrome_fg
                    };
                    Self::draw_menu_label(
                        full,
                        label_x,
                        item_y,
                        label,
                        fg,
                        theme.accent,
                        scale,
                        *access_key,
                    );
                    let arrow = "▶";
                    let arrow_w = measure_toolbar_text(arrow, scale);
                    let arrow_x = dx + dw - pad - arrow_w;
                    draw_toolbar_text(full, arrow_x, item_y, arrow, fg.0, fg.1, fg.2, scale);
                    if submenu_open {
                        let children = *_children;
                        let parent_rect = (dx, iy, dw, line_h);
                        let child_path = &open_submenu_path[1.min(open_submenu_path.len())..];
                        open_submenu_path = &[]; // only the first matching submenu opens this level
                        Self::draw_submenu_panel(
                            full,
                            scale,
                            cursor_x,
                            cursor_y,
                            parent_rect,
                            children,
                            child_path,
                            self.menu_item_hover,
                            theme,
                        );
                    }
                }
            }
        }
    }

    /// Draw a nested submenu panel for an open folder. The panel appears to the
    /// right of the parent item, clipped to the window when it would overflow.
    fn draw_submenu_panel(
        full: &mut Pixmap,
        scale: f32,
        cursor_x: f32,
        cursor_y: f32,
        parent_rect: (f32, f32, f32, f32),
        items: &[MenuItem<'static>],
        open_path: &[usize],
        kb_hover: Option<usize>,
        theme: &Theme,
    ) {
        let line_h = 24.0 * scale;
        let pad = 14.0 * scale;
        let check_col = 16.0 * scale;
        let check_gap = 4.0 * scale;
        let phys_width = full.width() as f32;
        let phys_height = full.height() as f32;
        let (dx, dy, dw, dh) = Self::submenu_panel_rect_from_parent(
            scale,
            parent_rect,
            items,
            phys_width,
            phys_height,
        );
        let shadow = theme.menu_shadow;
        let dropdown_bg = theme.dropdown_bg;
        let dropdown_border = theme.dropdown_border;
        let dropdown_hover_bg = theme.dropdown_hover_bg;
        let dropdown_hover_fg = theme.dropdown_hover_fg;
        draw_shadow_band(full, dx, dy + dh, dw, 5.0 * scale, shadow);
        draw_rounded_rect(
            full,
            dx,
            dy,
            dw,
            dh,
            8.0 * scale,
            dropdown_bg.0,
            dropdown_bg.1,
            dropdown_bg.2,
        );
        draw_rounded_rect_stroke(
            full,
            dx,
            dy,
            dw,
            dh,
            8.0 * scale,
            1.0,
            dropdown_border.0,
            dropdown_border.1,
            dropdown_border.2,
        );
        let cursor_hover =
            if cursor_x >= dx && cursor_x <= dx + dw && cursor_y >= dy && cursor_y <= dy + dh {
                let rel_y = cursor_y - dy - 6.0 * scale;
                let idx = (rel_y / line_h).floor() as usize;
                if idx < items.len() {
                    Some(idx)
                } else {
                    None
                }
            } else {
                None
            };
        // Keyboard hover is only meaningful for the currently active (deepest open)
        // submenu panel, which is the one with no remaining open path below it.
        let hover_item = cursor_hover.or(if open_path.is_empty() { kb_hover } else { None });
        let mut open_submenu_path = open_path;
        for (i, item) in items.iter().enumerate() {
            let iy = dy + 6.0 * scale + i as f32 * line_h;
            let item_y = iy + line_h * 0.68;
            let hovered = hover_item == Some(i);
            let label_x = dx + pad + check_col + check_gap;
            let item_is_submenu = matches!(item, MenuItem::Submenu(_, _, _));
            let mut submenu_open = false;
            if item_is_submenu && !open_submenu_path.is_empty() && open_submenu_path[0] == i {
                submenu_open = true;
            }
            match item {
                MenuItem::Item(
                    label,
                    _shortcut,
                    separator_after,
                    _disabled,
                    display_override,
                    access_key,
                ) => {
                    let display = display_override.unwrap_or(label);
                    if hovered {
                        draw_rounded_rect(
                            full,
                            dx + 4.0 * scale,
                            iy,
                            dw - 8.0 * scale,
                            line_h,
                            4.0 * scale,
                            dropdown_hover_bg.0,
                            dropdown_hover_bg.1,
                            dropdown_hover_bg.2,
                        );
                    }
                    let (r, g, b) = if hovered {
                        dropdown_hover_fg
                    } else {
                        theme.chrome_fg
                    };
                    Self::draw_menu_label(
                        full,
                        label_x,
                        item_y,
                        display,
                        (r, g, b),
                        theme.accent,
                        scale,
                        *access_key,
                    );
                    if i + 1 < items.len() && *separator_after {
                        let sep = theme.toolbar_border;
                        draw_toolbar_rect(
                            full,
                            dx + pad * 0.6,
                            iy + line_h - 1.0 * scale,
                            dw - pad * 1.2,
                            1.0,
                            sep.0,
                            sep.1,
                            sep.2,
                        );
                    }
                }
                MenuItem::Submenu(label, access_key, _children) => {
                    if hovered || submenu_open {
                        draw_rounded_rect(
                            full,
                            dx + 4.0 * scale,
                            iy,
                            dw - 8.0 * scale,
                            line_h,
                            4.0 * scale,
                            dropdown_hover_bg.0,
                            dropdown_hover_bg.1,
                            dropdown_hover_bg.2,
                        );
                    }
                    let fg: (u8, u8, u8) = if hovered || submenu_open {
                        dropdown_hover_fg
                    } else {
                        theme.chrome_fg
                    };
                    Self::draw_menu_label(
                        full,
                        label_x,
                        item_y,
                        label,
                        fg,
                        theme.accent,
                        scale,
                        *access_key,
                    );
                    let arrow = "▶";
                    let arrow_w = measure_toolbar_text(arrow, scale);
                    let arrow_x = dx + dw - pad - arrow_w;
                    draw_toolbar_text(full, arrow_x, item_y, arrow, fg.0, fg.1, fg.2, scale);
                    if submenu_open {
                        let children = *_children;
                        let parent_rect = (dx, iy, dw, line_h);
                        let child_path = &open_submenu_path[1.min(open_submenu_path.len())..];
                        open_submenu_path = &[];
                        Self::draw_submenu_panel(
                            full,
                            scale,
                            cursor_x,
                            cursor_y,
                            parent_rect,
                            children,
                            child_path,
                            kb_hover,
                            theme,
                        );
                    }
                }
            }
        }
    }

    fn bookmark_dropdown_rect(
        scale: f32,
        phys_width: u32,
        phys_height: u32,
        button_x: f32,
        button_y: f32,
        button_w: f32,
        items_len: usize,
        align_left: bool,
    ) -> (f32, f32, f32, f32) {
        let pad = 8.0 * scale;
        let line_h = 24.0 * scale;
        let item_w = (200.0 * scale).min(phys_width as f32 - pad * 2.0);
        let dw = item_w;
        let dh = (items_len as f32 * line_h + pad * 2.0)
            .min((phys_height as f32).max(line_h + pad * 2.0) - button_y - pad * 4.0)
            .max(line_h + pad * 2.0);
        let mut dx = if align_left {
            button_x
        } else {
            button_x + 24.0 * scale - dw
        };
        if dx < pad {
            dx = pad;
        }
        if align_left && dx + dw > button_x + button_w {
            dx = (button_x + button_w - dw).max(pad);
        }
        if dx + dw > phys_width as f32 - pad {
            dx = phys_width as f32 - dw - pad;
        }
        let mut dy = button_y + 18.0 * scale + 2.0 * scale;
        if dy + dh > phys_height as f32 - pad {
            dy = (phys_height as f32 - dh - pad).max(pad);
        }
        (dx, dy, dw, dh)
    }

    fn draw_bookmark_dropdown(
        full: &mut Pixmap,
        scale: f32,
        phys_width: u32,
        phys_height: u32,
        button_x: f32,
        button_y: f32,
        button_w: f32,
        items: &[(String, String)],
        hover: Option<usize>,
        align_left: bool,
        cursor_x: f32,
        cursor_y: f32,
        theme: &Theme,
    ) {
        let (dx, dy, dw, dh) = Self::bookmark_dropdown_rect(
            scale,
            phys_width,
            phys_height,
            button_x,
            button_y,
            button_w,
            items.len(),
            align_left,
        );
        let pad = 8.0 * scale;
        let line_h = 24.0 * scale;

        let bg = theme.dropdown_bg;
        let border = theme.dropdown_border;
        let fg = theme.chrome_fg;
        let hover_bg = theme.dropdown_hover_bg;
        draw_rounded_rect(full, dx, dy, dw, dh, 6.0 * scale, bg.0, bg.1, bg.2);
        draw_rounded_rect_stroke(
            full,
            dx,
            dy,
            dw,
            dh,
            6.0 * scale,
            1.0,
            border.0,
            border.1,
            border.2,
        );

        let hover_idx =
            if cursor_x >= dx && cursor_x <= dx + dw && cursor_y >= dy && cursor_y <= dy + dh {
                let rel_y = cursor_y - dy - pad;
                let idx = (rel_y / line_h).floor() as usize;
                if idx < items.len() {
                    Some(idx)
                } else {
                    None
                }
            } else {
                hover
            };

        for (i, (title, _url)) in items.iter().enumerate() {
            let iy = dy + pad + i as f32 * line_h;
            if hover_idx == Some(i) {
                draw_rounded_rect(
                    full,
                    dx + 2.0 * scale,
                    iy,
                    dw - 4.0 * scale,
                    line_h,
                    3.0 * scale,
                    hover_bg.0,
                    hover_bg.1,
                    hover_bg.2,
                );
            }
            let mut display = title.clone();
            let text_scale = 0.9 * scale;
            let max_text = dw - pad * 2.0;
            while measure_toolbar_text(&display, text_scale) > max_text && display.len() > 1 {
                display.pop();
            }
            if display.len() < title.len() {
                display.push('…');
            }
            draw_toolbar_text(
                full,
                dx + pad,
                iy + line_h * 0.68,
                &display,
                fg.0,
                fg.1,
                fg.2,
                text_scale,
            );
        }
    }

    fn draw_bookmark_overflow_dropdown(
        full: &mut Pixmap,
        scale: f32,
        phys_width: u32,
        phys_height: u32,
        button_x: f32,
        button_y: f32,
        menu: &BookmarkOverflowMenu,
        cursor_x: f32,
        cursor_y: f32,
        theme: &Theme,
    ) {
        Self::draw_bookmark_dropdown(
            full,
            scale,
            phys_width,
            phys_height,
            button_x,
            button_y,
            24.0 * scale,
            &menu.items,
            menu.hover,
            false,
            cursor_x,
            cursor_y,
            theme,
        );
    }

    fn draw_bookmark_folder_dropdown(
        full: &mut Pixmap,
        scale: f32,
        phys_width: u32,
        phys_height: u32,
        menu: &BookmarkFolderMenu,
        cursor_x: f32,
        cursor_y: f32,
        theme: &Theme,
    ) {
        Self::draw_bookmark_dropdown(
            full,
            scale,
            phys_width,
            phys_height,
            menu.pill_x,
            menu.pill_y,
            menu.pill_w,
            &menu.items,
            menu.hover,
            true,
            cursor_x,
            cursor_y,
            theme,
        );
    }

    fn is_menu_item_checked(&self, item: &str) -> bool {
        match item {
            "Light" => self.settings.theme == incognidium_chrome::ThemeName::Light,
            "Dark" => self.settings.theme == incognidium_chrome::ThemeName::Dark,
            "System" => self.settings.theme == incognidium_chrome::ThemeName::System,
            "Bookmarks Bar" => self.settings.show_bookmarks_bar,
            "Status Bar" => self.settings.show_status_bar,
            "Toolbar Hints" => self.settings.show_toolbar_hints,
            "Full Screen" => self.is_fullscreen,
            _ => false,
        }
    }
    fn menu_dropdown_rect(
        &self,
        scale: f32,
        idx: usize,
        layout: &[(f32, f32, &str, &[MenuItem<'static>], Option<char>)],
    ) -> (f32, f32, f32, f32) {
        let (x, label_w, _label, items, _access_key) = layout[idx];
        let items: Vec<MenuItem<'static>> = if _label == "History" {
            self.history_dropdown_items()
        } else if _label == "Bookmarks" {
            self.bookmark_dropdown_items()
        } else if _label == "Tools" {
            self.tools_dropdown_items()
        } else {
            items.to_vec()
        };
        let line_h = 24.0 * scale;
        let pad = 14.0 * scale;
        let check_col = 16.0 * scale;
        let check_gap = 4.0 * scale;
        let max_text_w = items
            .iter()
            .map(|item| match item {
                MenuItem::Item(label, shortcut, _, _, display_override, _) => {
                    let display = display_override.unwrap_or(label);
                    let label_w = measure_toolbar_text(display, scale);
                    let base = check_col + check_gap + label_w;
                    match shortcut {
                        Some(shortcut) => base + pad + measure_toolbar_text(*shortcut, scale),
                        None => base,
                    }
                }
                MenuItem::Submenu(label, _, _) => {
                    let label_w = measure_toolbar_text(*label, scale);
                    check_col + check_gap + label_w + pad + measure_toolbar_text("▶", scale)
                }
            })
            .fold(0.0, f32::max);
        let dw = (max_text_w + pad * 4.0).max(label_w + 12.0 * scale);
        let dh = (items.len() as f32 * line_h + 12.0) * scale;
        let dx = x;
        let dy = MENU_BAR_HEIGHT as f32 * scale + 2.0 * scale;
        (dx, dy, dw, dh)
    }

    fn close_find_bar(&mut self) {
        self.find_bar_visible = false;
        self.find_query.clear();
        self.find_case_sensitive = false;
        self.find_matches.clear();
        self.find_current = 0;
        self.find_cursor_pos = 0;
        self.find_all_selected = false;
        self.find_select_start = 0;
        self.find_select_end = 0;
        self.find_cursor_blink_start = Instant::now();
        self.find_cursor_blink_phase = true;
        self.find_clear_rect = None;
        self.request_redraw();
    }

    fn clear_find_query(&mut self) {
        self.find_query.clear();
        self.find_matches.clear();
        self.find_current = 0;
        self.find_cursor_pos = 0;
        self.find_all_selected = false;
        self.find_select_start = 0;
        self.find_select_end = 0;
        self.find_cursor_blink_start = Instant::now();
        self.find_cursor_blink_phase = true;
        self.find_clear_rect = None;
        self.request_redraw();
    }

    fn draw_find_highlights(
        full: &mut Pixmap,
        scale: f32,
        matches: &[(f32, f32, f32, f32)],
        current: usize,
        theme: &Theme,
    ) {
        let mut paint = Paint::default();
        let (hr, hg, hb, ha) = theme.find_highlight;
        paint.set_color(Color::from_rgba8(hr, hg, hb, ha));
        let mut current_paint = Paint::default();
        let (cr, cg, cb, ca) = theme.find_current;
        current_paint.set_color(Color::from_rgba8(cr, cg, cb, ca));
        for (i, &(x, y, w, h)) in matches.iter().enumerate() {
            let sx = x * scale;
            let sy = y * scale + CONTENT_TOP_HEIGHT as f32 * scale;
            let sw = w * scale;
            let sh = h * scale;
            if let Some(rect) = Rect::from_xywh(sx, sy, sw.max(1.0), sh.max(1.0)) {
                let path = PathBuilder::from_rect(rect);
                let p = if i == current { &current_paint } else { &paint };
                full.fill_path(&path, p, FillRule::Winding, Transform::identity(), None);
            }
        }
    }

    fn draw_find_bar(
        &mut self,
        full: &mut Pixmap,
        scale: f32,
        phys_width: u32,
        phys_cursor_x: f32,
        phys_cursor_y: f32,
        status_bar_h: f32,
        query: &str,
        match_count: usize,
        current: usize,
        cursor_pos: usize,
        all_selected: bool,
        select_start: usize,
        select_end: usize,
        show_cursor: bool,
        case_sensitive: bool,
        theme: &Theme,
    ) {
        let h = 32.0 * scale;
        let pad = 8.0 * scale;
        let bar_w = (360.0 * scale).min(phys_width as f32);
        let x = phys_width as f32 - bar_w - pad;
        let y = full.height() as f32 - status_bar_h - h;
        let bg = theme.dropdown_bg;
        let border = theme.dropdown_border;
        let fg = theme.chrome_fg;
        draw_rounded_rect(full, x, y, bar_w, h, 6.0 * scale, bg.0, bg.1, bg.2);
        draw_rounded_rect_stroke(
            full,
            x,
            y,
            bar_w,
            h,
            6.0 * scale,
            1.0,
            border.0,
            border.1,
            border.2,
        );
        let btn_size = h * 0.55;
        let btn_y = y + (h - btn_size) * 0.5;
        let gap = 4.0 * scale;

        // Close button on the far right.
        let close_x = x + bar_w - pad - btn_size;
        let close_rect = (close_x, btn_y, btn_size, btn_size);
        let hovered = phys_cursor_x >= close_x
            && phys_cursor_x <= close_x + btn_size
            && phys_cursor_y >= btn_y
            && phys_cursor_y <= btn_y + btn_size;
        let close_bg = if hovered { theme.button_hover } else { bg };
        draw_rounded_rect(
            full,
            close_x,
            btn_y,
            btn_size,
            btn_size,
            3.0 * scale,
            close_bg.0,
            close_bg.1,
            close_bg.2,
        );
        if self.mouse_down && hovered {
            let shadow = theme.toolbar_shadow;
            draw_toolbar_rect(
                full,
                close_x + 1.0 * scale,
                btn_y + btn_size - 2.0 * scale,
                btn_size - 2.0 * scale,
                2.0 * scale,
                shadow.0,
                shadow.1,
                shadow.2,
            );
        }
        let cx = close_x + btn_size * 0.5;
        let cy = btn_y + btn_size * 0.5;
        let cross_r = btn_size * 0.22;
        draw_clear_icon(full, cx, cy, cross_r, fg);
        self.find_close_rect = Some(close_rect);

        // Case-sensitivity toggle to the left of navigation buttons.
        let case_x = close_x - btn_size - gap;
        let case_bg = if case_sensitive {
            theme.accent
        } else {
            theme.button_disabled
        };
        draw_rounded_rect(
            full,
            case_x,
            btn_y,
            btn_size,
            btn_size,
            3.0 * scale,
            case_bg.0,
            case_bg.1,
            case_bg.2,
        );
        let case_label = "Aa";
        let case_w = measure_toolbar_text(case_label, scale * 0.65);
        draw_toolbar_text(
            full,
            case_x + (btn_size - case_w) * 0.5,
            btn_y + btn_size * 0.72,
            case_label,
            if case_sensitive { 255 } else { fg.0 },
            if case_sensitive { 255 } else { fg.1 },
            if case_sensitive { 255 } else { fg.2 },
            scale * 0.65,
        );

        // Match counter to the left of the case toggle.
        let count_label = if match_count == 0 {
            "0/0".to_string()
        } else {
            format!("{}/{}", current + 1, match_count)
        };
        let count_scale = scale * 0.65;
        let count_text_w = measure_toolbar_text(&count_label, count_scale);
        let count_w = (count_text_w + 8.0 * scale).max(btn_size);
        let count_x = case_x - count_w - gap;

        // Next / previous match buttons to the left of the counter.
        let next_x = count_x - btn_size - gap;
        let prev_x = next_x - btn_size - gap;

        // Draw the match counter.
        let count_fg = if match_count == 0 {
            theme.button_disabled
        } else {
            fg
        };
        draw_toolbar_text(
            full,
            count_x + (count_w - count_text_w) * 0.5,
            btn_y + btn_size * 0.72,
            &count_label,
            count_fg.0,
            count_fg.1,
            count_fg.2,
            count_scale,
        );

        let chev_s = btn_size * 0.35;
        let chev_cy = btn_y + btn_size * 0.5;
        let chev_fg = if match_count == 0 {
            theme.button_disabled
        } else {
            fg
        };
        draw_rounded_rect(
            full,
            next_x,
            btn_y,
            btn_size,
            btn_size,
            3.0 * scale,
            bg.0,
            bg.1,
            bg.2,
        );
        draw_chevron(
            full,
            next_x + btn_size * 0.5 - chev_s * 0.5,
            chev_cy,
            chev_s,
            0.0,
            chev_fg,
        );
        draw_rounded_rect(
            full,
            prev_x,
            btn_y,
            btn_size,
            btn_size,
            3.0 * scale,
            bg.0,
            bg.1,
            bg.2,
        );
        draw_chevron(
            full,
            prev_x + btn_size * 0.5 + chev_s * 0.5,
            chev_cy,
            -chev_s,
            0.0,
            chev_fg,
        );

        let max_label_w = prev_x - x - pad * 2.0;
        let text_x = x + pad;
        let text_y = y + h * 0.68;
        let text_color = fg;

        if query.is_empty() && !all_selected && select_start == select_end {
            draw_toolbar_text(
                full,
                text_x,
                text_y,
                "Find in page...",
                theme.button_disabled.0,
                theme.button_disabled.1,
                theme.button_disabled.2,
                scale,
            );
        }

        let display_query = query.to_string();
        let mut label = display_query.clone();
        let clear_btn_size = 14.0 * scale;
        let clear_margin = 4.0 * scale;
        let show_clear = !query.is_empty();
        let available_text_w = if show_clear {
            (max_label_w - clear_btn_size - clear_margin).max(0.0)
        } else {
            max_label_w
        };
        // Trim from the left if the query overflows.
        while measure_toolbar_text(&label, scale) > available_text_w && label.len() > 1 {
            label.remove(0);
        }
        let visible_text = label.as_str();
        draw_toolbar_text(
            full,
            text_x,
            text_y,
            visible_text,
            text_color.0,
            text_color.1,
            text_color.2,
            scale,
        );

        // Inline clear button at the right end of the query text area.
        if show_clear {
            let clear_x = text_x + available_text_w + clear_margin * 0.5;
            let clear_y = y + (h - clear_btn_size) * 0.5;
            self.find_clear_rect = Some((clear_x, clear_y, clear_btn_size, clear_btn_size));
            let hovered = phys_cursor_x >= clear_x
                && phys_cursor_x <= clear_x + clear_btn_size
                && phys_cursor_y >= clear_y
                && phys_cursor_y <= clear_y + clear_btn_size;
            let clear_bg = if hovered { theme.button_hover } else { bg };
            draw_rounded_rect(
                full,
                clear_x,
                clear_y,
                clear_btn_size,
                clear_btn_size,
                3.0 * scale,
                clear_bg.0,
                clear_bg.1,
                clear_bg.2,
            );
            let cx = clear_x + clear_btn_size * 0.5;
            let cy = clear_y + clear_btn_size * 0.5;
            let cross_r = clear_btn_size * 0.22;
            draw_clear_icon(full, cx, cy, cross_r, fg);
        } else {
            self.find_clear_rect = None;
        }

        // Selection highlight.
        let has_range = select_start != select_end;
        let selection_active = all_selected || (has_range && !query.is_empty());
        if selection_active {
            let query_len = query.chars().count();
            let (sel_start, sel_end) = if all_selected {
                (0, query_len)
            } else {
                let s = select_start.min(select_end);
                let e = select_start.max(select_end).min(query_len);
                // Account for characters trimmed from the left of the label.
                let trim_chars = display_query
                    .chars()
                    .count()
                    .saturating_sub(visible_text.chars().count());
                (s.saturating_sub(trim_chars), e.saturating_sub(trim_chars))
            };
            let sel_x_offset =
                measure_text_range(visible_text, 0, sel_start, scale).min(max_label_w);
            let sel_w = measure_text_range(visible_text, sel_start, sel_end, scale)
                .min(max_label_w - sel_x_offset)
                .max(0.0);
            if sel_w > 0.0 {
                let accent = theme.accent;
                draw_rounded_rect(
                    full,
                    text_x + sel_x_offset,
                    y + 4.0 * scale,
                    sel_w,
                    h - 8.0 * scale,
                    2.0 * scale,
                    accent.0,
                    accent.1,
                    accent.2,
                );
                let selected_text: String = visible_text
                    .chars()
                    .skip(sel_start)
                    .take(sel_end - sel_start)
                    .collect();
                draw_toolbar_text(
                    full,
                    text_x + sel_x_offset,
                    text_y,
                    &selected_text,
                    0xff,
                    0xff,
                    0xff,
                    scale,
                );
            }
        }

        // Blinking caret when no selection and cursor is inside the visible text.
        if show_cursor && !all_selected && !has_range {
            let trim_chars = display_query
                .chars()
                .count()
                .saturating_sub(visible_text.chars().count());
            let visible_cursor_pos = cursor_pos.saturating_sub(trim_chars);
            let before: String = visible_text.chars().take(visible_cursor_pos).collect();
            let cx = text_x + measure_toolbar_text(&before, scale);
            if cx <= text_x + max_label_w + 1.0 * scale {
                draw_toolbar_rect(
                    full,
                    cx,
                    y + 5.0 * scale,
                    1.5 * scale,
                    h - 10.0 * scale,
                    text_color.0,
                    text_color.1,
                    text_color.2,
                );
            }
        }
    }

    fn draw_console_overlay(
        &self,
        full: &mut Pixmap,
        scale: f32,
        phys_width: u32,
        phys_height: u32,
        lines: &[String],
        scroll: f32,
        theme: &Theme,
    ) -> ((f32, f32, f32, f32), (f32, f32, f32, f32)) {
        let pad = 12.0 * scale;
        let line_h = 18.0 * scale;
        let header_h = 28.0 * scale;
        let overlay_w = (400.0 * scale)
            .min(phys_width as f32 - pad * 2.0)
            .max(120.0);
        let overlay_h = (240.0 * scale)
            .min(phys_height as f32 - self.chrome_height() as f32 * scale - pad * 2.0)
            .max(80.0);
        let x = phys_width as f32 - overlay_w - pad;
        // Position the logger at the bottom of the window, above the status bar,
        // so it sits below the page viewport rather than overlapping content.
        let y = phys_height as f32 - self.status_bar_height() as f32 * scale - overlay_h - pad;
        let bg = theme.dropdown_bg;
        let border = theme.dropdown_border;
        let fg = theme.chrome_fg;
        let accent = theme.accent;
        draw_rounded_rect(
            full,
            x,
            y,
            overlay_w,
            overlay_h,
            8.0 * scale,
            bg.0,
            bg.1,
            bg.2,
        );
        draw_rounded_rect_stroke(
            full,
            x,
            y,
            overlay_w,
            overlay_h,
            8.0 * scale,
            1.0,
            border.0,
            border.1,
            border.2,
        );

        // Header bar with title, copy button and clear button.
        draw_toolbar_rect(full, x, y, overlay_w, header_h, bg.0, bg.1, bg.2);
        let title = "Console";
        draw_toolbar_text(
            full,
            x + pad,
            y + header_h * 0.68,
            title,
            fg.0,
            fg.1,
            fg.2,
            scale * 0.8,
        );

        let copy_label = "Copy";
        let copy_text_scale = scale * 0.75;
        let copy_text_w = measure_toolbar_text(copy_label, copy_text_scale);
        let copy_btn_w = copy_text_w + pad * 1.5;
        let copy_btn_h = header_h * 0.72;
        let copy_btn_x = x + overlay_w - copy_btn_w - pad;
        let copy_btn_y = y + (header_h - copy_btn_h) * 0.5;
        draw_rounded_rect(
            full,
            copy_btn_x,
            copy_btn_y,
            copy_btn_w,
            copy_btn_h,
            4.0 * scale,
            accent.0,
            accent.1,
            accent.2,
        );
        draw_toolbar_text(
            full,
            copy_btn_x + pad * 0.75,
            copy_btn_y + copy_btn_h * 0.68,
            copy_label,
            255,
            255,
            255,
            copy_text_scale,
        );
        let copy_button_rect = (copy_btn_x, copy_btn_y, copy_btn_w, copy_btn_h);

        let clear_label = "Clear";
        let clear_text_w = measure_toolbar_text(clear_label, copy_text_scale);
        let clear_btn_w = clear_text_w + pad * 1.5;
        let clear_btn_h = copy_btn_h;
        let clear_btn_x = copy_btn_x - clear_btn_w - pad * 0.5;
        let clear_btn_y = copy_btn_y;
        draw_rounded_rect(
            full,
            clear_btn_x,
            clear_btn_y,
            clear_btn_w,
            clear_btn_h,
            4.0 * scale,
            accent.0,
            accent.1,
            accent.2,
        );
        draw_toolbar_text(
            full,
            clear_btn_x + pad * 0.75,
            clear_btn_y + clear_btn_h * 0.68,
            clear_label,
            255,
            255,
            255,
            copy_text_scale,
        );
        let clear_button_rect = (clear_btn_x, clear_btn_y, clear_btn_w, clear_btn_h);

        let content_top = y + header_h;
        let content_h = overlay_h - header_h;
        let visible_lines = (content_h / line_h).floor() as usize;
        let max_scroll = (lines.len().saturating_sub(visible_lines)) as f32 * line_h;
        let scroll = scroll.min(max_scroll).max(0.0);
        let start_idx = (scroll / line_h).floor() as usize;
        let max_w = overlay_w - pad * 2.0;
        for i in 0..visible_lines {
            let idx = start_idx + i;
            if idx >= lines.len() {
                break;
            }
            let text_y = content_top + pad * 0.5 + i as f32 * line_h + line_h * 0.68;
            let mut line = lines[idx].clone();
            while measure_toolbar_text(&line, scale * 0.75) > max_w && line.len() > 1 {
                line.pop();
            }
            draw_toolbar_text(full, x + pad, text_y, &line, fg.0, fg.1, fg.2, scale * 0.75);
        }

        let scroll_bar_w = 4.0 * scale;
        let scroll_bar_pad = 4.0 * scale;
        let scroll_bar_x = x + overlay_w - scroll_bar_w - scroll_bar_pad;
        let scroll_bar_y = content_top + scroll_bar_pad;
        let scroll_bar_h = (content_h - scroll_bar_pad * 2.0).max(8.0);
        draw_scrollbar(
            full,
            scroll_bar_x,
            scroll_bar_y,
            scroll_bar_w,
            scroll_bar_h,
            scroll,
            max_scroll,
            theme.toolbar_border,
            theme.chrome_fg,
            scroll_bar_w * 0.5,
        );
        (copy_button_rect, clear_button_rect)
    }

    fn draw_context_menu(
        full: &mut Pixmap,
        scale: f32,
        phys_width: u32,
        phys_height: u32,
        menu: &ContextMenu,
        theme: &Theme,
    ) {
        let pad = 8.0 * scale;
        let line_h = 24.0 * scale;
        let sep_h = 8.0 * scale;
        let item_w = (180.0 * scale).min(phys_width as f32 - pad * 2.0);
        let menu_h: f32 = menu
            .items
            .iter()
            .map(|item| match item {
                ContextMenuItem::Item(_) => line_h,
                ContextMenuItem::Separator => sep_h,
            })
            .sum::<f32>()
            + pad * 2.0;
        let mut x = menu.x;
        let mut y = menu.y;
        // Keep menu inside the window.
        if x + item_w + pad > phys_width as f32 {
            x = phys_width as f32 - item_w - pad;
        }
        if y + menu_h + pad > phys_height as f32 {
            y = phys_height as f32 - menu_h - pad;
        }
        let bg = theme.dropdown_bg;
        let border = theme.dropdown_border;
        let fg = theme.chrome_fg;
        let hover_bg = theme.dropdown_hover_bg;
        draw_rounded_rect(full, x, y, item_w, menu_h, 6.0 * scale, bg.0, bg.1, bg.2);
        draw_rounded_rect_stroke(
            full,
            x,
            y,
            item_w,
            menu_h,
            6.0 * scale,
            1.0,
            border.0,
            border.1,
            border.2,
        );
        let mut cy = y + pad;
        for (i, item) in menu.items.iter().enumerate() {
            match item {
                ContextMenuItem::Item(label) => {
                    if menu.hover == Some(i) {
                        draw_rounded_rect(
                            full,
                            x + 2.0 * scale,
                            cy,
                            item_w - 4.0 * scale,
                            line_h,
                            3.0 * scale,
                            hover_bg.0,
                            hover_bg.1,
                            hover_bg.2,
                        );
                    }
                    draw_toolbar_text(
                        full,
                        x + pad,
                        cy + line_h * 0.68,
                        label,
                        fg.0,
                        fg.1,
                        fg.2,
                        scale,
                    );
                    cy += line_h;
                }
                ContextMenuItem::Separator => {
                    let sep_y = cy + sep_h * 0.5;
                    draw_toolbar_rect(
                        full,
                        x + pad,
                        sep_y,
                        item_w - pad * 2.0,
                        1.0,
                        border.0,
                        border.1,
                        border.2,
                    );
                    cy += sep_h;
                }
            }
        }
    }

    fn context_menu_item_rect(&self, phys_x: f32, phys_y: f32) -> Option<usize> {
        let menu = self.context_menu.as_ref()?;
        let scale = self
            .window
            .as_ref()
            .map(|w| w.scale_factor() as f32)
            .unwrap_or(1.0)
            * self.zoom_factor;
        let phys_width = self.window.as_ref()?.inner_size().width as f32;
        let phys_height = self.window.as_ref()?.inner_size().height as f32;
        Self::context_menu_hit(menu, scale, phys_width, phys_height, phys_x, phys_y)
    }

    fn context_menu_hit(
        menu: &ContextMenu,
        scale: f32,
        phys_width: f32,
        phys_height: f32,
        phys_x: f32,
        phys_y: f32,
    ) -> Option<usize> {
        let pad = 8.0 * scale;
        let line_h = 24.0 * scale;
        let sep_h = 8.0 * scale;
        let item_w = (180.0 * scale).min(phys_width - pad * 2.0);
        let menu_h: f32 = menu
            .items
            .iter()
            .map(|item| match item {
                ContextMenuItem::Item(_) => line_h,
                ContextMenuItem::Separator => sep_h,
            })
            .sum::<f32>()
            + pad * 2.0;
        let mut x = menu.x;
        let mut y = menu.y;
        if x + item_w + pad > phys_width {
            x = phys_width - item_w - pad;
        }
        if y + menu_h + pad > phys_height {
            y = phys_height - menu_h - pad;
        }
        if phys_x >= x && phys_x <= x + item_w && phys_y >= y && phys_y <= y + menu_h {
            let mut row_y = y + pad;
            for (i, item) in menu.items.iter().enumerate() {
                let row_h = match item {
                    ContextMenuItem::Item(_) => line_h,
                    ContextMenuItem::Separator => sep_h,
                };
                if phys_y >= row_y && phys_y < row_y + row_h {
                    return match item {
                        ContextMenuItem::Item(_) => Some(i),
                        ContextMenuItem::Separator => None,
                    };
                }
                row_y += row_h;
            }
        }
        None
    }

    fn execute_context_menu_item(&mut self, item: ContextMenuItem) {
        let label = match item {
            ContextMenuItem::Item(label) => label,
            ContextMenuItem::Separator => return,
        };
        let is_address_bar = self
            .context_menu
            .as_ref()
            .map(|m| m.address_bar)
            .unwrap_or(false);
        if is_address_bar {
            self.execute_address_bar_context_menu_item(label);
            return;
        }
        match label {
            "Back" => self.go_back(),
            "Forward" => self.go_forward(),
            "Reload" => self.reload(),
            "Stop" => self.stop_loading(),
            "Reopen Closed Tab" => self.reopen_closed_tab(),
            "Open Link" => {
                if let Some(ref href) = self.context_menu.as_ref().and_then(|m| m.link_href.clone())
                {
                    if let Ok(resolved) = resolve_url(&self.current_url, href) {
                        self.navigate(&resolved);
                    }
                }
            }
            "Copy Link Address" => {
                if let Some(ref href) = self.context_menu.as_ref().and_then(|m| m.link_href.clone())
                {
                    let resolved =
                        resolve_url(&self.current_url, href).unwrap_or_else(|_| href.clone());
                    if let Some(cb) = self.clipboard.as_mut() {
                        let _ = cb.set_text(resolved);
                    }
                    self.button_hint = Some("Link address copied".to_string());
                    self.request_redraw();
                }
            }
            "Copy Link Text" => {
                if let Some(ref text) = self.context_menu.as_ref().and_then(|m| m.link_text.clone())
                {
                    if let Some(cb) = self.clipboard.as_mut() {
                        let _ = cb.set_text(text.clone());
                    }
                    self.button_hint = Some("Link text copied".to_string());
                    self.request_redraw();
                }
            }
            "Save Link As..." => {
                if let Some(ref href) = self.context_menu.as_ref().and_then(|m| m.link_href.clone())
                {
                    if let Ok(resolved) = resolve_url(&self.current_url, href) {
                        let suggested = self
                            .context_menu
                            .as_ref()
                            .and_then(|m| m.link_node_id)
                            .and_then(|id| self.link_download_attr(id));
                        self.start_download(&resolved, suggested.as_deref());
                        self.button_hint = Some("Download started".to_string());
                        self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
                        self.request_redraw();
                    }
                }
            }
            "Bookmark This Link" => {
                if let Some(ref href) = self.context_menu.as_ref().and_then(|m| m.link_href.clone())
                {
                    let resolved =
                        resolve_url(&self.current_url, href).unwrap_or_else(|_| href.clone());
                    let title = self.current_page_title();
                    self.add_bookmark_with_url(&resolved, &title);
                    self.button_hint = Some("Link bookmarked".to_string());
                    self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
                    self.request_redraw();
                }
            }
            "Open Image" => {
                if let Some(ref src) = self.context_menu.as_ref().and_then(|m| m.image_src.clone())
                {
                    if let Ok(resolved) = resolve_url(&self.current_url, src) {
                        self.navigate(&resolved);
                    }
                }
            }
            "Copy Image" => {
                if let Some(ref src) = self.context_menu.as_ref().and_then(|m| m.image_src.clone())
                {
                    let resolved =
                        resolve_url(&self.current_url, src).unwrap_or_else(|_| src.clone());
                    if let Some(img) = self.image_cache.get(&resolved).cloned() {
                        if let Some(cb) = self.clipboard.as_mut() {
                            let clip_img = arboard::ImageData {
                                width: img.width as usize,
                                height: img.height as usize,
                                bytes: std::borrow::Cow::Owned(img.pixels),
                            };
                            let _ = cb.set_image(clip_img);
                        }
                        self.button_hint = Some("Image copied".to_string());
                    } else {
                        self.button_hint = Some("Image not loaded yet".to_string());
                    }
                    self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
                    self.request_redraw();
                }
            }
            "Copy Image Address" => {
                if let Some(ref src) = self.context_menu.as_ref().and_then(|m| m.image_src.clone())
                {
                    let resolved =
                        resolve_url(&self.current_url, src).unwrap_or_else(|_| src.clone());
                    if let Some(cb) = self.clipboard.as_mut() {
                        let _ = cb.set_text(resolved);
                    }
                    self.button_hint = Some("Image address copied".to_string());
                    self.request_redraw();
                }
            }
            "Save Image As..." => {
                if let Some(ref src) = self.context_menu.as_ref().and_then(|m| m.image_src.clone())
                {
                    if let Ok(resolved) = resolve_url(&self.current_url, src) {
                        self.start_download(&resolved, None);
                        self.button_hint = Some("Download started".to_string());
                        self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
                        self.request_redraw();
                    }
                }
            }
            "Bookmark This Page" => {
                self.add_bookmark();
                self.button_hint = Some("Bookmarked".to_string());
                self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
                self.request_redraw();
            }
            "Open" => {
                if let Some(ref url) = self
                    .context_menu
                    .as_ref()
                    .and_then(|m| m.bookmark_url.clone())
                {
                    self.navigate(url);
                }
            }
            "Edit" => {
                if let Some(ref url) = self
                    .context_menu
                    .as_ref()
                    .and_then(|m| m.bookmark_url.clone())
                {
                    self.navigate(&format!(
                        "about:bookmarks?edit={}",
                        urlencoding::encode(url)
                    ));
                }
            }
            "Copy URL" => {
                if let Some(ref url) = self
                    .context_menu
                    .as_ref()
                    .and_then(|m| m.bookmark_url.clone())
                {
                    if let Some(cb) = self.clipboard.as_mut() {
                        let _ = cb.set_text(url.clone());
                    }
                    self.button_hint = Some("Bookmark URL copied".to_string());
                    self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
                    self.request_redraw();
                }
            }
            "Delete" => {
                if let Some(ref url) = self
                    .context_menu
                    .as_ref()
                    .and_then(|m| m.bookmark_url.clone())
                {
                    if self.bookmark_delete_confirm_url.as_deref() == Some(url.as_str()) {
                        self.bookmark_delete_confirm_url = None;
                        self.remove_bookmark_by_url(url);
                    } else {
                        self.bookmark_delete_confirm_url = Some(url.clone());
                        self.button_hint = Some("Click Delete again to confirm".to_string());
                        self.button_hint_until = Some(Instant::now() + Duration::from_secs(3));
                        self.request_redraw();
                    }
                }
            }
            "Show Bookmarks" => {
                self.navigate("about:bookmarks");
            }
            "Show Folder in Bookmarks" => {
                if let Some(ref folder) = self
                    .context_menu
                    .as_ref()
                    .and_then(|m| m.bookmark_folder.clone())
                {
                    self.navigate(&format!(
                        "about:bookmarks?folder={}",
                        urlencoding::encode(folder)
                    ));
                }
            }
            "New Folder" => {
                let base_name = "New Folder";
                let mut name = base_name.to_string();
                let mut suffix = 1;
                while self.bookmarks.iter().any(|b| {
                    is_bookmark_folder(&b.url)
                        && bookmark_folder_name(&b.url).as_deref() == Some(name.as_str())
                }) {
                    suffix += 1;
                    name = format!("{} ({})", base_name, suffix);
                }
                self.bookmarks.push(new_folder_bookmark(&name));
                if let Err(e) = save_bookmarks(&self.bookmarks) {
                    eprintln!("Failed to save new folder: {e}");
                }
                self.refresh_bookmark_menu_items();
                self.button_hint = Some(format!("Created folder: {name}"));
                self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
                self.navigate(&format!(
                    "about:bookmarks?edit={}",
                    urlencoding::encode(&folder_url(&name))
                ));
            }
            "Save Page As..." => {
                self.save_current_page();
            }
            "View Page Source" => {
                self.navigate("about:source");
            }
            "Cut" => {
                if let Some(selected) = self.address_selection_text() {
                    if let Some(cb) = self.clipboard.as_mut() {
                        let _ = cb.set_text(selected);
                    }
                    self.replace_address_selection("");
                    self.button_hint = Some("Cut".to_string());
                    self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
                    self.request_redraw();
                }
            }
            "Search for Selection" => {
                if !self.selection.text.is_empty() {
                    let query = self.selection.text.clone();
                    let url = resolve_search_or_url(&self.settings, &query);
                    self.navigate(&url);
                }
            }
            "Copy" => {
                let to_copy = if !self.selection.text.is_empty() {
                    self.selection.text.clone()
                } else {
                    self.address_selection_text()
                        .unwrap_or_else(|| self.address_text.clone())
                };
                if let Some(cb) = self.clipboard.as_mut() {
                    let _ = cb.set_text(to_copy);
                }
                if !self.selection.text.is_empty() {
                    self.button_hint = Some("Copied selection".to_string());
                    self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
                } else {
                    self.address_copy_hint_until =
                        Some(Instant::now() + Duration::from_millis(1500));
                }
                self.request_redraw();
            }
            "Paste" => {
                if let Some(text) = self.clipboard.as_mut().and_then(|cb| cb.get_text().ok()) {
                    let filtered: String =
                        text.chars().filter(|c| *c >= ' ' && *c != '\x7f').collect();
                    self.replace_address_selection(&filtered);
                    self.address_all_selected = false;
                }
            }
            "Paste and Go" => {
                if let Some(text) = self.clipboard.as_mut().and_then(|cb| cb.get_text().ok()) {
                    let text = text.trim().to_string();
                    if !text.is_empty() {
                        self.address_text = text.clone();
                        self.cursor_pos = self.address_text.len();
                        self.address_all_selected = false;
                        self.address_select_start = 0;
                        self.address_select_end = 0;
                        self.address_suggestions.clear();
                        self.address_suggestion_index = None;
                        let resolved = resolve_search_or_url(&self.settings, &self.address_text);
                        self.address_focused = false;
                        self.navigate(&resolved);
                    }
                }
            }
            "Select All" => {
                let is_address_bar = self
                    .context_menu
                    .as_ref()
                    .map(|m| m.address_bar)
                    .unwrap_or(false);
                if is_address_bar {
                    self.address_all_selected = true;
                    self.address_select_start = 0;
                    self.address_select_end = self.address_text.len();
                    self.cursor_pos = self.address_text.len();
                } else {
                    self.selection.select_all_page();
                    let text = self.selection.collect_text(&self.flat_boxes);
                    self.selection.text = text;
                }
                self.request_redraw();
            }
            _ => {}
        }
    }

    fn execute_address_bar_context_menu_item(&mut self, item: &str) {
        match item {
            "Cut" => {
                if let Some(selected) = self.address_selection_text() {
                    if let Some(cb) = self.clipboard.as_mut() {
                        let _ = cb.set_text(selected);
                    }
                    self.replace_address_selection("");
                    self.button_hint = Some("Cut".to_string());
                    self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
                    self.request_redraw();
                }
            }
            "Copy" => {
                let to_copy = self
                    .address_selection_text()
                    .unwrap_or_else(|| self.address_text.clone());
                if let Some(cb) = self.clipboard.as_mut() {
                    let _ = cb.set_text(to_copy);
                }
                self.address_copy_hint_until = Some(Instant::now() + Duration::from_millis(1500));
                self.request_redraw();
            }
            "Paste" => {
                if let Some(text) = self.clipboard.as_mut().and_then(|cb| cb.get_text().ok()) {
                    let filtered: String =
                        text.chars().filter(|c| *c >= ' ' && *c != '\x7f').collect();
                    self.replace_address_selection(&filtered);
                    self.address_all_selected = false;
                }
            }
            "Paste and Go" => {
                if let Some(text) = self.clipboard.as_mut().and_then(|cb| cb.get_text().ok()) {
                    let text = text.trim().to_string();
                    if !text.is_empty() {
                        self.address_text = text.clone();
                        self.cursor_pos = self.address_text.len();
                        self.address_all_selected = false;
                        self.address_select_start = 0;
                        self.address_select_end = 0;
                        self.address_suggestions.clear();
                        self.address_suggestion_index = None;
                        let resolved = resolve_search_or_url(&self.settings, &self.address_text);
                        self.address_focused = false;
                        self.navigate(&resolved);
                    }
                }
            }
            "Select All" => {
                self.address_all_selected = true;
                self.address_select_start = 0;
                self.address_select_end = self.address_text.len();
                self.cursor_pos = self.address_text.len();
                self.request_redraw();
            }
            "Copy Page Address" => {
                let url = self.current_url.clone();
                if let Some(cb) = self.clipboard.as_mut() {
                    let _ = cb.set_text(url);
                }
                self.button_hint = Some("Copied page address".to_string());
                self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
                self.request_redraw();
            }
            _ => {}
        }
    }

    /// Return the currently selected address-bar text, if any.
    fn address_selection_text(&self) -> Option<String> {
        if self.address_all_selected {
            Some(self.address_text.clone())
        } else if self.address_select_start != self.address_select_end {
            let start = self.address_select_start.min(self.address_select_end);
            let end = self.address_select_start.max(self.address_select_end);
            Some(self.address_text[start..end].to_string())
        } else {
            None
        }
    }

    /// Replace the current address-bar selection with the given text.
    fn replace_address_selection(&mut self, replacement: &str) {
        let (start, end) = if self.address_all_selected {
            (0, self.address_text.len())
        } else if self.address_select_start != self.address_select_end {
            let start = self.address_select_start.min(self.address_select_end);
            let end = self.address_select_start.max(self.address_select_end);
            (start, end)
        } else {
            (self.cursor_pos, self.cursor_pos)
        };
        self.address_text.replace_range(start..end, replacement);
        self.cursor_pos = start + replacement.len();
        self.address_all_selected = false;
        self.address_select_start = self.cursor_pos;
        self.address_select_end = self.cursor_pos;
        self.refresh_address_suggestions();
        self.request_redraw();
    }

    fn leak_string(s: String) -> &'static str {
        Box::leak(s.into_boxed_str())
    }

    /// Rebuild the cached recent-history menu items shown in the History dropdown.
    fn refresh_history_menu_items(&mut self) {
        const MAX_RECENT: usize = 10;
        let mut items = Vec::new();
        for h in self.history_entries.iter().rev().take(MAX_RECENT) {
            let url = Self::leak_string(h.url.clone());
            let title_raw = h.title.trim();
            let title = if title_raw.is_empty() {
                url
            } else {
                Self::leak_string(Self::truncate_display(title_raw, 60).to_string())
            };
            items.push(MenuItem::Item(url, None, false, false, Some(title), None));
        }
        if let Some(last) = items.last_mut() {
            if let MenuItem::Item(_, _, ref mut sep, _, _, _) = last {
                *sep = true;
            }
        }
        self.history_menu_items = items;
    }

    fn truncate_display(s: &str, max_chars: usize) -> String {
        let count = s.chars().count();
        if count <= max_chars {
            s.to_string()
        } else {
            let mut out = String::with_capacity(max_chars);
            for (i, c) in s.chars().enumerate() {
                if i >= max_chars - 1 {
                    break;
                }
                out.push(c);
            }
            out.push('…');
            out
        }
    }

    /// Return the History menu children, with recent entries inserted after the
    /// static navigation items and before Show All History.
    fn history_dropdown_items(&self) -> Vec<MenuItem<'static>> {
        let base = MENU_BAR
            .iter()
            .find_map(|entry| match entry {
                MenuItem::Submenu("History", _, children) => Some(*children),
                _ => None,
            })
            .unwrap_or(&[]);
        let mut children = base.to_vec();
        if self.history_menu_items.is_empty() {
            children.splice(
                3..3,
                [MenuItem::Item(
                    "No recent history",
                    None,
                    false,
                    true,
                    None,
                    None,
                )],
            );
        } else {
            children.splice(3..3, self.history_menu_items.iter().copied());
        }
        children
    }

    /// Rebuild the cached bookmark menu tree shown in the Bookmarks dropdown.
    ///
    /// Folders become submenus; uncategorized bookmarks are listed directly.
    /// Folder placeholder entries are included as submenus even when empty so
    /// they remain accessible from the menu bar.
    fn refresh_bookmark_menu_items(&mut self) {
        const MAX_RECENT: usize = 10;
        let mut root: Vec<MenuItem<'static>> = Vec::new();

        // Collect recent uncategorized bookmarks for the top level.
        for b in self.bookmarks.iter().rev().take(MAX_RECENT) {
            if !is_bookmark_folder(&b.url)
                && b.folder
                    .as_deref()
                    .map(|f| f.trim())
                    .unwrap_or("")
                    .is_empty()
            {
                let url = Self::leak_string(b.url.clone());
                let title_raw = b.title.trim();
                let title = if title_raw.is_empty() {
                    url
                } else {
                    Self::leak_string(Self::truncate_display(title_raw, 60).to_string())
                };
                root.push(MenuItem::Item(url, None, false, false, Some(title), None));
            }
        }

        // Collect folders in the order they first appear among recent bookmarks.
        let mut seen_folders: Vec<String> = Vec::new();
        for b in self.bookmarks.iter().rev().take(MAX_RECENT) {
            let folder_opt: Option<String> = if is_bookmark_folder(&b.url) {
                bookmark_folder_name(&b.url)
            } else {
                b.folder.as_ref().map(|f| f.trim().to_string())
            };
            let folder = match folder_opt {
                Some(ref f) if !f.is_empty() => f.clone(),
                _ => continue,
            };
            if seen_folders.contains(&folder) {
                continue;
            }
            seen_folders.push(folder.clone());

            let mut children: Vec<MenuItem<'static>> = Vec::new();
            for fb in self.bookmarks.iter().rev() {
                if is_bookmark_folder(&fb.url) {
                    continue;
                }
                if fb.folder.as_deref().map(|f| f.trim()).unwrap_or("") == folder.as_str() {
                    let url = Self::leak_string(fb.url.clone());
                    let title_raw = fb.title.trim();
                    let title = if title_raw.is_empty() {
                        url
                    } else {
                        Self::leak_string(Self::truncate_display(title_raw, 60).to_string())
                    };
                    children.push(MenuItem::Item(url, None, false, false, Some(title), None));
                }
            }
            let label = Self::leak_string(Self::truncate_display(&folder, 60).to_string());
            root.push(MenuItem::Submenu(
                label,
                None,
                Self::leak_menu_slice(children),
            ));
        }

        if let Some(last) = root.last_mut() {
            if let MenuItem::Item(_, _, ref mut sep, _, _, _) = last {
                *sep = true;
            }
        }
        self.bookmark_menu_items = root;
    }
    fn leak_menu_slice(items: Vec<MenuItem<'static>>) -> &'static [MenuItem<'static>] {
        let boxed: Box<[MenuItem<'static>]> = items.into_boxed_slice();
        Box::leak(boxed)
    }

    /// Return the Bookmarks menu children, with the folder tree inserted after the
    /// static navigation items and before Import/Export.
    fn bookmark_dropdown_items(&self) -> Vec<MenuItem<'static>> {
        let base = MENU_BAR
            .iter()
            .find_map(|entry| match entry {
                MenuItem::Submenu("Bookmarks", _, children) => Some(*children),
                _ => None,
            })
            .unwrap_or(&[]);
        let mut children = base.to_vec();
        if self.bookmark_menu_items.is_empty() {
            children.splice(
                3..3,
                [MenuItem::Item(
                    "No bookmarks yet",
                    None,
                    false,
                    true,
                    None,
                    None,
                )],
            );
        } else {
            children.splice(3..3, self.bookmark_menu_items.iter().copied());
        }
        children
    }

    /// Rebuild the cached recent-download items shown in the Tools dropdown.
    fn refresh_download_menu_items(&mut self) {
        const MAX_RECENT: usize = 10;
        let mut items = Vec::new();
        for (idx, d) in self
            .downloads
            .items()
            .iter()
            .enumerate()
            .rev()
            .take(MAX_RECENT)
        {
            let url = Self::leak_string(format!("about:downloads?show={}", idx));
            let display = if d.filename.is_empty() {
                &d.url
            } else {
                &d.filename
            };
            let display = Self::leak_string(Self::truncate_display(display, 60).to_string());
            items.push(MenuItem::Item(url, None, false, false, Some(display), None));
        }
        if let Some(last) = items.last_mut() {
            if let MenuItem::Item(_, _, ref mut sep, _, _, _) = last {
                *sep = true;
            }
        }
        self.download_menu_items = items;
        // Keep the downloads badge/toolbar in sync.
        self.request_redraw();
    }

    /// Return the Tools menu children, with recent downloads inserted after the
    /// static file actions and before Toolbar Hints.
    fn tools_dropdown_items(&self) -> Vec<MenuItem<'static>> {
        let base = MENU_BAR
            .iter()
            .find_map(|entry| match entry {
                MenuItem::Submenu("Tools", _, children) => Some(*children),
                _ => None,
            })
            .unwrap_or(&[]);
        let mut children = base.to_vec();
        // Static Tools items: Settings(0), Downloads(1), Open Downloads Folder(2),
        // Clear Browsing Data...(3), separator(4).
        if self.download_menu_items.is_empty() {
            children.splice(
                4..4,
                [MenuItem::Item(
                    "No recent downloads",
                    None,
                    false,
                    true,
                    None,
                    None,
                )],
            );
        } else {
            children.splice(4..4, self.download_menu_items.iter().copied());
        }
        children
    }

    /// Move the cursor to the start of the previous word in a character slice.
    fn prev_word_boundary(chars: &[char], pos: usize) -> usize {
        if pos == 0 {
            return 0;
        }
        let mut i = pos;
        // Skip trailing whitespace.
        while i > 0 && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        if i == 0 {
            return 0;
        }
        let first_is_alnum = chars[i - 1].is_alphanumeric();
        while i > 0
            && ((first_is_alnum && chars[i - 1].is_alphanumeric())
                || (!first_is_alnum && !chars[i - 1].is_whitespace()))
        {
            i -= 1;
        }
        i
    }

    /// Move the cursor to the end of the next word in a character slice.
    fn next_word_boundary(chars: &[char], pos: usize) -> usize {
        if pos >= chars.len() {
            return chars.len();
        }
        let mut i = pos;
        // Skip leading whitespace.
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            return chars.len();
        }
        let first_is_alnum = chars[i].is_alphanumeric();
        while i < chars.len()
            && ((first_is_alnum && chars[i].is_alphanumeric())
                || (!first_is_alnum && !chars[i].is_whitespace()))
        {
            i += 1;
        }
        i
    }

    fn add_bookmark_with_url(&mut self, url: &str, title: &str) {
        let trimmed = title.trim();
        let display_title = if trimmed.is_empty() { url } else { trimmed };
        let created = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let entry = Bookmark {
            title: display_title.to_string(),
            url: url.to_string(),
            created_at: created,
            folder: None,
        };
        self.bookmarks.retain(|b| b.url != entry.url);
        self.bookmarks.push(entry);
        if let Err(e) = save_bookmarks(&self.bookmarks) {
            eprintln!("Failed to save bookmarks: {e}");
        }
        self.refresh_bookmark_menu_items();
    }

    /// Decode the folder name from a bookmark-bar folder pill URL.
    fn decode_bookmark_folder_url(&self, url: &str) -> Option<String> {
        let encoded = url.strip_prefix("about:bookmarks?folder=")?;
        urlencoding::decode(encoded).ok().map(|s| s.into_owned())
    }

    /// Remove all bookmarks matching `url`, persist, and refresh UI state.
    fn remove_bookmark_by_url(&mut self, url: &str) -> bool {
        let before = self.bookmarks.len();
        self.bookmarks.retain(|b| b.url != url);
        let removed = self.bookmarks.len() != before;
        if removed {
            if let Err(e) = save_bookmarks(&self.bookmarks) {
                eprintln!("Failed to save bookmarks: {e}");
            }
            self.refresh_bookmark_menu_items();
            self.button_hint = Some("Bookmark removed".to_string());
            self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
            self.request_redraw();
        }
        removed
    }

    /// Copy the current bookmarks as JSON to the clipboard for backup or migration.
    fn export_bookmarks_to_clipboard(&mut self) {
        let json = match serde_json::to_string_pretty(&self.bookmarks) {
            Ok(j) => j,
            Err(e) => {
                self.button_hint = Some(format!("Export failed: {e}"));
                self.button_hint_until = Some(Instant::now() + Duration::from_secs(3));
                self.request_redraw();
                return;
            }
        };
        if let Some(cb) = self.clipboard.as_mut() {
            if let Err(e) = cb.set_text(json) {
                self.button_hint = Some(format!("Clipboard failed: {e}"));
            } else {
                self.button_hint = Some(format!(
                    "Exported {} bookmarks to clipboard",
                    self.bookmarks.len()
                ));
            }
        } else {
            self.button_hint = Some("Clipboard unavailable".to_string());
        }
        self.button_hint_until = Some(Instant::now() + Duration::from_secs(3));
        self.request_redraw();
    }

    /// Import bookmarks from JSON on the clipboard, merging by URL.
    fn import_bookmarks_from_clipboard(&mut self) {
        let text = match self.clipboard.as_mut().and_then(|cb| cb.get_text().ok()) {
            Some(t) => t,
            None => {
                self.button_hint = Some("Clipboard unavailable".to_string());
                self.button_hint_until = Some(Instant::now() + Duration::from_secs(3));
                self.request_redraw();
                return;
            }
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            self.button_hint = Some("Clipboard empty".to_string());
            self.button_hint_until = Some(Instant::now() + Duration::from_secs(3));
            self.request_redraw();
            return;
        }
        match serde_json::from_str::<Vec<Bookmark>>(trimmed) {
            Err(e) => {
                self.button_hint = Some(format!("Import failed: {e}"));
            }
            Ok(items) => {
                let mut imported = 0usize;
                for b in items {
                    if b.url.trim().is_empty() {
                        continue;
                    }
                    self.bookmarks.retain(|x| x.url != b.url);
                    self.bookmarks.push(b);
                    imported += 1;
                }
                if let Err(e) = save_bookmarks(&self.bookmarks) {
                    eprintln!("Failed to save imported bookmarks: {e}");
                }
                self.refresh_bookmark_menu_items();
                self.layout_dirty = true;
                self.button_hint = Some(format!("Imported {imported} bookmarks"));
            }
        }
        self.button_hint_until = Some(Instant::now() + Duration::from_secs(3));
        self.request_redraw();
    }

    fn bookmark_overflow_item_at(&self, phys_x: f32, phys_y: f32) -> Option<usize> {
        let menu = self.bookmark_overflow_menu.as_ref()?;
        // Find the overflow button rect stored with an empty URL.
        let (_, btn_x, btn_y, _, _) = self
            .bookmark_hit_rects
            .iter()
            .find(|(url, _, _, _, _)| url.is_empty())?;
        let scale = self
            .window
            .as_ref()
            .map(|w| w.scale_factor() as f32)
            .unwrap_or(1.0)
            * self.zoom_factor;
        let pad = 8.0 * scale;
        let line_h = 24.0 * scale;
        let phys_width = self.window.as_ref()?.inner_size().width;
        let phys_height = self.window.as_ref()?.inner_size().height;
        let item_w = (200.0 * scale).min(phys_width as f32 - pad * 2.0);
        let dw = item_w;
        let dh = (menu.items.len() as f32 * line_h + pad * 2.0)
            .min((phys_height as f32).max(line_h + pad * 2.0) - btn_y - pad * 4.0)
            .max(line_h + pad * 2.0);
        let mut dx = btn_x + 24.0 * scale - dw;
        if dx < pad {
            dx = pad;
        }
        if dx + dw > phys_width as f32 - pad {
            dx = phys_width as f32 - dw - pad;
        }
        let mut dy = btn_y + 18.0 * scale + 2.0 * scale;
        if dy + dh > phys_height as f32 - pad {
            dy = (phys_height as f32 - dh - pad).max(pad);
        }
        if phys_x >= dx && phys_x <= dx + dw && phys_y >= dy && phys_y <= dy + dh {
            let idx = ((phys_y - dy - pad) / line_h).floor() as usize;
            if idx < menu.items.len() {
                return Some(idx);
            }
        }
        None
    }

    fn bookmark_overflow_dropdown_rect(&self) -> Option<(f32, f32, f32, f32)> {
        let menu = self.bookmark_overflow_menu.as_ref()?;
        let scale = self
            .window
            .as_ref()
            .map(|w| w.scale_factor() as f32)
            .unwrap_or(1.0)
            * self.zoom_factor;
        let (_, btn_x, btn_y, _, _) = self
            .bookmark_hit_rects
            .iter()
            .find(|(url, _, _, _, _)| url.is_empty())?;
        let phys_width = self.window.as_ref()?.inner_size().width as f32;
        let phys_height = self.window.as_ref()?.inner_size().height as f32;
        let pad = 8.0 * scale;
        let line_h = 24.0 * scale;
        let item_w = (200.0 * scale).min(phys_width - pad * 2.0);
        let dw = item_w;
        let dh = (menu.items.len() as f32 * line_h + pad * 2.0)
            .min((phys_height).max(line_h + pad * 2.0) - btn_y - pad * 4.0)
            .max(line_h + pad * 2.0);
        let mut dx = btn_x + 24.0 * scale - dw;
        if dx < pad {
            dx = pad;
        }
        if dx + dw > phys_width - pad {
            dx = phys_width - dw - pad;
        }
        let mut dy = btn_y + 18.0 * scale + 2.0 * scale;
        if dy + dh > phys_height - pad {
            dy = (phys_height - dh - pad).max(pad);
        }
        Some((dx, dy, dw, dh))
    }

    fn bookmark_folder_dropdown_rect(&self) -> Option<(f32, f32, f32, f32)> {
        let menu = self.bookmark_folder_menu.as_ref()?;
        let scale = self
            .window
            .as_ref()
            .map(|w| w.scale_factor() as f32)
            .unwrap_or(1.0)
            * self.zoom_factor;
        let phys_width = self.window.as_ref()?.inner_size().width;
        let phys_height = self.window.as_ref()?.inner_size().height;
        Some(Self::bookmark_dropdown_rect(
            scale,
            phys_width,
            phys_height,
            menu.pill_x,
            menu.pill_y,
            menu.pill_w,
            menu.items.len(),
            true,
        ))
    }

    fn bookmark_folder_item_at(&self, phys_x: f32, phys_y: f32) -> Option<usize> {
        let menu = self.bookmark_folder_menu.as_ref()?;
        let (dx, dy, dw, dh) = self.bookmark_folder_dropdown_rect()?;
        let scale = self
            .window
            .as_ref()
            .map(|w| w.scale_factor() as f32)
            .unwrap_or(1.0)
            * self.zoom_factor;
        let pad = 8.0 * scale;
        let line_h = 24.0 * scale;
        if phys_x >= dx && phys_x <= dx + dw && phys_y >= dy && phys_y <= dy + dh {
            let idx = ((phys_y - dy - pad) / line_h).floor() as usize;
            if idx < menu.items.len() {
                return Some(idx);
            }
        }
        None
    }

    fn handle_menu_bar_click(&mut self, x: f32, y: f32) -> bool {
        let scale = self
            .window
            .as_ref()
            .map(|w| w.scale_factor() as f32)
            .unwrap_or(1.0)
            * self.zoom_factor;
        // Clicking the menu bar dismisses any open bookmark dropdowns.
        self.bookmark_overflow_menu = None;
        self.bookmark_folder_menu = None;
        let layout = Self::menu_bar_layout(scale);
        // Check dropdown first if a menu is open
        if let Some(idx) = self.menu_active {
            let (dx, dy, dw, dh) = self.menu_dropdown_rect(scale, idx, &layout);
            let line_h = 24.0 * scale;
            let inside_dropdown = x >= dx && x <= dx + dw && y >= dy && y <= dy + dh;
            if inside_dropdown {
                let rel_y = y - dy - 6.0 * scale;
                let item_idx = (rel_y / line_h).floor() as usize;
                let (_, _, label, items, _) = layout[idx];
                let items: Vec<MenuItem<'static>> = if label == "History" {
                    self.history_dropdown_items()
                } else if label == "Bookmarks" {
                    self.bookmark_dropdown_items()
                } else if label == "Tools" {
                    self.tools_dropdown_items()
                } else {
                    items.to_vec()
                };
                if item_idx < items.len() {
                    if let MenuItem::Item(label, _, _, _, display_override, _) = items[item_idx] {
                        if display_override.is_some() {
                            self.navigate(label);
                        } else {
                            self.execute_menu_item(label);
                        }
                    }
                }
                self.menu_active = None;
                self.menu_item_hover = None;
                self.request_redraw();
                return true;
            }
            // Click outside dropdown closes it, but might land on another label below
            self.menu_active = None;
            self.menu_item_hover = None;
            // If the click was in the toolbar area, keep processing so toolbar buttons
            // still work while a menu was open.
            let toolbar_top = MENU_BAR_HEIGHT as f32 * scale;
            let toolbar_bottom = CONTENT_TOP_HEIGHT as f32 * scale;
            if y >= toolbar_top && y < toolbar_bottom {
                return false;
            }
        }
        // Check top-level labels
        if let Some(idx) = layout
            .iter()
            .position(|(x0, w, _, _, _)| x >= *x0 && x <= x0 + w)
        {
            self.menu_active = Some(idx);
            self.menu_item_hover = None;
            self.request_redraw();
            return true;
        }
        false
    }

    fn execute_menu_item(&mut self, item: &str) {
        match item {
            "Back" => self.go_back(),
            "Forward" => self.go_forward(),
            "Reload" => self.reload(),
            "Hard Reload" => self.hard_reload(),
            "Stop" => self.stop_loading(),
            "Home" => {
                let home = self.settings.homepage.clone();
                self.navigate(&home);
            }
            "New Window" => {
                // A new window is outside the single-window shell's scope; open
                // the configured homepage in the current window instead.
                let home = self.settings.homepage.clone();
                self.navigate(&home);
            }
            "New Tab" => {
                // Ctrl+T opens the built-in start page so users get search,
                // bookmarks, history, and recently closed tabs at a glance.
                self.navigate("about:home");
            }
            "Open Location..." => self.focus_address_bar(),
            "Close Window" => {
                if let Some(ref w) = self.window {
                    w.request_redraw();
                }
                std::process::exit(0);
            }
            "Quit" => {
                if self.confirm_exit() {
                    if let Some(ref w) = self.window {
                        w.request_redraw();
                    }
                    std::process::exit(0);
                }
            }
            "Add Bookmark" => {
                self.add_bookmark();
                self.button_hint = Some("Bookmarked".to_string());
                self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
                self.navigate("about:bookmarks");
            }
            "Use Current Page as Homepage" => {
                self.settings.homepage = self.current_url.clone();
                if let Err(e) = save_settings(&self.settings) {
                    eprintln!("Failed to save homepage: {e}");
                }
                self.button_hint = Some("Homepage updated".to_string());
                self.request_redraw();
            }
            "Show Bookmarks" => self.navigate("about:bookmarks"),
            "Import Bookmarks" => self.import_bookmarks_from_clipboard(),
            "Export Bookmarks" => self.export_bookmarks_to_clipboard(),
            "Clear Bookmarks" => self.clear_bookmarks(),
            "Undo" => {
                // No undo stack yet; report that it is not available.
                self.button_hint = Some("Undo not available".to_string());
                self.request_redraw();
            }
            "Show All History" => self.navigate("about:history"),
            "Clear Recent History" => self.clear_recent_history(),
            "Clear History" => self.clear_history(),
            "Reopen Closed Tab" => self.reopen_closed_tab(),
            "Settings" => self.navigate("about:settings"),
            "Downloads" => self.navigate("about:downloads"),
            "Find" => {
                if self.find_bar_visible {
                    self.close_find_bar();
                } else {
                    self.find_bar_visible = true;
                    self.find_cursor_pos = self.find_query.len();
                    self.find_all_selected = false;
                    self.find_select_start = 0;
                    self.find_select_end = 0;
                    self.find_cursor_blink_start = Instant::now();
                    self.find_cursor_blink_phase = true;
                }
                self.request_redraw();
            }
            "Find Next" => {
                if !self.find_matches.is_empty() {
                    self.find_current = (self.find_current + 1) % self.find_matches.len();
                    self.scroll_to_find_match();
                }
            }
            "Find Previous" => {
                if !self.find_matches.is_empty() {
                    self.find_current = if self.find_current == 0 {
                        self.find_matches.len() - 1
                    } else {
                        self.find_current - 1
                    };
                    self.scroll_to_find_match();
                }
            }
            "Open Downloads Folder" => self.open_downloads_folder(),
            "Clear Browsing Data..." => self.navigate("about:clear-data"),
            "Toolbar Hints" => {
                self.settings.show_toolbar_hints = !self.settings.show_toolbar_hints;
                if let Err(e) = save_settings(&self.settings) {
                    eprintln!("Failed to save settings: {e}");
                }
                self.button_hint = Some(if self.settings.show_toolbar_hints {
                    "Toolbar hints enabled".to_string()
                } else {
                    "Toolbar hints disabled".to_string()
                });
                self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
                self.request_redraw();
            }
            "Developer Tools" => self.navigate("about:source"),
            "Console" => {
                self.console_visible = !self.console_visible;
                self.request_redraw();
            }
            "Reset Settings" => self.reset_settings(),

            "Bookmarks Bar" => {
                self.settings.show_bookmarks_bar = !self.settings.show_bookmarks_bar;
                if let Err(e) = save_settings(&self.settings) {
                    eprintln!("Failed to save settings: {e}");
                }
                self.layout_dirty = true;
                self.request_redraw();
            }
            "Status Bar" => {
                self.settings.show_status_bar = !self.settings.show_status_bar;
                if let Err(e) = save_settings(&self.settings) {
                    eprintln!("Failed to save settings: {e}");
                }
                self.layout_dirty = true;
                self.request_redraw();
            }
            "Keyboard Shortcuts" => self.navigate("about:shortcuts"),
            "About" => self.navigate("about:about"),
            "Toggle Theme" => self.toggle_theme(),
            "Light" => self.set_theme_and_reload(incognidium_chrome::ThemeName::Light),
            "Dark" => self.set_theme_and_reload(incognidium_chrome::ThemeName::Dark),
            "System" => self.set_theme_and_reload(incognidium_chrome::ThemeName::System),
            "Zoom In" => self.zoom_in(),
            "Zoom Out" => self.zoom_out(),
            "Reset Zoom" => self.zoom_reset(),
            "Full Screen" => self.toggle_fullscreen(),
            "View Page Source" => self.navigate("about:source"),
            "Save Page As..." => self.save_current_page(),
            "Select All" => {
                if self.address_focused {
                    self.address_all_selected = true;
                    self.address_select_start = 0;
                    self.address_select_end = self.address_text.len();
                    self.cursor_pos = self.address_text.len();
                } else {
                    self.selection.select_all_page();
                    let text = self.selection.collect_text(&self.flat_boxes);
                    self.selection.text = text;
                }
                self.request_redraw();
            }
            "Copy" => {
                let to_copy = if self.address_focused {
                    self.address_selection_text()
                        .unwrap_or_else(|| self.address_text.clone())
                } else if !self.selection.text.is_empty() {
                    self.selection.text.clone()
                } else {
                    String::new()
                };
                if !to_copy.is_empty() {
                    if let Some(cb) = self.clipboard.as_mut() {
                        let _ = cb.set_text(to_copy);
                    }
                    if self.address_focused {
                        self.address_copy_hint_until =
                            Some(Instant::now() + Duration::from_millis(1500));
                    } else {
                        self.button_hint = Some("Copied selection".to_string());
                        self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
                    }
                }
                self.request_redraw();
            }
            "Copy Page Address" => {
                let url = self.current_url.clone();
                if let Some(cb) = self.clipboard.as_mut() {
                    let _ = cb.set_text(url);
                }
                self.button_hint = Some("Copied page address".to_string());
                self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
                self.request_redraw();
            }
            "Cut" => {
                if !self.selection.text.is_empty() {
                    if let Some(cb) = self.clipboard.as_mut() {
                        let _ = cb.set_text(self.selection.text.clone());
                    }
                    self.selection.clear();
                    self.button_hint = Some("Cut selection".to_string());
                    self.request_redraw();
                }
            }
            "Paste" => {
                let pasted = self.clipboard.as_mut().and_then(|cb| cb.get_text().ok());
                if let Some(text) = pasted {
                    if self.address_focused {
                        if self.address_all_selected {
                            self.address_text.clear();
                            self.cursor_pos = 0;
                            self.address_all_selected = false;
                        }
                        for c in text.chars() {
                            if c >= ' ' && c != '\x7f' {
                                self.address_text.insert(self.cursor_pos, c);
                                self.cursor_pos += 1;
                            }
                        }
                    } else if !self.selection.text.is_empty() {
                        // Replace the current page selection with pasted text by copying it
                        // to the clipboard and then treating it as a new selection.
                        self.selection.text =
                            text.chars().filter(|c| *c >= ' ' && *c != '\x7f').collect();
                    } else {
                        // No focused editable area; paste nothing for now.
                    }
                    self.request_redraw();
                }
            }
            _ => {}
        }
    }

    fn execute_toolbar_button(&mut self, button: ToolbarButton) {
        match button {
            ToolbarButton::Back => self.go_back(),
            ToolbarButton::Forward => self.go_forward(),
            ToolbarButton::Reload => {
                if self.images_loading.load(Ordering::SeqCst) {
                    self.stop_loading();
                } else {
                    self.reload();
                }
            }
            ToolbarButton::Home => {
                let home = self.settings.homepage.clone();
                self.navigate(&home);
            }
            ToolbarButton::Downloads => self.navigate("about:downloads"),
            ToolbarButton::Find => {
                if self.find_bar_visible {
                    self.close_find_bar();
                } else {
                    self.find_bar_visible = true;
                    self.find_cursor_pos = self.find_query.len();
                    self.find_all_selected = false;
                    self.find_select_start = 0;
                    self.find_select_end = 0;
                    self.find_cursor_blink_start = Instant::now();
                    self.find_cursor_blink_phase = true;
                    self.request_redraw();
                }
            }
            ToolbarButton::Settings => self.navigate("about:settings"),
        }
    }

    fn current_document(&self) -> Option<&incognidium_dom::Document> {
        self.js_modified_doc
            .as_ref()
            .or_else(|| self.cached_layout.as_ref().map(|c| &c.doc))
    }

    fn update_find_matches(&mut self) {
        self.find_matches.clear();
        self.find_current = 0;
        if self.find_query.is_empty() {
            return;
        }
        let case_sensitive = self.find_case_sensitive;
        let query = if case_sensitive {
            self.find_query.clone()
        } else {
            self.find_query.to_lowercase()
        };
        for fb in &self.flat_boxes {
            let Some(ref txt) = fb.text else { continue };
            let lower = if case_sensitive {
                txt.clone()
            } else {
                txt.to_lowercase()
            };
            let mut start = 0usize;
            while let Some(pos) = lower[start..].find(&query) {
                let match_start = start + pos;
                let match_end = match_start + query.len();
                let before: String = txt.chars().take(match_start).collect();
                let matched: String = txt.chars().skip(match_start).take(query.len()).collect();
                let before_w = measure_toolbar_text(&before, 1.0);
                let matched_w = measure_toolbar_text(&matched, 1.0);
                let x = fb.x + before_w;
                let y = fb.y;
                let w = matched_w.max(1.0);
                let h = fb.height.max(1.0);
                self.find_matches.push((x, y, w, h));
                start = match_end;
                if start >= lower.len() {
                    break;
                }
            }
        }
    }

    fn scroll_to_find_match(&mut self) {
        if let Some((x, y, w, _h)) = self.find_matches.get(self.find_current).copied() {
            let _ = x;
            let _ = w;
            let viewport_height = self
                .window
                .as_ref()
                .map(|w| {
                    let size = w.inner_size();
                    size.height.saturating_sub(self.chrome_height()) as f32
                })
                .unwrap_or(600.0);
            let target_top = y - viewport_height * 0.3;
            self.scroll_y = target_top.clamp(0.0, self.max_scroll_y);
            self.request_redraw();
        }
    }

    fn link_download_attr(&self, node_id: incognidium_dom::NodeId) -> Option<String> {
        let doc = self.current_document()?;
        let node = doc.nodes.get(node_id)?;
        let el = match &node.data {
            incognidium_dom::NodeData::Element(e) => e,
            _ => return None,
        };
        el.get_attr("download").map(|s| s.to_string())
    }

    fn should_download_link(&self, node_id: incognidium_dom::NodeId, href: &str) -> bool {
        if self.modifiers.control_key() {
            return true;
        }
        if self.link_download_attr(node_id).is_some() {
            return true;
        }
        is_download_url(href)
    }

    fn start_download(&mut self, url: &str, suggested_name: Option<&str>) {
        let name = suggested_name.unwrap_or(url);
        log::info!("Starting download: {}", name);
        self.status_message = Some(format!("Downloading {}...", url));
        let custom_dir = self.settings.downloads_dir.as_deref();
        self.downloads
            .start(url, suggested_name, &self.current_url, custom_dir);
        self.refresh_download_menu_items();
    }

    fn open_downloads_folder(&mut self) {
        let dir = self
            .settings
            .downloads_dir
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(|| downloads_dir(None));
        match open_path(&dir) {
            Err(e) => {
                self.button_hint = Some(format!("Open folder failed: {e}"));
            }
            Ok(_) => {
                self.button_hint = Some(format!("Opened {}", dir.display()));
            }
        }
        self.button_hint_until = Some(Instant::now() + Duration::from_secs(2));
        self.request_redraw();
    }

    /// Re-render the about:downloads page while preserving scroll position so
    /// progress and status changes are visible without a manual reload.
    fn refresh_downloads_page(&mut self) {
        if !self.current_url.starts_with("about:downloads") {
            return;
        }
        let html = chrome_ui::build_downloads_page(self.downloads.items(), &self.theme);
        self.html_content = html;
        self.image_cache.clear();
        self.external_css.clear();
        self.js_modified_doc = None;
        self.cached_layout = None;
        self.layout_dirty = true;
        self.render();
        self.request_redraw();
    }
}

pub(crate) fn is_download_url(href: &str) -> bool {
    let lower = href.to_ascii_lowercase();
    let path = lower.split('?').next().unwrap_or("");
    let ext = path.rsplit('.').next().unwrap_or("");
    matches!(
        ext,
        "pdf"
            | "zip"
            | "tar"
            | "gz"
            | "bz2"
            | "xz"
            | "rar"
            | "7z"
            | "exe"
            | "dmg"
            | "apk"
            | "deb"
            | "rpm"
            | "pkg"
            | "doc"
            | "docx"
            | "xls"
            | "xlsx"
            | "ppt"
            | "pptx"
            | "odt"
            | "ods"
            | "odp"
            | "rtf"
            | "txt"
            | "csv"
            | "json"
            | "xml"
            | "epub"
            | "mobi"
            | "mp3"
            | "mp4"
            | "avi"
            | "mov"
            | "webm"
            | "weba"
            | "ogg"
            | "wav"
            | "flac"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "svg"
            | "ico"
    )
}

fn open_path(path: &std::path::Path) -> std::io::Result<std::process::Child> {
    if cfg!(target_os = "windows") {
        let path_str = path.to_str().unwrap_or("");
        std::process::Command::new("cmd")
            .args(["/C", "start", "", path_str])
            .spawn()
    } else if cfg!(target_os = "macos") {
        std::process::Command::new("open").arg(path).spawn()
    } else {
        std::process::Command::new("xdg-open").arg(path).spawn()
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }

        let mut attrs = Window::default_attributes()
            .with_title("Incognidium Browser")
            .with_window_icon(load_window_icon())
            .with_inner_size(winit::dpi::LogicalSize::new(DEFAULT_WIDTH, DEFAULT_HEIGHT));

        if let (Some(w), Some(h)) = (self.settings.window_width, self.settings.window_height) {
            attrs = attrs.with_inner_size(winit::dpi::LogicalSize::new(w, h));
        }
        if let (Some(x), Some(y)) = (self.settings.window_x, self.settings.window_y) {
            attrs = attrs.with_position(winit::dpi::LogicalPosition::new(x, y));
        }
        if self.settings.is_maximized == Some(true) {
            attrs = attrs.with_maximized(true);
        }

        let window = match event_loop.create_window(attrs) {
            Ok(w) => Rc::new(w),
            Err(e) => {
                eprintln!("[chrome] create_window failed: {e}");
                return;
            }
        };

        let context = match softbuffer::Context::new(window.clone()) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("[chrome] softbuffer context failed: {e}");
                return;
            }
        };
        let surface = match softbuffer::Surface::new(&context, window.clone()) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[chrome] softbuffer surface failed: {e}");
                return;
            }
        };

        if self.settings.is_fullscreen == Some(true) {
            window.set_fullscreen(Some(Fullscreen::Borderless(None)));
        }

        // Resolve the initial effective theme from the OS preference before the
        // window is moved into self.
        if let Some(winit_theme) = window.theme() {
            self.system_theme_light = matches!(winit_theme, winit::window::Theme::Light);
            if self.settings.theme == incognidium_chrome::ThemeName::System {
                self.theme = Theme::system(self.system_theme_light);
            }
        }

        self.window = Some(window);
        self.surface = Some(surface);
        self.update_window_title();

        // Initial page setup: fetch external CSS, execute scripts, render text first
        let url = self.current_url.clone();
        let html = self.html_content.clone();
        self.fetch_external_css(&url, &html);
        self.execute_scripts();
        self.render();
        self.request_redraw();

        // Fetch images in background
        let css_for_images = self.external_css.clone();
        self.fetch_page_images_async(&url, &html, &css_for_images);
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => {
                if self.confirm_exit() {
                    event_loop.exit();
                }
            }
            WindowEvent::ModifiersChanged(new_modifiers) => {
                self.modifiers = new_modifiers.state();
            }
            WindowEvent::RedrawRequested => {
                self.render();
            }
            WindowEvent::Resized(_) => {
                self.save_window_geometry_if_needed();
                self.bookmark_overflow_menu = None;
                self.bookmark_folder_menu = None;
                self.render();
                self.request_redraw();
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.last_cursor = Some((position.x, position.y));
                // Update context-menu hover state before other cursor logic.
                let scale = self
                    .window
                    .as_ref()
                    .map(|w| w.scale_factor() as f32)
                    .unwrap_or(1.0)
                    * self.zoom_factor;
                let phys_width = self
                    .window
                    .as_ref()
                    .map(|w| w.inner_size().width as f32)
                    .unwrap_or(1400.0);
                let phys_height = self
                    .window
                    .as_ref()
                    .map(|w| w.inner_size().height as f32)
                    .unwrap_or(900.0);
                let hover = self.context_menu.as_ref().and_then(|menu| {
                    Self::context_menu_hit(
                        menu,
                        scale,
                        phys_width,
                        phys_height,
                        position.x as f32,
                        position.y as f32,
                    )
                });
                if let Some(ref mut menu) = self.context_menu {
                    if menu.hover != hover {
                        menu.hover = hover;
                        self.request_redraw();
                    }
                }
                // Update bookmarks overflow dropdown hover state.
                let overflow_hover = self.bookmark_overflow_menu.as_ref().and_then(|_| {
                    self.bookmark_overflow_item_at(position.x as f32, position.y as f32)
                });
                if let Some(ref mut menu) = self.bookmark_overflow_menu {
                    if menu.hover != overflow_hover {
                        menu.hover = overflow_hover;
                        self.request_redraw();
                    }
                }
                // Update bookmarks folder dropdown hover state.
                let folder_hover = self.bookmark_folder_menu.as_ref().and_then(|_| {
                    self.bookmark_folder_item_at(position.x as f32, position.y as f32)
                });
                if let Some(ref mut menu) = self.bookmark_folder_menu {
                    if menu.hover != folder_hover {
                        menu.hover = folder_hover;
                        self.request_redraw();
                    }
                }
                // Update menu dropdown hover state when a top-level menu is open.
                if let Some(idx) = self.menu_active {
                    let phys_x = position.x as f32;
                    let phys_y = position.y as f32;
                    let layout = Self::menu_bar_layout(scale);
                    // Hovering a different menu-bar label while a menu is open
                    // switches to that menu, matching standard menu-bar behavior.
                    if phys_y >= 0.0 && phys_y <= MENU_BAR_HEIGHT as f32 * scale {
                        if let Some(new_idx) = layout
                            .iter()
                            .position(|(x, w, _, _, _)| phys_x >= *x && phys_x <= x + w)
                        {
                            if new_idx != idx {
                                self.menu_active = Some(new_idx);
                                self.menu_open_path.clear();
                                self.menu_item_hover = Self::next_selectable_menu_item(
                                    Self::item_children(&MENU_BAR[new_idx]),
                                    None,
                                    1,
                                );
                                self.request_redraw();
                                return;
                            }
                        }
                    }
                    if let Some((_, path, item_idx)) =
                        self.menu_hover_at(scale, phys_x, phys_y, phys_width, phys_height)
                    {
                        if self.menu_item_hover != Some(item_idx) || self.menu_open_path != path {
                            self.menu_open_path = path;
                            self.menu_item_hover = Some(item_idx);
                            self.request_redraw();
                        }
                    } else {
                        let (dx, dy, dw, dh) = self.menu_dropdown_rect(scale, idx, &layout);
                        let inside_dropdown =
                            phys_x >= dx && phys_x <= dx + dw && phys_y >= dy && phys_y <= dy + dh;
                        let changed =
                            self.menu_item_hover.is_some() || !self.menu_open_path.is_empty();
                        self.menu_item_hover = None;
                        if !inside_dropdown {
                            self.menu_open_path.clear();
                        }
                        if changed {
                            self.request_redraw();
                        }
                    }
                }
                let logical_x = position.x as f32 / scale;
                let logical_y = position.y as f32 / scale;

                if logical_y >= MENU_BAR_HEIGHT as f32 && logical_y < CONTENT_TOP_HEIGHT as f32 {
                    if let Some(btn) = ToolbarButton::from_point(logical_x, logical_y) {
                        if self.settings.show_toolbar_hints {
                            self.button_hint = Some(btn.hint().to_string());
                        }
                        if let Some(w) = &self.window {
                            w.set_cursor(CursorIcon::Default);
                        }
                        self.request_redraw();
                        return;
                    }
                    if self.mouse_down && self.address_focused {
                        let addr_y = MENU_BAR_HEIGHT as f32 + ADDR_BAR_TOP;
                        if logical_x >= ADDR_BAR_LEFT
                            && (addr_y..addr_y + ADDR_BAR_HEIGHT).contains(&logical_y)
                        {
                            let idx =
                                address_bar_cursor_index(&self.address_text, logical_x, scale);
                            self.address_select_end = idx;
                            self.cursor_pos = idx;
                            self.request_redraw();
                            return;
                        }
                    }
                    // Drag-to-select inside the find bar.
                    if self.mouse_down && self.find_bar_visible {
                        let phys_width = self
                            .window
                            .as_ref()
                            .map(|w| w.inner_size().width)
                            .unwrap_or(1400);
                        let phys_height = self
                            .window
                            .as_ref()
                            .map(|w| w.inner_size().height)
                            .unwrap_or(900);
                        let (idx, in_text) = find_bar_cursor_index(
                            &self.find_query,
                            position.x as f32,
                            position.y as f32,
                            scale,
                            self.status_bar_height(),
                            phys_width,
                            phys_height,
                        );
                        if in_text {
                            self.find_select_end = idx;
                            self.find_cursor_pos = idx;
                            self.find_all_selected = false;
                            self.request_redraw();
                            return;
                        }
                    }
                    // Bookmarks bar overflow button hover.
                    if self.bookmarks_bar_visible() {
                        if let Some((_, obx, oby, obw, obh)) = self
                            .bookmark_hit_rects
                            .iter()
                            .find(|(url, _, _, _, _)| url.is_empty())
                        {
                            let px = position.x as f32;
                            let py = position.y as f32;
                            if px >= *obx && px <= obx + obw && py >= *oby && py <= oby + obh {
                                if self.settings.show_toolbar_hints {
                                    self.button_hint = Some("More bookmarks".to_string());
                                }
                                if let Some(w) = &self.window {
                                    w.set_cursor(CursorIcon::Pointer);
                                }
                                self.request_redraw();
                                return;
                            }
                        }
                    }
                    let addr_w = (self
                        .window
                        .as_ref()
                        .map(|w| w.inner_size().width as f32)
                        .unwrap_or(1024.0 * scale))
                        / scale
                        - ADDR_BAR_LEFT
                        - ADDR_BAR_RIGHT_MARGIN;
                    let addr_y = MENU_BAR_HEIGHT as f32 + ADDR_BAR_TOP;
                    let star_size = ADDR_BAR_STAR_SIZE;
                    let star_margin = ADDR_BAR_STAR_MARGIN;
                    let star_x0 = ADDR_BAR_LEFT + addr_w - star_margin - star_size;
                    let star_y0 = addr_y + (ADDR_BAR_HEIGHT - star_size) / 2.0;
                    if logical_x >= star_x0
                        && logical_x <= star_x0 + star_size
                        && logical_y >= star_y0
                        && logical_y <= star_y0 + star_size
                    {
                        let star_hint = if self.is_bookmarked() {
                            "Remove bookmark"
                        } else {
                            "Bookmark this page"
                        };
                        self.button_hint = Some(star_hint.to_string());
                        if let Some(w) = &self.window {
                            w.set_cursor(CursorIcon::Pointer);
                        }
                        self.request_redraw();
                        return;
                    }
                    self.button_hint = None;
                    self.button_hint_until = None;
                } else if self.mouse_down && self.selection.is_dragging() {
                    let page_y = logical_y - CONTENT_TOP_HEIGHT as f32;
                    self.selection.drag(logical_x, page_y);
                    if let Some(w) = &self.window {
                        w.set_cursor(CursorIcon::Crosshair);
                    }
                    self.request_redraw();
                    return;
                } else {
                    // Bookmarks bar overflow button hover.
                    if self.bookmarks_bar_visible() {
                        if let Some((_, obx, oby, obw, obh)) = self
                            .bookmark_hit_rects
                            .iter()
                            .find(|(url, _, _, _, _)| url.is_empty())
                        {
                            let px = position.x as f32;
                            let py = position.y as f32;
                            if px >= *obx && px <= obx + obw && py >= *oby && py <= oby + obh {
                                if self.settings.show_toolbar_hints {
                                    self.button_hint = Some("More bookmarks".to_string());
                                }
                                if let Some(w) = &self.window {
                                    w.set_cursor(CursorIcon::Pointer);
                                }
                                self.request_redraw();
                                return;
                            }
                        }
                    }
                    let addr_w = (self
                        .window
                        .as_ref()
                        .map(|w| w.inner_size().width as f32)
                        .unwrap_or(1024.0 * scale))
                        / scale
                        - ADDR_BAR_LEFT
                        - ADDR_BAR_RIGHT_MARGIN;
                    let addr_y = MENU_BAR_HEIGHT as f32 + ADDR_BAR_TOP;
                    let star_size = ADDR_BAR_STAR_SIZE;
                    let star_margin = ADDR_BAR_STAR_MARGIN;
                    let star_x0 = ADDR_BAR_LEFT + addr_w - star_margin - star_size;
                    let star_y0 = addr_y + (ADDR_BAR_HEIGHT - star_size) / 2.0;
                    if logical_x >= star_x0
                        && logical_x <= star_x0 + star_size
                        && logical_y >= star_y0
                        && logical_y <= star_y0 + star_size
                    {
                        let star_hint = if self.is_bookmarked() {
                            "Remove bookmark"
                        } else {
                            "Bookmark this page"
                        };
                        self.button_hint = Some(star_hint.to_string());
                        if let Some(w) = &self.window {
                            w.set_cursor(CursorIcon::Pointer);
                        }
                        self.request_redraw();
                        return;
                    }
                    self.button_hint = None;
                    self.button_hint_until = None;
                }
                self.update_hover(position.x, position.y);
                if self.address_focused && !self.address_suggestions.is_empty() {
                    self.request_redraw();
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Left,
                ..
            } => {
                if let Some((x, y)) = self.last_cursor {
                    self.handle_mouse_release(x, y);
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Right,
                ..
            } => {
                if let Some((x, y)) = self.last_cursor {
                    self.handle_mouse_right_release(x, y);
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Back,
                ..
            } => {
                self.go_back();
            }
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Forward,
                ..
            } => {
                self.go_forward();
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                if let Some((x, y)) = self.last_cursor {
                    self.handle_mouse_press(x, y);
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let dy = match delta {
                    winit::event::MouseScrollDelta::LineDelta(_, y) => y,
                    winit::event::MouseScrollDelta::PixelDelta(pos) => pos.y as f32 / 10.0,
                };
                if self.modifiers.control_key() {
                    if dy > 0.0 {
                        self.zoom_in();
                    } else if dy < 0.0 {
                        self.zoom_out();
                    }
                } else {
                    self.handle_scroll(dy);
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                self.handle_key(&event);
            }
            WindowEvent::ThemeChanged(theme) => {
                self.system_theme_light = matches!(theme, winit::window::Theme::Light);
                if self.settings.theme == incognidium_chrome::ThemeName::System {
                    self.apply_theme();
                }
            }
            _ => {}
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, _event: ()) {
        self.process_devtools_commands();
        if self.drain_pending_navigation() {
            self.request_redraw();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        // Apply the initial page once its background fetch completes.
        if self.drain_pending_initial_load() {
            self.request_redraw();
        }
        // Apply a background navigation fetch once it completes.
        if self.drain_pending_navigation() {
            self.request_redraw();
        }
        // Check for images arriving from background fetch
        if self.drain_pending_images() {
            self.request_redraw();
        }
        // Check for download updates from background threads and surface
        // completion/failure hints transiently in the status bar.
        let (completed, downloads_changed) = self.downloads.drain_updates();
        if downloads_changed
            && (self.current_url == "about:downloads"
                || self.current_url.starts_with("about:downloads?"))
        {
            self.refresh_downloads_page();
        }
        if !completed.is_empty() {
            self.refresh_download_menu_items();
            for (filename, status) in completed {
                let hint = match status {
                    chrome_ui::DownloadStatus::Done => format!("Download complete: {filename}"),
                    chrome_ui::DownloadStatus::Failed(_) => format!("Download failed: {filename}"),
                    _ => continue,
                };
                self.button_hint = Some(hint);
                self.button_hint_until = Some(Instant::now() + Duration::from_secs(4));
            }
        }

        // Expire transient status hints after a few seconds.
        if let Some(until) = self.button_hint_until {
            if Instant::now() >= until {
                self.button_hint = None;
                self.button_hint_until = None;
                self.request_redraw();
            }
        }
        // Expire the address bar "Copied" hint.
        if let Some(until) = self.address_copy_hint_until {
            if Instant::now() >= until {
                self.address_copy_hint_until = None;
                self.request_redraw();
            }
        }
        // Blink the find-bar cursor while it is visible.
        if self.find_bar_visible {
            let elapsed = self.find_cursor_blink_start.elapsed().as_millis();
            let new_phase = (elapsed / 530) % 2 == 0;
            if new_phase != self.find_cursor_blink_phase {
                self.find_cursor_blink_phase = new_phase;
                self.request_redraw();
            }
        }

        self.save_window_geometry_if_needed();

        // Keep polling while images are still loading
        if self.images_loading.load(Ordering::SeqCst) {
            event_loop.set_control_flow(winit::event_loop::ControlFlow::wait_duration(
                Duration::from_millis(100),
            ));
        }
    }
}

fn scale_flat_boxes(
    boxes: &[incognidium_layout::FlatBox],
    scale: f32,
) -> Vec<incognidium_layout::FlatBox> {
    boxes
        .iter()
        .map(|b| {
            let mut s = b.clone();
            s.x *= scale;
            s.y *= scale;
            s.width *= scale;
            s.height *= scale;
            if let Some((cx, cy, cw, ch)) = s.clip {
                s.clip = Some((cx * scale, cy * scale, cw * scale, ch * scale));
            }
            if let Some((indent, lines, is_left)) = s.float_text_indent {
                s.float_text_indent = Some((indent * scale, lines, is_left));
            }
            if let Some(ref mut v) = s.marker_font_size {
                *v *= scale;
            }
            if let Some(ref mut v) = s.first_letter_font_size {
                *v *= scale;
            }
            if let Some(ref mut v) = s.first_letter_border_width {
                *v *= scale;
            }
            if let Some((t, r, b, l)) = s.first_letter_margin {
                s.first_letter_margin = Some((t * scale, r * scale, b * scale, l * scale));
            }
            s
        })
        .collect()
}

fn scale_styles(styles: &incognidium_style::StyleMap, scale: f32) -> incognidium_style::StyleMap {
    let mut scaled = incognidium_style::StyleMap::new();
    for (id, style) in styles {
        let mut s = style.clone();
        s.font_size *= scale;
        if let Some(ref mut v) = s.font_min_size {
            *v *= scale;
        }
        if let Some(ref mut v) = s.font_max_size {
            *v *= scale;
        }
        s.text_indent *= scale;
        s.margin_top *= scale;
        s.margin_right *= scale;
        s.margin_bottom *= scale;
        s.margin_left *= scale;
        s.padding_top *= scale;
        s.padding_right *= scale;
        s.padding_bottom *= scale;
        s.padding_left *= scale;
        s.border_top_width *= scale;
        s.border_right_width *= scale;
        s.border_bottom_width *= scale;
        s.border_left_width *= scale;
        s.gap *= scale;
        s.column_gap *= scale;
        s.row_gap *= scale;
        s.letter_spacing *= scale;
        s.word_spacing *= scale;
        s.outline_width *= scale;
        s.outline_offset *= scale;
        s.offset_distance *= scale;
        if let Some(ref mut v) = s.marker_font_size {
            *v *= scale;
        }
        if let Some(ref mut v) = s.first_letter_font_size {
            *v *= scale;
        }
        if let Some(ref mut v) = s.first_letter_border_width {
            *v *= scale;
        }
        if let Some((t, r, b, l)) = s.first_letter_margin {
            s.first_letter_margin = Some((t * scale, r * scale, b * scale, l * scale));
        }
        if let Some(ref mut v) = s.first_line_font_size {
            *v *= scale;
        }
        if let Some(ref mut v) = s.first_line_letter_spacing {
            *v *= scale;
        }
        if let Some(ref mut v) = s.first_line_word_spacing {
            *v *= scale;
        }
        if let Some(ref mut v) = s.placeholder_font_size {
            *v *= scale;
        }
        if let Some(ref mut v) = s.cue_font_size {
            *v *= scale;
        }
        if let Some(ref mut v) = s.part_font_size {
            *v *= scale;
        }
        if let Some(ref mut v) = s.slotted_font_size {
            *v *= scale;
        }
        if let Some(ref mut v) = s.details_content_padding {
            *v *= scale;
        }
        if let Some(ref mut v) = s.column_width {
            *v *= scale;
        }
        s.column_rule_width *= scale;
        if let Some(ref mut v) = s.contain_intrinsic_width {
            *v *= scale;
        }
        if let Some(ref mut v) = s.contain_intrinsic_height {
            *v *= scale;
        }
        if let Some(ref mut v) = s.contain_intrinsic_block_size {
            *v *= scale;
        }
        if let Some(ref mut v) = s.contain_intrinsic_inline_size {
            *v *= scale;
        }
        scaled.insert(*id, s);
    }
    scaled
}

const ROUNDED_RECT_KAPPA: f32 = 0.5522847498;

// --- Toolbar drawing helpers ---

pub(crate) fn draw_shadow_band(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    (sr, sg, sb, sa): (u8, u8, u8, u8),
) {
    let a = sa as f32 / 255.0;
    if a <= 0.0 {
        return;
    }
    let base = pixmap.data().to_vec();
    let width = pixmap.width();
    let height = pixmap.height();
    let x0 = (x.max(0.0) as u32).min(width);
    let y0 = (y.max(0.0) as u32).min(height);
    let x1 = ((x + w) as u32).min(width);
    let y1 = ((y + h) as u32).min(height);
    for py in y0..y1 {
        let row_t = if h > 0.0 { (py as f32 - y) / h } else { 1.0 };
        let row_alpha = a * (1.0 - row_t.clamp(0.0, 1.0));
        for px in x0..x1 {
            let idx = ((py * width + px) * 4) as usize;
            let inv = 1.0 - row_alpha;
            let r = (sr as f32 * row_alpha + base[idx] as f32 * inv) as u8;
            let g = (sg as f32 * row_alpha + base[idx + 1] as f32 * inv) as u8;
            let b = (sb as f32 * row_alpha + base[idx + 2] as f32 * inv) as u8;
            pixmap.data_mut()[idx] = r;
            pixmap.data_mut()[idx + 1] = g;
            pixmap.data_mut()[idx + 2] = b;
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_toolbar_rect(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: u8,
    g: u8,
    b: u8,
) {
    if let Some(rect) = Rect::from_xywh(x, y, w.max(1.0), h.max(1.0)) {
        let mut paint = Paint::default();
        paint.set_color(Color::from_rgba8(r, g, b, 255));
        let path = PathBuilder::from_rect(rect);
        pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
}

fn draw_rect_alpha(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    (r, g, b, a): (u8, u8, u8, u8),
) {
    let alpha = a as f32 / 255.0;
    if alpha <= 0.0 {
        return;
    }
    let base = pixmap.data().to_vec();
    let width = pixmap.width();
    let height = pixmap.height();
    let x0 = (x.max(0.0) as u32).min(width);
    let y0 = (y.max(0.0) as u32).min(height);
    let x1 = ((x + w) as u32).min(width);
    let y1 = ((y + h) as u32).min(height);
    let inv = 1.0 - alpha;
    for py in y0..y1 {
        for px in x0..x1 {
            let idx = ((py * width + px) * 4) as usize;
            let rr = (r as f32 * alpha + base[idx] as f32 * inv) as u8;
            let gg = (g as f32 * alpha + base[idx + 1] as f32 * inv) as u8;
            let bb = (b as f32 * alpha + base[idx + 2] as f32 * inv) as u8;
            pixmap.data_mut()[idx] = rr;
            pixmap.data_mut()[idx + 1] = gg;
            pixmap.data_mut()[idx + 2] = bb;
        }
    }
}

fn push_rounded_rect(pb: &mut PathBuilder, x: f32, y: f32, w: f32, h: f32, radius: f32) {
    let r = radius.min(w / 2.0).min(h / 2.0).max(0.0);
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    if r > 0.0 {
        let k = r * ROUNDED_RECT_KAPPA;
        pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    }
    pb.line_to(x + w, y + h - r);
    if r > 0.0 {
        let k = r * ROUNDED_RECT_KAPPA;
        pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    }
    pb.line_to(x + r, y + h);
    if r > 0.0 {
        let k = r * ROUNDED_RECT_KAPPA;
        pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    }
    pb.line_to(x, y + r);
    if r > 0.0 {
        let k = r * ROUNDED_RECT_KAPPA;
        pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    }
    pb.close();
}

pub(crate) fn draw_rounded_rect(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    r: u8,
    g: u8,
    b: u8,
) {
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(r, g, b, 255));
    let mut pb = PathBuilder::new();
    push_rounded_rect(&mut pb, x, y, w.max(1.0), h.max(1.0), radius);
    if let Some(path) = pb.finish() {
        pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
}

pub(crate) fn draw_rounded_rect_stroke(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    width: f32,
    r: u8,
    g: u8,
    b: u8,
) {
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(r, g, b, 255));
    let mut pb = PathBuilder::new();
    push_rounded_rect(&mut pb, x, y, w.max(1.0), h.max(1.0), radius);
    if let Some(path) = pb.finish() {
        pixmap.stroke_path(
            &path,
            &paint,
            &tiny_skia::Stroke {
                width,
                line_cap: tiny_skia::LineCap::Round,
                line_join: tiny_skia::LineJoin::Round,
                dash: None,
                miter_limit: 4.0,
            },
            Transform::identity(),
            None,
        );
    }
}

fn draw_zoom_flash(
    full: &mut Pixmap,
    zoom_flash: &mut Option<(f32, Instant)>,
    theme: &Theme,
    chrome_height: f32,
    scale: f32,
    phys_width: u32,
    phys_height: u32,
) {
    let (level, start) = match *zoom_flash {
        Some(v) => v,
        None => return,
    };
    if Instant::now().duration_since(start) > Duration::from_millis(1200) {
        *zoom_flash = None;
        return;
    }
    let zoom_pct = format!("{:.0}%", level * 100.0);
    let text_w = measure_toolbar_text(&zoom_pct, scale);
    let pad = 16.0 * scale;
    let bar_h = 36.0 * scale;
    let pill_radius = 6.0 * scale;
    let bar_w = text_w + pad * 2.0;
    let chrome_h = chrome_height * scale;
    let mut bar_x = (phys_width as f32 - bar_w) * 0.5;
    let mut bar_y = chrome_h + ((phys_height as f32 - chrome_h) * 0.5) - bar_h * 0.5;
    if bar_y < chrome_h {
        bar_y = chrome_h;
    }
    if bar_x < 0.0 {
        bar_x = 0.0;
    }
    let bg = theme.dropdown_bg;
    let fg = theme.chrome_fg;
    let accent = theme.accent;
    draw_rounded_rect(
        full,
        bar_x,
        bar_y,
        bar_w,
        bar_h,
        pill_radius,
        bg.0,
        bg.1,
        bg.2,
    );
    draw_rounded_rect_stroke(
        full,
        bar_x,
        bar_y,
        bar_w,
        bar_h,
        pill_radius,
        2.0 * scale,
        accent.0,
        accent.1,
        accent.2,
    );
    draw_toolbar_text(
        full,
        bar_x + pad,
        bar_y + bar_h * 0.68,
        &zoom_pct,
        fg.0,
        fg.1,
        fg.2,
        scale,
    );
}

fn draw_lock_icon(pixmap: &mut Pixmap, cx: f32, cy: f32, s: f32, r: u8, g: u8, b: u8) {
    let body_w = s * 1.1;
    let body_h = s * 0.9;
    let shackle_r = s * 0.35;
    let body_x = cx - body_w / 2.0;
    let body_y = cy + shackle_r * 0.3;
    draw_rounded_rect(pixmap, body_x, body_y, body_w, body_h, 1.5, r, g, b);

    let arc_cx = cx;
    let arc_cy = body_y - shackle_r * 0.3;
    let mut a = PathBuilder::new();
    a.move_to(arc_cx - shackle_r, arc_cy + shackle_r);
    a.cubic_to(
        arc_cx - shackle_r,
        arc_cy - shackle_r,
        arc_cx + shackle_r,
        arc_cy - shackle_r,
        arc_cx + shackle_r,
        arc_cy + shackle_r,
    );
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(r, g, b, 255));
    if let Some(path) = a.finish() {
        pixmap.stroke_path(
            &path,
            &paint,
            &tiny_skia::Stroke {
                width: 2.0,
                line_cap: tiny_skia::LineCap::Round,
                line_join: tiny_skia::LineJoin::Round,
                dash: None,
                miter_limit: 4.0,
            },
            Transform::identity(),
            None,
        );
    }

    let keyhole_h = body_h * 0.45;
    draw_toolbar_rect(
        pixmap,
        cx - 1.0,
        body_y + body_h * 0.25,
        2.0,
        keyhole_h,
        0xff,
        0xff,
        0xff,
    );
    draw_rounded_rect(
        pixmap,
        cx - 2.0,
        body_y + body_h * 0.15,
        4.0,
        4.0,
        2.0,
        0xff,
        0xff,
        0xff,
    );
}

fn address_word_range(text: &str, idx: usize) -> (usize, usize) {
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    let idx = idx.min(len);

    let mut start = idx;
    while start > 0 && !chars[start - 1].is_alphanumeric() {
        start -= 1;
    }
    while start > 0 && chars[start - 1].is_alphanumeric() {
        start -= 1;
    }

    let mut end = idx;
    while end < len && chars[end].is_alphanumeric() {
        end += 1;
    }

    if start == end {
        (0, len)
    } else {
        (start, end)
    }
}

#[allow(clippy::too_many_arguments)]
/// Map a click x-coordinate (logical px) inside the address bar to the nearest
/// character index in `text`, accounting for the leading lock icon and padding.
fn find_bar_cursor_index(
    query: &str,
    phys_x: f32,
    phys_y: f32,
    scale: f32,
    status_bar_h: u32,
    phys_width: u32,
    phys_height: u32,
) -> (usize, bool) {
    let h = 32.0 * scale;
    let pad = 8.0 * scale;
    let window_w = phys_width as f32;
    let bar_w = (360.0 * scale).min(window_w);
    let x = window_w - bar_w - pad;
    let y = phys_height as f32 - status_bar_h as f32 * scale - h;
    // Accept the whole bar area, not just the text box, so the field feels clickable.
    if phys_x < x || phys_x > x + bar_w || phys_y < y || phys_y > y + h {
        return (0, false);
    }
    let btn_size = h * 0.55;
    let gap = 4.0 * scale;
    let close_x = x + bar_w - pad - btn_size;
    let case_x = close_x - btn_size - gap;
    // Reserve the same counter width used in draw_find_bar.
    let count_label = "0/0".to_string();
    let count_scale = scale * 0.65;
    let count_text_w = measure_toolbar_text(&count_label, count_scale);
    let count_w = (count_text_w + 8.0 * scale).max(btn_size);
    let count_x = case_x - count_w - gap;
    let next_x = count_x - btn_size - gap;
    let prev_x = next_x - btn_size - gap;
    let text_x = x + pad;
    let max_text_w = prev_x - x - pad * 2.0;
    let rel = (phys_x - text_x).max(0.0);
    let mut visible = query.to_string();
    while measure_toolbar_text(&visible, scale) > max_text_w && visible.len() > 1 {
        visible.remove(0);
    }
    let trim_chars = query
        .chars()
        .count()
        .saturating_sub(visible.chars().count());
    if rel <= 0.0 {
        return (trim_chars, true);
    }
    let mut acc = 0.0f32;
    for (i, ch) in visible.chars().enumerate() {
        let adv = measure_toolbar_text(&ch.to_string(), scale);
        if acc + adv / 2.0 >= rel {
            return (trim_chars + i, true);
        }
        acc += adv;
    }
    (query.chars().count(), true)
}

fn address_bar_cursor_index(text: &str, click_x: f32, scale: f32) -> usize {
    // Matches draw_address_bar: text starts at ADDR_BAR_LEFT + pad + icon_w.
    let pad = 6.0;
    let icon_w = 22.0;
    let text_start = ADDR_BAR_LEFT + pad + icon_w;
    let rel = (click_x - text_start).max(0.0);
    if rel <= 0.0 {
        return 0;
    }
    let px_per_scaled = if scale > 0.0 { scale } else { 1.0 };
    let mut acc = 0.0f32;
    for (i, ch) in text.chars().enumerate() {
        let adv = measure_toolbar_text(&ch.to_string(), scale) / px_per_scaled;
        if acc + adv / 2.0 >= rel {
            return i;
        }
        acc += adv;
    }
    text.chars().count()
}

fn measure_text_range(text: &str, start: usize, end: usize, scale: f32) -> f32 {
    let end = end.max(start);
    text.chars()
        .enumerate()
        .skip(start)
        .take(end - start)
        .map(|(_, c)| measure_toolbar_text(&c.to_string(), scale))
        .sum()
}

fn draw_star_icon(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    r: f32,
    filled: bool,
    color: (u8, u8, u8),
) {
    let mut pb = PathBuilder::new();
    let n = 5;
    let inner = r * 0.42;
    for i in 0..(n * 2) {
        let angle = std::f32::consts::PI / 2.0 + i as f32 * std::f32::consts::PI / n as f32;
        let radius = if i % 2 == 0 { r } else { inner };
        let px = cx + radius * angle.cos();
        let py = cy - radius * angle.sin();
        if i == 0 {
            pb.move_to(px, py);
        } else {
            pb.line_to(px, py);
        }
    }
    pb.close();
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(color.0, color.1, color.2, 255));
    if let Some(path) = pb.finish() {
        if filled {
            pixmap.fill_path(
                &path,
                &paint,
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        } else {
            pixmap.stroke_path(
                &path,
                &paint,
                &tiny_skia::Stroke {
                    width: 1.5,
                    line_cap: tiny_skia::LineCap::Round,
                    line_join: tiny_skia::LineJoin::Round,
                    dash: None,
                    miter_limit: 4.0,
                },
                Transform::identity(),
                None,
            );
        }
    }
}

fn draw_clear_icon(pixmap: &mut Pixmap, cx: f32, cy: f32, r: f32, color: (u8, u8, u8)) {
    let mut pb = PathBuilder::new();
    let offset = r * 0.7;
    pb.move_to(cx - offset, cy - offset);
    pb.line_to(cx + offset, cy + offset);
    pb.move_to(cx + offset, cy - offset);
    pb.line_to(cx - offset, cy + offset);
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(Color::from_rgba8(color.0, color.1, color.2, 255));
        pixmap.stroke_path(
            &path,
            &paint,
            &tiny_skia::Stroke {
                width: 1.5,
                line_cap: tiny_skia::LineCap::Round,
                line_join: tiny_skia::LineJoin::Round,
                dash: None,
                miter_limit: 4.0,
            },
            Transform::identity(),
            None,
        );
    }
}
/// Return a display-friendly slice of `url` for the unfocused secure address bar.
/// For HTTPS URLs the protocol and an optional `www.` prefix are stripped so
/// only the hostname and path remain. Non-HTTPS URLs are returned unchanged.
fn simplify_secure_url(url: &str) -> &str {
    let mut s = url;
    if let Some(rest) = s.strip_prefix("https://") {
        s = rest;
    }
    if s.starts_with("www.") {
        s = &s[4..];
    }
    s
}

fn draw_address_bar(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    text: &str,
    focused: bool,
    cursor_pos: usize,
    all_selected: bool,
    address_select_start: usize,
    address_select_end: usize,
    security_scheme: SecurityScheme,
    bookmarked: bool,
    scale: f32,
    theme: &Theme,
) {
    let pad = 6.0 * scale;
    let icon_w = if matches!(security_scheme, SecurityScheme::Local) {
        0.0
    } else {
        22.0 * scale
    };
    let radius = 8.0 * scale;

    let border = theme.address_bar_border;
    let focus_border = theme.address_bar_focus_border;
    let bg_col = theme.address_bar_bg;
    let (br, bg, bb) = if focused {
        (focus_border.0, focus_border.1, focus_border.2)
    } else {
        match security_scheme {
            SecurityScheme::Secure => theme.address_bar_secure_border,
            SecurityScheme::Insecure => theme.address_bar_insecure_border,
            SecurityScheme::Local => border,
        }
    };
    let outer_r = radius + 1.5 * scale;
    let shadow = theme.address_bar_shadow;

    // Soft drop shadow when not focused; stronger accent ring when focused.
    if focused {
        let ring = focus_border;
        draw_rounded_rect(
            pixmap,
            x - 3.0 * scale,
            y - 3.0 * scale,
            w + 6.0 * scale,
            h + 6.0 * scale,
            outer_r + 1.5 * scale,
            ring.0,
            ring.1,
            ring.2,
        );
    } else {
        draw_shadow_band(pixmap, x, y + h, w, 3.0 * scale, shadow);
    }
    draw_rounded_rect(
        pixmap,
        x - 1.5 * scale,
        y - 1.5 * scale,
        w + 3.0 * scale,
        h + 3.0 * scale,
        outer_r,
        br,
        bg,
        bb,
    );
    draw_rounded_rect(pixmap, x, y, w, h, radius, bg_col.0, bg_col.1, bg_col.2);

    let text_x = x + pad + icon_w;
    let clear_w = if focused && !text.is_empty() {
        (ADDR_BAR_CLEAR_SIZE + ADDR_BAR_CLEAR_MARGIN) * scale
    } else {
        0.0
    };
    let max_text_w = w
        - icon_w
        - pad * 2.0
        - ADDR_BAR_STAR_SIZE * scale
        - ADDR_BAR_STAR_MARGIN * scale
        - clear_w;

    let mut display_text = if !focused && matches!(security_scheme, SecurityScheme::Secure) {
        simplify_secure_url(text)
    } else {
        text
    };
    while measure_toolbar_text(display_text, scale) > max_text_w && display_text.len() > 1 {
        display_text = &display_text[1..];
    }

    let icon_cx = x + pad + icon_w / 2.0;
    let icon_cy = y + h / 2.0;
    match security_scheme {
        SecurityScheme::Secure => {
            let lock_color = theme.accent;
            draw_lock_icon(
                pixmap,
                icon_cx,
                icon_cy,
                6.0 * scale,
                lock_color.0,
                lock_color.1,
                lock_color.2,
            );
        }
        SecurityScheme::Insecure => {
            let (r, g, b) = theme.address_bar_insecure_icon;
            draw_lock_icon(pixmap, icon_cx, icon_cy, 6.0 * scale, r, g, b);
        }
        SecurityScheme::Local => {
            // No security icon for local/about/file/chrome pages.
        }
    }

    let placeholder = "Search or enter address";
    let show_placeholder = !focused && text.is_empty();
    let display_text = if show_placeholder {
        placeholder
    } else {
        display_text
    };
    let chrome_fg = theme.chrome_fg;
    let placeholder_col = theme.button_disabled;
    let text_color = if show_placeholder {
        (placeholder_col.0, placeholder_col.1, placeholder_col.2)
    } else {
        (chrome_fg.0, chrome_fg.1, chrome_fg.2)
    };

    let has_range = address_select_start != address_select_end;
    let selection_active = focused && (all_selected || has_range) && !text.is_empty();
    let accent = theme.accent;
    let (sel_r, sel_g, sel_b) = (accent.0, accent.1, accent.2);
    if selection_active {
        let (sel_start, sel_end) = if all_selected {
            (0, display_text.chars().count())
        } else {
            let s = address_select_start.min(address_select_end);
            let e = address_select_start.max(address_select_end);
            let trim_offset = text.len() - display_text.len();
            let ds = s.saturating_sub(trim_offset);
            let de = e
                .saturating_sub(trim_offset)
                .min(display_text.chars().count());
            (ds, de)
        };
        draw_toolbar_text(
            pixmap,
            text_x,
            y + 7.0 * scale,
            display_text,
            text_color.0,
            text_color.1,
            text_color.2,
            scale,
        );
        let sel_x_offset = measure_text_range(display_text, 0, sel_start, scale);
        let sel_w = measure_text_range(display_text, sel_start, sel_end, scale)
            .min(max_text_w - sel_x_offset)
            .max(0.0);
        if sel_w > 0.0 {
            draw_rounded_rect(
                pixmap,
                text_x + sel_x_offset,
                y + 4.0 * scale,
                sel_w,
                h - 8.0 * scale,
                2.0 * scale,
                sel_r,
                sel_g,
                sel_b,
            );
        }
        if sel_end > sel_start {
            let selected_text: String = display_text
                .chars()
                .skip(sel_start)
                .take(sel_end - sel_start)
                .collect();
            draw_toolbar_text(
                pixmap,
                text_x + sel_x_offset,
                y + 7.0 * scale,
                &selected_text,
                0xff,
                0xff,
                0xff,
                scale,
            );
        }
    } else {
        draw_toolbar_text(
            pixmap,
            text_x,
            y + 7.0 * scale,
            display_text,
            text_color.0,
            text_color.1,
            text_color.2,
            scale,
        );
    }

    if focused && !all_selected {
        let trim_offset = text.len() - display_text.len();
        let visible_cursor_text = if cursor_pos > trim_offset {
            &text[trim_offset..cursor_pos]
        } else {
            ""
        };
        let cx = text_x + measure_toolbar_text(visible_cursor_text, scale);
        let caret = theme.chrome_fg;
        draw_toolbar_rect(
            pixmap,
            cx,
            y + 5.0 * scale,
            1.5 * scale,
            h - 10.0 * scale,
            caret.0,
            caret.1,
            caret.2,
        );
    }

    // Compute star geometry first so the clear button can sit beside it.
    let star_r = ADDR_BAR_STAR_SIZE * scale * 0.5;
    let star_cx = x + w - ADDR_BAR_STAR_MARGIN * scale - star_r;
    let star_cy = y + h * 0.5;

    // Draw clear (X) button when focused and text is present.
    if focused && !text.is_empty() {
        let clear_r = ADDR_BAR_CLEAR_SIZE * scale * 0.5;
        let clear_cx = star_cx - star_r - ADDR_BAR_CLEAR_MARGIN * scale - clear_r;
        let clear_cy = y + h * 0.5;
        let clear_color = theme.chrome_fg;
        draw_clear_icon(pixmap, clear_cx, clear_cy, clear_r, clear_color);
    }

    // Draw bookmark star on the right side of the address bar.
    let star_color = if bookmarked {
        theme.accent
    } else {
        theme.chrome_fg
    };
    draw_star_icon(pixmap, star_cx, star_cy, star_r, bookmarked, star_color);
}

// -- Toolbar TTF font --

static TOOLBAR_FONT: OnceLock<Option<fontdue::Font>> = OnceLock::new();

fn get_toolbar_font() -> Option<&'static fontdue::Font> {
    TOOLBAR_FONT
        .get_or_init(|| {
            let paths = [
                "/usr/share/fonts/truetype/liberation2/LiberationSans-Regular.ttf",
                "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
                "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            ];
            for path in &paths {
                if let Ok(data) = std::fs::read(path) {
                    if let Ok(font) =
                        fontdue::Font::from_bytes(data, fontdue::FontSettings::default())
                    {
                        return Some(font);
                    }
                }
            }
            // Fallback to the same embedded Roboto font used for page rendering so
            // the toolbar/address bar is readable even when no system fonts are
            // installed.
            fontdue::Font::from_bytes(
                include_bytes!("../../../assets/fonts/Roboto-Regular.ttf").to_vec(),
                fontdue::FontSettings::default(),
            )
            .ok()
        })
        .as_ref()
}

pub(crate) fn measure_toolbar_text(text: &str, ui_scale: f32) -> f32 {
    if let Some(font) = get_toolbar_font() {
        let px = 13.0 * ui_scale;
        text.chars()
            .map(|c| font.metrics(c, px).advance_width)
            .sum()
    } else {
        text.len() as f32 * 7.0 * ui_scale
    }
}

pub(crate) fn draw_toolbar_text(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    text: &str,
    r: u8,
    g: u8,
    b: u8,
    ui_scale: f32,
) {
    if let Some(font) = get_toolbar_font() {
        draw_toolbar_text_ttf(pixmap, x, y, text, r, g, b, font, ui_scale);
    } else {
        draw_toolbar_text_bitmap(pixmap, x, y, text, r, g, b, ui_scale);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_toolbar_text_ttf(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    text: &str,
    r: u8,
    g: u8,
    b: u8,
    font: &fontdue::Font,
    ui_scale: f32,
) {
    let px = 13.0 * ui_scale;
    let ascent = font
        .horizontal_line_metrics(px)
        .map(|m| m.ascent)
        .unwrap_or(px * 0.8);
    let mut cx = x;

    for ch in text.chars() {
        let (metrics, bitmap) = font.rasterize(ch, px);
        // Snap glyph origin to nearest pixel for sharper unhinted text.
        let glyph_x = (cx + metrics.bounds.xmin).round();
        // fontdue uses Y-up: ymin is the bottom edge relative to baseline.
        // Screen is Y-down, so the top of the glyph is at
        // baseline - (ymin + height) where baseline = y + ascent.
        let glyph_y = (y + ascent - metrics.bounds.ymin - metrics.height as f32).round();

        for (i, &coverage) in bitmap.iter().enumerate() {
            if coverage == 0 {
                continue;
            }
            let gx = (i % metrics.width) as i32;
            let gy = (i / metrics.width) as i32;
            let px = glyph_x as i32 + gx;
            let py = glyph_y as i32 + gy;
            if px >= 0 && py >= 0 {
                let px = px as u32;
                let py = py as u32;
                if px < pixmap.width() && py < pixmap.height() {
                    let w = pixmap.width();
                    let idx = ((py * w + px) * 4) as usize;
                    let data = pixmap.data_mut();
                    if idx + 3 < data.len() {
                        let sa = coverage as u32;
                        let inv = 255 - sa;
                        data[idx] = ((r as u32 * sa + data[idx] as u32 * inv) / 255) as u8;
                        data[idx + 1] = ((g as u32 * sa + data[idx + 1] as u32 * inv) / 255) as u8;
                        data[idx + 2] = ((b as u32 * sa + data[idx + 2] as u32 * inv) / 255) as u8;
                        data[idx + 3] = 255;
                    }
                }
            }
        }
        cx += metrics.advance_width;
    }
}

fn draw_toolbar_text_bitmap(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    text: &str,
    r: u8,
    g: u8,
    b: u8,
    ui_scale: f32,
) {
    let char_w = 7.0 * ui_scale;
    let scale = 0.75 * ui_scale;
    let mut cx = x;

    for ch in text.chars() {
        if ch == ' ' {
            cx += char_w;
            continue;
        }
        let segments = mini_glyph(ch);
        for (x1, y1, x2, y2) in segments {
            let sx = cx + x1 * scale;
            let sy = y + y1 * scale;
            let ex = cx + x2 * scale;
            let ey = y + y2 * scale;

            if (sx - ex).abs() < 0.5 {
                let min_y = sy.min(ey);
                let max_y = sy.max(ey);
                draw_toolbar_rect(pixmap, sx, min_y, 1.0, max_y - min_y, r, g, b);
            } else if (sy - ey).abs() < 0.5 {
                let min_x = sx.min(ex);
                let max_x = sx.max(ex);
                draw_toolbar_rect(pixmap, min_x, sy, max_x - min_x, 1.0, r, g, b);
            } else {
                let steps = ((ex - sx).abs().max((ey - sy).abs()) / 0.8) as u32;
                let steps = steps.max(2);
                for i in 0..steps {
                    let t = i as f32 / steps as f32;
                    let px = sx + (ex - sx) * t;
                    let py = sy + (ey - sy) * t;
                    draw_toolbar_rect(pixmap, px, py, 1.0, 1.0, r, g, b);
                }
            }
        }
        cx += char_w;
    }
}

fn mini_glyph(ch: char) -> Vec<(f32, f32, f32, f32)> {
    // Compact glyph definitions in a 8x14 grid
    match ch {
        'A' => vec![
            (1.0, 12.0, 4.0, 2.0),
            (4.0, 2.0, 7.0, 12.0),
            (2.5, 8.0, 5.5, 8.0),
        ],
        'a' => vec![
            (7.0, 5.0, 7.0, 12.0),
            (7.0, 5.0, 4.0, 5.0),
            (4.0, 5.0, 2.0, 7.0),
            (2.0, 7.0, 2.0, 10.0),
            (2.0, 10.0, 4.0, 12.0),
            (4.0, 12.0, 7.0, 12.0),
        ],
        'B' => vec![
            (2.0, 2.0, 2.0, 12.0),
            (2.0, 2.0, 6.0, 2.0),
            (6.0, 2.0, 7.0, 4.0),
            (7.0, 4.0, 6.0, 7.0),
            (2.0, 7.0, 6.0, 7.0),
            (6.0, 7.0, 7.0, 9.0),
            (7.0, 9.0, 6.0, 12.0),
            (2.0, 12.0, 6.0, 12.0),
        ],
        'b' => vec![
            (2.0, 2.0, 2.0, 12.0),
            (2.0, 7.0, 5.0, 5.0),
            (5.0, 5.0, 7.0, 7.0),
            (7.0, 7.0, 7.0, 10.0),
            (7.0, 10.0, 5.0, 12.0),
            (2.0, 12.0, 5.0, 12.0),
        ],
        'C' => vec![
            (7.0, 3.0, 4.0, 2.0),
            (4.0, 2.0, 2.0, 4.0),
            (2.0, 4.0, 2.0, 10.0),
            (2.0, 10.0, 4.0, 12.0),
            (4.0, 12.0, 7.0, 11.0),
        ],
        'c' => vec![
            (7.0, 6.0, 5.0, 5.0),
            (5.0, 5.0, 2.0, 7.0),
            (2.0, 7.0, 2.0, 10.0),
            (2.0, 10.0, 5.0, 12.0),
            (5.0, 12.0, 7.0, 11.0),
        ],
        'D' => vec![
            (2.0, 2.0, 2.0, 12.0),
            (2.0, 2.0, 5.0, 2.0),
            (5.0, 2.0, 7.0, 4.0),
            (7.0, 4.0, 7.0, 10.0),
            (7.0, 10.0, 5.0, 12.0),
            (2.0, 12.0, 5.0, 12.0),
        ],
        'd' => vec![
            (7.0, 2.0, 7.0, 12.0),
            (7.0, 7.0, 4.0, 5.0),
            (4.0, 5.0, 2.0, 7.0),
            (2.0, 7.0, 2.0, 10.0),
            (2.0, 10.0, 4.0, 12.0),
            (4.0, 12.0, 7.0, 12.0),
        ],
        'E' => vec![
            (2.0, 2.0, 2.0, 12.0),
            (2.0, 2.0, 7.0, 2.0),
            (2.0, 7.0, 6.0, 7.0),
            (2.0, 12.0, 7.0, 12.0),
        ],
        'e' => vec![
            (2.0, 8.0, 7.0, 8.0),
            (7.0, 8.0, 7.0, 6.0),
            (7.0, 6.0, 4.0, 5.0),
            (4.0, 5.0, 2.0, 7.0),
            (2.0, 7.0, 2.0, 10.0),
            (2.0, 10.0, 4.0, 12.0),
            (4.0, 12.0, 7.0, 11.0),
        ],
        'F' => vec![
            (2.0, 2.0, 2.0, 12.0),
            (2.0, 2.0, 7.0, 2.0),
            (2.0, 7.0, 6.0, 7.0),
        ],
        'f' => vec![
            (6.0, 3.0, 5.0, 2.0),
            (5.0, 2.0, 4.0, 4.0),
            (4.0, 4.0, 4.0, 12.0),
            (2.0, 6.0, 6.0, 6.0),
        ],
        'G' => vec![
            (7.0, 3.0, 4.0, 2.0),
            (4.0, 2.0, 2.0, 4.0),
            (2.0, 4.0, 2.0, 10.0),
            (2.0, 10.0, 4.0, 12.0),
            (4.0, 12.0, 7.0, 10.0),
            (7.0, 10.0, 7.0, 7.0),
            (5.0, 7.0, 7.0, 7.0),
        ],
        'g' => vec![
            (2.0, 7.0, 2.0, 10.0),
            (2.0, 10.0, 4.0, 12.0),
            (4.0, 12.0, 7.0, 12.0),
            (7.0, 5.0, 7.0, 13.0),
            (7.0, 13.0, 5.0, 14.0),
            (5.0, 14.0, 2.0, 13.0),
            (7.0, 5.0, 4.0, 5.0),
            (4.0, 5.0, 2.0, 7.0),
        ],
        'H' => vec![
            (2.0, 2.0, 2.0, 12.0),
            (7.0, 2.0, 7.0, 12.0),
            (2.0, 7.0, 7.0, 7.0),
        ],
        'h' => vec![
            (2.0, 2.0, 2.0, 12.0),
            (2.0, 7.0, 5.0, 5.0),
            (5.0, 5.0, 7.0, 7.0),
            (7.0, 7.0, 7.0, 12.0),
        ],
        'I' => vec![
            (3.0, 2.0, 6.0, 2.0),
            (4.5, 2.0, 4.5, 12.0),
            (3.0, 12.0, 6.0, 12.0),
        ],
        'i' => vec![(4.0, 3.0, 5.0, 4.0), (4.0, 6.0, 4.0, 12.0)],
        'J' => vec![
            (4.0, 2.0, 7.0, 2.0),
            (6.0, 2.0, 6.0, 10.0),
            (6.0, 10.0, 4.0, 12.0),
            (4.0, 12.0, 2.0, 10.0),
        ],
        'j' => vec![
            (5.0, 3.0, 6.0, 4.0),
            (5.0, 6.0, 5.0, 12.0),
            (5.0, 12.0, 3.0, 14.0),
            (3.0, 14.0, 2.0, 13.0),
        ],
        'K' => vec![
            (2.0, 2.0, 2.0, 12.0),
            (7.0, 2.0, 2.0, 7.0),
            (2.0, 7.0, 7.0, 12.0),
        ],
        'k' => vec![
            (2.0, 2.0, 2.0, 12.0),
            (7.0, 5.0, 2.0, 9.0),
            (2.0, 9.0, 7.0, 12.0),
        ],
        'L' => vec![(2.0, 2.0, 2.0, 12.0), (2.0, 12.0, 7.0, 12.0)],
        'l' => vec![(4.0, 2.0, 4.0, 12.0), (4.0, 12.0, 6.0, 12.0)],
        'M' => vec![
            (1.0, 12.0, 1.0, 2.0),
            (1.0, 2.0, 4.0, 7.0),
            (4.0, 7.0, 7.0, 2.0),
            (7.0, 2.0, 7.0, 12.0),
        ],
        'm' => vec![
            (1.0, 12.0, 1.0, 5.0),
            (1.0, 6.0, 3.0, 5.0),
            (3.0, 5.0, 4.0, 6.0),
            (4.0, 6.0, 4.0, 12.0),
            (4.0, 6.0, 6.0, 5.0),
            (6.0, 5.0, 7.0, 6.0),
            (7.0, 6.0, 7.0, 12.0),
        ],
        'N' => vec![
            (2.0, 12.0, 2.0, 2.0),
            (2.0, 2.0, 7.0, 12.0),
            (7.0, 12.0, 7.0, 2.0),
        ],
        'n' => vec![
            (2.0, 12.0, 2.0, 5.0),
            (2.0, 6.0, 5.0, 5.0),
            (5.0, 5.0, 7.0, 7.0),
            (7.0, 7.0, 7.0, 12.0),
        ],
        'O' => vec![
            (3.0, 2.0, 6.0, 2.0),
            (6.0, 2.0, 7.0, 4.0),
            (7.0, 4.0, 7.0, 10.0),
            (7.0, 10.0, 6.0, 12.0),
            (3.0, 12.0, 6.0, 12.0),
            (3.0, 12.0, 2.0, 10.0),
            (2.0, 10.0, 2.0, 4.0),
            (2.0, 4.0, 3.0, 2.0),
        ],
        'o' => vec![
            (3.0, 5.0, 6.0, 5.0),
            (6.0, 5.0, 7.0, 7.0),
            (7.0, 7.0, 7.0, 10.0),
            (7.0, 10.0, 6.0, 12.0),
            (3.0, 12.0, 6.0, 12.0),
            (3.0, 12.0, 2.0, 10.0),
            (2.0, 10.0, 2.0, 7.0),
            (2.0, 7.0, 3.0, 5.0),
        ],
        'P' => vec![
            (2.0, 2.0, 2.0, 12.0),
            (2.0, 2.0, 6.0, 2.0),
            (6.0, 2.0, 7.0, 4.0),
            (7.0, 4.0, 6.0, 7.0),
            (2.0, 7.0, 6.0, 7.0),
        ],
        'p' => vec![
            (2.0, 5.0, 2.0, 14.0),
            (2.0, 7.0, 5.0, 5.0),
            (5.0, 5.0, 7.0, 7.0),
            (7.0, 7.0, 7.0, 10.0),
            (7.0, 10.0, 5.0, 12.0),
            (2.0, 12.0, 5.0, 12.0),
        ],
        'Q' => vec![
            (3.0, 2.0, 6.0, 2.0),
            (6.0, 2.0, 7.0, 4.0),
            (7.0, 4.0, 7.0, 10.0),
            (7.0, 10.0, 6.0, 12.0),
            (3.0, 12.0, 6.0, 12.0),
            (3.0, 12.0, 2.0, 10.0),
            (2.0, 10.0, 2.0, 4.0),
            (2.0, 4.0, 3.0, 2.0),
            (5.0, 9.0, 7.0, 13.0),
        ],
        'q' => vec![
            (7.0, 5.0, 7.0, 14.0),
            (7.0, 7.0, 4.0, 5.0),
            (4.0, 5.0, 2.0, 7.0),
            (2.0, 7.0, 2.0, 10.0),
            (2.0, 10.0, 4.0, 12.0),
            (4.0, 12.0, 7.0, 12.0),
        ],
        'R' => vec![
            (2.0, 2.0, 2.0, 12.0),
            (2.0, 2.0, 6.0, 2.0),
            (6.0, 2.0, 7.0, 4.0),
            (7.0, 4.0, 6.0, 7.0),
            (2.0, 7.0, 6.0, 7.0),
            (4.0, 7.0, 7.0, 12.0),
        ],
        'r' => vec![
            (2.0, 5.0, 2.0, 12.0),
            (2.0, 6.0, 5.0, 5.0),
            (5.0, 5.0, 7.0, 6.0),
        ],
        'S' => vec![
            (7.0, 3.0, 4.0, 2.0),
            (4.0, 2.0, 2.0, 4.0),
            (2.0, 4.0, 3.0, 6.0),
            (3.0, 6.0, 6.0, 8.0),
            (6.0, 8.0, 7.0, 10.0),
            (7.0, 10.0, 4.0, 12.0),
            (4.0, 12.0, 2.0, 11.0),
        ],
        's' => vec![
            (7.0, 6.0, 5.0, 5.0),
            (5.0, 5.0, 2.0, 7.0),
            (2.0, 7.0, 7.0, 10.0),
            (7.0, 10.0, 5.0, 12.0),
            (5.0, 12.0, 2.0, 11.0),
        ],
        'T' => vec![(1.0, 2.0, 8.0, 2.0), (4.5, 2.0, 4.5, 12.0)],
        't' => vec![
            (4.0, 2.0, 4.0, 10.0),
            (4.0, 10.0, 6.0, 12.0),
            (6.0, 12.0, 7.0, 12.0),
            (2.0, 6.0, 6.0, 6.0),
        ],
        'U' => vec![
            (2.0, 2.0, 2.0, 10.0),
            (2.0, 10.0, 4.0, 12.0),
            (4.0, 12.0, 7.0, 10.0),
            (7.0, 10.0, 7.0, 2.0),
        ],
        'u' => vec![
            (2.0, 5.0, 2.0, 10.0),
            (2.0, 10.0, 4.0, 12.0),
            (4.0, 12.0, 7.0, 12.0),
            (7.0, 5.0, 7.0, 12.0),
        ],
        'V' => vec![(1.0, 2.0, 4.0, 12.0), (4.0, 12.0, 7.0, 2.0)],
        'v' => vec![(2.0, 5.0, 4.5, 12.0), (4.5, 12.0, 7.0, 5.0)],
        'W' => vec![
            (0.0, 2.0, 2.0, 12.0),
            (2.0, 12.0, 4.0, 7.0),
            (4.0, 7.0, 6.0, 12.0),
            (6.0, 12.0, 8.0, 2.0),
        ],
        'w' => vec![
            (1.0, 5.0, 2.5, 12.0),
            (2.5, 12.0, 4.0, 7.0),
            (4.0, 7.0, 5.5, 12.0),
            (5.5, 12.0, 7.0, 5.0),
        ],
        'X' => vec![(2.0, 2.0, 7.0, 12.0), (7.0, 2.0, 2.0, 12.0)],
        'x' => vec![(2.0, 5.0, 7.0, 12.0), (7.0, 5.0, 2.0, 12.0)],
        'Y' => vec![
            (1.0, 2.0, 4.0, 7.0),
            (7.0, 2.0, 4.0, 7.0),
            (4.0, 7.0, 4.0, 12.0),
        ],
        'y' => vec![
            (2.0, 5.0, 4.5, 10.0),
            (7.0, 5.0, 4.5, 10.0),
            (4.5, 10.0, 3.0, 14.0),
        ],
        'Z' => vec![
            (2.0, 2.0, 7.0, 2.0),
            (7.0, 2.0, 2.0, 12.0),
            (2.0, 12.0, 7.0, 12.0),
        ],
        'z' => vec![
            (2.0, 5.0, 7.0, 5.0),
            (7.0, 5.0, 2.0, 12.0),
            (2.0, 12.0, 7.0, 12.0),
        ],
        '0' => vec![
            (3.0, 2.0, 6.0, 2.0),
            (6.0, 2.0, 7.0, 4.0),
            (7.0, 4.0, 7.0, 10.0),
            (7.0, 10.0, 6.0, 12.0),
            (3.0, 12.0, 6.0, 12.0),
            (3.0, 12.0, 2.0, 10.0),
            (2.0, 10.0, 2.0, 4.0),
            (2.0, 4.0, 3.0, 2.0),
        ],
        '1' => vec![
            (3.0, 4.0, 4.5, 2.0),
            (4.5, 2.0, 4.5, 12.0),
            (3.0, 12.0, 6.0, 12.0),
        ],
        '2' => vec![
            (2.0, 4.0, 3.0, 2.0),
            (3.0, 2.0, 6.0, 2.0),
            (6.0, 2.0, 7.0, 4.0),
            (7.0, 4.0, 2.0, 12.0),
            (2.0, 12.0, 7.0, 12.0),
        ],
        '3' => vec![
            (2.0, 3.0, 3.0, 2.0),
            (3.0, 2.0, 6.0, 2.0),
            (6.0, 2.0, 7.0, 4.0),
            (7.0, 4.0, 5.0, 7.0),
            (5.0, 7.0, 7.0, 10.0),
            (7.0, 10.0, 6.0, 12.0),
            (3.0, 12.0, 6.0, 12.0),
            (3.0, 12.0, 2.0, 11.0),
        ],
        '4' => vec![
            (6.0, 2.0, 2.0, 8.0),
            (2.0, 8.0, 7.0, 8.0),
            (6.0, 2.0, 6.0, 12.0),
        ],
        '5' => vec![
            (7.0, 2.0, 2.0, 2.0),
            (2.0, 2.0, 2.0, 6.0),
            (2.0, 6.0, 6.0, 6.0),
            (6.0, 6.0, 7.0, 9.0),
            (7.0, 9.0, 6.0, 12.0),
            (3.0, 12.0, 6.0, 12.0),
            (3.0, 12.0, 2.0, 11.0),
        ],
        '6' => vec![
            (6.0, 2.0, 3.0, 2.0),
            (3.0, 2.0, 2.0, 4.0),
            (2.0, 4.0, 2.0, 10.0),
            (2.0, 10.0, 3.0, 12.0),
            (3.0, 12.0, 6.0, 12.0),
            (6.0, 12.0, 7.0, 10.0),
            (7.0, 10.0, 7.0, 7.0),
            (7.0, 7.0, 6.0, 6.0),
            (2.0, 6.0, 6.0, 6.0),
        ],
        '7' => vec![(2.0, 2.0, 7.0, 2.0), (7.0, 2.0, 4.0, 12.0)],
        '8' => vec![
            (3.0, 2.0, 6.0, 2.0),
            (6.0, 2.0, 7.0, 4.0),
            (7.0, 4.0, 6.0, 6.0),
            (3.0, 6.0, 6.0, 6.0),
            (3.0, 6.0, 2.0, 4.0),
            (2.0, 4.0, 3.0, 2.0),
            (3.0, 6.0, 2.0, 9.0),
            (2.0, 9.0, 3.0, 12.0),
            (3.0, 12.0, 6.0, 12.0),
            (6.0, 12.0, 7.0, 9.0),
            (7.0, 9.0, 6.0, 6.0),
        ],
        '9' => vec![
            (7.0, 6.0, 6.0, 2.0),
            (6.0, 2.0, 3.0, 2.0),
            (3.0, 2.0, 2.0, 4.0),
            (2.0, 4.0, 2.0, 5.0),
            (2.0, 5.0, 3.0, 7.0),
            (3.0, 7.0, 7.0, 7.0),
            (7.0, 2.0, 7.0, 10.0),
            (7.0, 10.0, 4.0, 12.0),
        ],
        '.' => vec![
            (4.0, 11.0, 5.0, 11.0),
            (4.0, 11.0, 4.0, 12.0),
            (5.0, 11.0, 5.0, 12.0),
            (4.0, 12.0, 5.0, 12.0),
        ],
        ',' => vec![(4.5, 10.0, 4.5, 12.0), (4.5, 12.0, 3.5, 13.0)],
        ':' => vec![(4.0, 4.0, 5.0, 5.0), (4.0, 10.0, 5.0, 11.0)],
        '/' => vec![(7.0, 2.0, 2.0, 12.0)],
        '\\' => vec![(2.0, 2.0, 7.0, 12.0)],
        '-' => vec![(2.0, 7.0, 7.0, 7.0)],
        '_' => vec![(1.0, 12.0, 8.0, 12.0)],
        '=' => vec![(2.0, 5.0, 7.0, 5.0), (2.0, 9.0, 7.0, 9.0)],
        '?' => vec![
            (2.0, 3.0, 3.0, 2.0),
            (3.0, 2.0, 6.0, 2.0),
            (6.0, 2.0, 7.0, 4.0),
            (7.0, 4.0, 4.5, 7.0),
            (4.5, 7.0, 4.5, 9.0),
            (4.0, 11.0, 5.0, 12.0),
        ],
        '!' => vec![(4.5, 2.0, 4.5, 9.0), (4.0, 11.0, 5.0, 12.0)],
        '<' => vec![(7.0, 3.0, 2.0, 7.0), (2.0, 7.0, 7.0, 11.0)],
        '>' => vec![(2.0, 3.0, 7.0, 7.0), (7.0, 7.0, 2.0, 11.0)],
        '(' => vec![
            (5.0, 1.0, 3.0, 4.0),
            (3.0, 4.0, 3.0, 10.0),
            (3.0, 10.0, 5.0, 13.0),
        ],
        ')' => vec![
            (3.0, 1.0, 5.0, 4.0),
            (5.0, 4.0, 5.0, 10.0),
            (5.0, 10.0, 3.0, 13.0),
        ],
        '[' => vec![
            (3.0, 1.0, 6.0, 1.0),
            (3.0, 1.0, 3.0, 13.0),
            (3.0, 13.0, 6.0, 13.0),
        ],
        ']' => vec![
            (3.0, 1.0, 6.0, 1.0),
            (6.0, 1.0, 6.0, 13.0),
            (3.0, 13.0, 6.0, 13.0),
        ],
        '#' => vec![
            (3.0, 3.0, 3.0, 11.0),
            (6.0, 3.0, 6.0, 11.0),
            (1.0, 5.0, 8.0, 5.0),
            (1.0, 9.0, 8.0, 9.0),
        ],
        '@' => vec![
            (7.0, 4.0, 4.0, 2.0),
            (4.0, 2.0, 2.0, 4.0),
            (2.0, 4.0, 2.0, 10.0),
            (2.0, 10.0, 4.0, 12.0),
            (4.0, 12.0, 7.0, 10.0),
            (5.0, 5.0, 5.0, 9.0),
            (5.0, 9.0, 7.0, 9.0),
            (7.0, 4.0, 7.0, 9.0),
        ],
        '&' => vec![
            (5.0, 2.0, 3.0, 2.0),
            (3.0, 2.0, 2.0, 4.0),
            (2.0, 4.0, 3.0, 6.0),
            (3.0, 6.0, 2.0, 10.0),
            (2.0, 10.0, 4.0, 12.0),
            (4.0, 12.0, 7.0, 10.0),
            (3.0, 6.0, 7.0, 9.0),
        ],
        '+' => vec![(4.5, 3.0, 4.5, 11.0), (2.0, 7.0, 7.0, 7.0)],
        '*' => vec![
            (4.5, 3.0, 4.5, 11.0),
            (2.0, 5.0, 7.0, 9.0),
            (2.0, 9.0, 7.0, 5.0),
        ],
        '%' => vec![
            (2.0, 2.0, 3.0, 3.0),
            (7.0, 2.0, 2.0, 12.0),
            (6.0, 11.0, 7.0, 12.0),
        ],
        '^' => vec![(2.0, 5.0, 4.5, 2.0), (4.5, 2.0, 7.0, 5.0)],
        '~' => vec![
            (1.0, 7.0, 3.0, 5.0),
            (3.0, 5.0, 5.0, 7.0),
            (5.0, 7.0, 7.0, 5.0),
        ],
        '|' => vec![(4.5, 1.0, 4.5, 13.0)],
        '\'' | '"' => vec![(4.0, 2.0, 4.0, 4.0)],
        '{' => vec![
            (5.0, 1.0, 4.0, 2.0),
            (4.0, 2.0, 4.0, 5.0),
            (4.0, 5.0, 3.0, 7.0),
            (3.0, 7.0, 4.0, 9.0),
            (4.0, 9.0, 4.0, 12.0),
            (4.0, 12.0, 5.0, 13.0),
        ],
        '}' => vec![
            (4.0, 1.0, 5.0, 2.0),
            (5.0, 2.0, 5.0, 5.0),
            (5.0, 5.0, 6.0, 7.0),
            (6.0, 7.0, 5.0, 9.0),
            (5.0, 9.0, 5.0, 12.0),
            (5.0, 12.0, 4.0, 13.0),
        ],
        '$' => vec![
            (6.0, 3.0, 3.0, 3.0),
            (3.0, 3.0, 2.0, 5.0),
            (2.0, 5.0, 6.0, 8.0),
            (6.0, 8.0, 7.0, 10.0),
            (7.0, 10.0, 3.0, 12.0),
            (4.5, 1.0, 4.5, 13.0),
        ],
        '`' => vec![(3.0, 2.0, 5.0, 4.0)],
        _ => vec![
            (2.0, 2.0, 7.0, 2.0),
            (7.0, 2.0, 7.0, 12.0),
            (7.0, 12.0, 2.0, 12.0),
            (2.0, 12.0, 2.0, 2.0),
        ],
    }
}

#[derive(Clone, Copy, Debug)]
enum MenuItem<'a> {
    /// A leaf menu item. Fields are:
    /// - label shown (and used for command dispatch)
    /// - optional keyboard shortcut string
    /// - separator after this item
    /// - checked/toggled item
    /// - optional display override for the label (used for dynamic items where
    ///   the internal label is the URL/command and the shown text differs)
    /// - optional access-key character (mnemonic underlined when Alt is held)
    Item(
        &'a str,
        Option<&'a str>,
        bool,
        bool,
        Option<&'a str>,
        Option<char>,
    ),
    Submenu(&'a str, Option<char>, &'a [MenuItem<'a>]),
}

const fn mi(
    label: &'static str,
    shortcut: Option<&'static str>,
    separator: bool,
    checked: bool,
    access_key: Option<char>,
) -> MenuItem<'static> {
    MenuItem::Item(label, shortcut, separator, checked, None, access_key)
}

const MENU_BAR: &[MenuItem<'static>] = &[
    MenuItem::Submenu(
        "File",
        Some('F'),
        &[
            mi("New Tab", Some("Ctrl+T"), false, false, Some('N')),
            mi("New Window", Some("Ctrl+N"), false, false, Some('W')),
            mi("Open Location...", Some("Ctrl+L"), false, false, Some('O')),
            mi("Save Page As...", None, false, false, Some('S')),
            mi("Close Window", Some("Ctrl+W"), true, false, None),
            mi("Quit", Some("Ctrl+Q"), false, false, None),
        ],
    ),
    MenuItem::Submenu(
        "Edit",
        Some('E'),
        &[
            mi("Undo", Some("Ctrl+Z"), false, false, Some('Z')),
            mi("Cut", Some("Ctrl+X"), false, false, Some('X')),
            mi("Copy", Some("Ctrl+C"), false, false, Some('C')),
            mi("Paste", Some("Ctrl+V"), false, false, Some('V')),
            mi("Select All", Some("Ctrl+A"), false, false, Some('A')),
            mi("Copy Page Address", None, true, false, None),
            mi("Find", Some("Ctrl+F"), true, false, None),
            mi("Find Next", Some("F3"), false, false, None),
            mi("Find Previous", Some("Shift+F3"), false, false, None),
        ],
    ),
    MenuItem::Submenu(
        "View",
        Some('V'),
        &[
            mi("Reload", Some("Ctrl+R"), false, false, Some('R')),
            mi("Hard Reload", Some("Ctrl+Shift+R"), false, false, None),
            mi("Stop", Some("Esc"), true, false, Some('S')),
            mi("Home", Some("Alt+Home"), true, false, None),
            mi(
                "Bookmarks Bar",
                Some("Ctrl+Shift+B"),
                false,
                true,
                Some('B'),
            ),
            mi("Status Bar", None, true, false, None),
            mi("Light", None, false, false, None),
            mi("Dark", None, false, false, None),
            mi("System", None, false, false, None),
            mi("Toggle Theme", None, true, false, None),
            mi("Zoom In", Some("Ctrl++"), false, false, None),
            mi("Zoom Out", Some("Ctrl+-"), false, false, None),
            mi("Reset Zoom", Some("Ctrl+0"), true, false, None),
            mi("Full Screen", Some("F11"), false, false, Some('F')),
            mi("View Page Source", Some("Ctrl+U"), false, false, None),
        ],
    ),
    MenuItem::Submenu(
        "History",
        Some('H'),
        &[
            mi("Back", Some("Alt+Left"), false, false, None),
            mi("Forward", Some("Alt+Right"), false, false, None),
            mi(
                "Reopen Closed Tab",
                Some("Ctrl+Shift+T"),
                true,
                false,
                Some('R'),
            ),
            mi("Show All History", Some("Ctrl+H"), false, false, Some('H')),
            mi("Clear Recent History", None, false, false, None),
            mi("Clear History", None, true, false, Some('C')),
        ],
    ),
    MenuItem::Submenu(
        "Bookmarks",
        Some('B'),
        &[
            mi("Add Bookmark", Some("Ctrl+D"), false, false, Some('A')),
            mi("Use Current Page as Homepage", None, false, false, None),
            mi(
                "Show Bookmarks",
                Some("Ctrl+Shift+O"),
                false,
                false,
                Some('B'),
            ),
            mi("Import Bookmarks", None, false, false, None),
            mi("Export Bookmarks", None, true, false, None),
            mi("Clear Bookmarks", None, true, false, None),
        ],
    ),
    MenuItem::Submenu(
        "Tools",
        Some('T'),
        &[
            mi("Settings", Some("Ctrl+,"), false, false, None),
            mi("Downloads", Some("Ctrl+J"), false, false, Some('D')),
            mi("Open Downloads Folder", None, true, false, None),
            mi("Clear Browsing Data...", None, true, false, None),
            mi("Toolbar Hints", None, true, false, Some('H')),
            mi("Developer Tools", Some("F12"), false, false, None),
            mi("Console", Some("Ctrl+I"), true, false, None),
            mi("Reset Settings", None, false, false, None),
        ],
    ),
    MenuItem::Submenu(
        "Help",
        Some('L'),
        &[
            mi("Keyboard Shortcuts", None, false, false, None),
            mi("About", None, true, false, Some('A')),
        ],
    ),
];

/// Minimal HTML text escaping for the initial-loading placeholder.
fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn log_dir() -> std::path::PathBuf {
    std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join(".config/incognidium")
}

/// Buffer holding recent log lines so the in-app console can display them.
/// Written by the logger and drained by the shell on each render.
static APP_LOG_BUFFER: OnceLock<std::sync::Mutex<Vec<String>>> = OnceLock::new();

/// Writer that duplicates env_logger output to stderr and a rotating log file.
struct TeeLogger {
    file: std::sync::Mutex<std::fs::File>,
    line_buf: std::sync::Mutex<Vec<u8>>,
}

impl TeeLogger {
    /// Push complete log lines into the shared in-app console buffer.
    fn push_lines(&self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let Some(buf) = APP_LOG_BUFFER.get() else {
            return;
        };
        let Ok(mut line_buf) = self.line_buf.lock() else {
            return;
        };
        line_buf.extend_from_slice(data);
        let mut consumed = 0usize;
        for (i, b) in line_buf.iter().enumerate() {
            if *b == b'\n' {
                let line = String::from_utf8_lossy(&line_buf[consumed..i]).to_string();
                if !line.is_empty() {
                    if let Ok(mut b) = buf.lock() {
                        b.push(line);
                    }
                }
                consumed = i + 1;
            }
        }
        if consumed > 0 {
            line_buf.drain(..consumed);
        }
    }
}

impl std::io::Write for TeeLogger {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let written = std::io::stderr().write(buf)?;
        let _ = self.file.lock().unwrap().write(buf);
        self.push_lines(&buf[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::stderr().flush()?;
        let _ = self.file.lock().unwrap().flush();
        // If the buffer ends without a newline, treat the remainder as a line.
        if let Some(buf) = APP_LOG_BUFFER.get() {
            if let Ok(mut line_buf) = self.line_buf.lock() {
                if !line_buf.is_empty() {
                    let line = String::from_utf8_lossy(&line_buf).to_string();
                    if !line.is_empty() {
                        if let Ok(mut b) = buf.lock() {
                            b.push(line);
                        }
                    }
                    line_buf.clear();
                }
            }
        }
        Ok(())
    }
}

fn drain_app_log_lines() -> Vec<String> {
    APP_LOG_BUFFER
        .get()
        .map(|b| std::mem::take(&mut *b.lock().unwrap()))
        .unwrap_or_default()
}

fn init_logging() {
    let _ = APP_LOG_BUFFER.set(std::sync::Mutex::new(Vec::new()));
    let _ = std::fs::create_dir_all(log_dir());
    let log_path = log_dir().join("app.log");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .expect("failed to open app log");
    let tee = Box::new(TeeLogger {
        file: std::sync::Mutex::new(file),
        line_buf: std::sync::Mutex::new(Vec::new()),
    });

    let mut builder = env_logger::Builder::from_default_env();
    if std::env::var("RUST_LOG").is_err() {
        builder.filter_level(log::LevelFilter::Info);
    }
    builder.target(env_logger::Target::Pipe(tee));
    builder.init();
}

fn write_panic_log(info: &std::panic::PanicHookInfo) {
    let msg = format!(
        "PANIC at {}: {}\n",
        info.location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_else(|| "unknown location".to_string()),
        info.payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(|s| s.as_str()))
            .unwrap_or("unknown panic")
    );
    let _ = std::fs::create_dir_all(log_dir());
    let path = log_dir().join("panic.log");
    let _ = std::fs::write(&path, msg);
}

fn main() {
    init_logging();
    std::panic::set_hook(Box::new(|info| {
        log::error!("panic: {}", info);
        write_panic_log(info);
    }));

    log::info!("Incognidium {} starting", env!("CARGO_PKG_VERSION"));

    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--version") {
        println!("Incognidium {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if args.iter().any(|a| a == "--help") {
        println!(
            "Usage: incognidium [OPTIONS] [URL]\n\nOptions:\n  --mcp      Run the DevTools MCP server on stdio\n  --version  Print the browser version\n  --help     Print this help message"
        );
        return;
    }
    let mcp_mode = args.iter().any(|a| a == "--mcp");
    let settings = load_settings();
    let bookmarks = load_bookmarks();
    let history = load_history();

    log::info!(
        "settings loaded: theme={:?}, homepage={}, search_engine={}",
        settings.theme,
        settings.homepage,
        settings.search_engine_url
    );

    let ud = incognidium_chrome::UserData {
        settings: settings.clone(),
        bookmarks: bookmarks.clone(),
        history: history.clone(),
        closed_tabs: Vec::new(),
    };

    // Use a command-line URL if provided; otherwise obey the configured startup
    // behavior (new-tab page, homepage, or last session).
    let explicit_arg = args.iter().skip(1).find(|a| *a != "--mcp").cloned();
    let (initial_url, local_html) = match explicit_arg {
        Some(arg) => (arg.clone(), build_local_page(&arg, &ud, None)),
        None => choose_startup_page(&settings, &history, &ud),
    };

    // The downloads manager lives in App, so about:downloads cannot be built
    // from build_local_page at startup. Treat it as a local page with a
    // placeholder and let App render the real downloads page once created.
    let needs_local_placeholder = local_html.is_none()
        && (initial_url == "about:downloads" || initial_url.starts_with("about:downloads?"));

    // Open the window *immediately*. If the target is a local page we build it
    // inline; otherwise we show a lightweight placeholder and fetch the real
    // page on a background thread (challenge solving can take many seconds).
    let (initial_url, initial_html, pending_initial_load) = if let Some(html) = local_html {
        let slot: Arc<Mutex<Option<Result<(String, String), String>>>> = Arc::new(Mutex::new(None));
        (initial_url, html, slot)
    } else if needs_local_placeholder {
        let placeholder = format!(
            r#"<html><head><meta charset="utf-8"></head><body style="font-family:sans-serif;padding:24px;color:#555"><p>Loading {url}…</p></body></html>"#,
            url = html_escape(&initial_url)
        );
        let slot: Arc<Mutex<Option<Result<(String, String), String>>>> = Arc::new(Mutex::new(None));
        (initial_url, placeholder, slot)
    } else {
        let placeholder = format!(
            r#"<html><head><meta charset="utf-8"></head><body style="font-family:sans-serif;padding:24px;color:#555"><p>Loading {url}…</p></body></html>"#,
            url = html_escape(&initial_url)
        );
        let slot: Arc<Mutex<Option<Result<(String, String), String>>>> = Arc::new(Mutex::new(None));
        let slot_thread = Arc::clone(&slot);
        let target = initial_url.clone();
        // Prime the event loop to poll until the fetch lands: the thread
        // stores the result; about_to_wait drains it and re-renders.
        std::thread::spawn(move || {
            let result = match incognidium_shell::fetch_solving_challenges_engine(&target) {
                Ok(mut resp) => {
                    if let Some(next) =
                        incognidium_shell::meta_refresh_target(&resp.body, &resp.url)
                    {
                        if let Ok(redirect) = fetch_url(&next) {
                            resp = redirect;
                        }
                    }
                    Ok((resp.url, resp.body))
                }
                Err(e) => Err(e),
            };
            *slot_thread.lock().unwrap() = Some(result);
        });
        (initial_url, placeholder, slot)
    };

    let event_loop = match EventLoop::new() {
        Ok(el) => el,
        Err(e) => {
            log::error!("[chrome] failed to create event loop: {e}");
            return;
        }
    };
    let mut app = App::new(
        initial_url.clone(),
        initial_html,
        settings.clone(),
        pending_initial_load,
    );
    app.event_loop_proxy = Some(event_loop.create_proxy());
    // Open the in-app console automatically so developers see JS output without
    // having to remember the Ctrl+I shortcut or menu item.
    app.console_visible = true;
    // For local pages whose content depends on App state (about:downloads),
    // render the real page now that the downloads manager exists.
    if needs_local_placeholder {
        app.navigate(&initial_url);
    }
    log::info!(
        "window created, initial_url={} theme={:?}",
        initial_url,
        settings.theme
    );

    if mcp_mode {
        let proxy = event_loop.create_proxy();
        let bridge = DevToolsBridge::new(Box::new(move || {
            let _ = proxy.send_event(());
        }));
        app.devtools = Some(bridge.clone());

        std::thread::spawn(move || {
            incognidium_devtools::run_mcp_server(bridge);
        });

        eprintln!("Incognidium MCP server started on stdio");
    }

    if let Err(e) = event_loop.run_app(&mut app) {
        log::error!("[chrome] event loop failed: {e}");
    }
    log::info!("Incognidium exiting");
}

/// Extract URLs from `background-image: url(...)` declarations in CSS text.
/// Returns the raw URL string (without quotes) and the cleaned URL.
fn extract_css_image_urls(css: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let lower = css.to_ascii_lowercase();
    let mut start = 0usize;
    // Match both `background-image: url(...)` and the shorthand
    // `background: ... url(...) ...` declarations.
    while let Some(pos) = lower[start..].find("url(") {
        let pos = start + pos;
        // Walk back to the start of the declaration so we can skip data: URLs
        // that appear inside shorthand background values.
        let decl_start = lower[..pos].rfind(';').map(|p| p + 1).unwrap_or(0);
        let decl_end = lower[pos..]
            .find(';')
            .map(|p| pos + p)
            .unwrap_or(lower.len());
        let _decl = &css[decl_start..decl_end];

        let url_start = pos + 4;
        let rest = &css[url_start..];
        let rest = rest.trim_start();
        let (open, close) = if rest.starts_with('"') {
            ('"', '"')
        } else if rest.starts_with('\'') {
            ('\'', '\'')
        } else {
            (' ', ')')
        };
        let rest = if open == ' ' { rest } else { &rest[1..] };
        if let Some(end_idx) = rest.find(close) {
            let raw = rest[..end_idx].trim().to_string();
            if !raw.is_empty() && !raw.starts_with("data:") {
                out.push((raw.clone(), raw));
            }
        }
        start = pos + 1;
    }
    out
}

#[cfg(test)]
mod ui_tests {
    use super::*;

    #[test]
    fn measure_text_range_empty() {
        assert_eq!(measure_text_range("", 0, 0, 1.0), 0.0);
    }

    #[test]
    fn address_cursor_index_clamps_to_len() {
        let idx = address_bar_cursor_index("hello world", 1000.0, 1.0);
        assert_eq!(idx, "hello world".chars().count());
    }
    #[test]
    fn find_bar_close_resets_cursor_state() {
        let settings = incognidium_chrome::Settings::default();
        let mut app = App::new(
            "about:blank".to_string(),
            "<html></html>".to_string(),
            settings,
            Arc::new(Mutex::new(None)),
        );
        app.find_bar_visible = true;
        app.find_query = "hello".to_string();
        app.find_cursor_pos = 3;
        app.find_all_selected = true;
        app.find_select_start = 0;
        app.find_select_end = 5;
        app.close_find_bar();
        assert!(!app.find_bar_visible);
        assert!(app.find_query.is_empty());
        assert_eq!(app.find_cursor_pos, 0);
        assert!(!app.find_all_selected);
        assert_eq!(app.find_select_start, 0);
        assert_eq!(app.find_select_end, 0);
    }

    #[test]
    fn find_bar_insert_at_cursor_updates_query() {
        let settings = incognidium_chrome::Settings::default();
        let mut app = App::new(
            "about:blank".to_string(),
            "<html></html>".to_string(),
            settings,
            Arc::new(Mutex::new(None)),
        );
        app.find_bar_visible = true;
        app.find_query = "abc".to_string();
        app.find_cursor_pos = 1;
        let byte_pos = app
            .find_query
            .char_indices()
            .nth(app.find_cursor_pos)
            .map(|(i, _)| i)
            .unwrap_or(app.find_query.len());
        app.find_query.insert(byte_pos, 'X');
        app.find_cursor_pos += 1;
        assert_eq!(app.find_query, "aXbc");
        assert_eq!(app.find_cursor_pos, 2);
    }

    #[test]
    fn bookmark_menu_recent_lists_last_saved() {
        let settings = incognidium_chrome::Settings::default();
        let mut app = App::new(
            "about:blank".to_string(),
            "<html></html>".to_string(),
            settings,
            Arc::new(Mutex::new(None)),
        );
        app.bookmarks.push(incognidium_chrome::Bookmark {
            title: "Example".to_string(),
            url: "about:blank".to_string(),
            created_at: 0,
            folder: None,
        });
        app.refresh_bookmark_menu_items();
        assert_eq!(app.bookmark_menu_items.len(), 1);
        let dropdown = app.bookmark_dropdown_items();
        let found = dropdown.iter().any(|item| {
            if let MenuItem::Item(label, _, _, _, Some(title), _) = item {
                *label == "about:blank" && *title == "Example"
            } else {
                false
            }
        });
        assert!(found);
    }

    #[test]
    fn tools_menu_recent_downloads_lists_last_item() {
        let settings = incognidium_chrome::Settings::default();
        let mut app = App::new(
            "about:blank".to_string(),
            "<html></html>".to_string(),
            settings,
            Arc::new(Mutex::new(None)),
        );
        // Simulate a completed download by injecting directly into the manager.
        // The manager exposes items_mut only in test builds.
        app.downloads.items_mut().clear();
        app.downloads.items_mut().push(chrome_ui::Download {
            id: 1,
            url: "https://example.test/file.txt".to_string(),
            filename: "file.txt".to_string(),
            path: std::path::PathBuf::from("/tmp/file.txt"),
            status: chrome_ui::DownloadStatus::Done,
            bytes_received: 0,
            total_bytes: None,
            start_time: 0,
            cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
        app.refresh_download_menu_items();
        assert_eq!(app.download_menu_items.len(), 1);
        let dropdown = app.tools_dropdown_items();
        let found = dropdown.iter().any(|item| {
            if let MenuItem::Item(label, _, _, _, Some(title), _) = item {
                *label == "about:downloads?show=0" && *title == "file.txt"
            } else {
                false
            }
        });
        assert!(found);
    }
}
