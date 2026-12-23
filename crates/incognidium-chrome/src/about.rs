use crate::bookmarks::{bookmark_folder_name, is_bookmark_folder};
use crate::persistence::{Bookmark, HistoryEntry, Settings, StartupBehavior, UserData};
use crate::theme::{Theme, ThemeName};

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn theme_option(selected: ThemeName, value: ThemeName, label: &str) -> String {
    let sel = if selected == value { " selected" } else { "" };
    format!(
        r#"<option value="{}"{}>{}</option>"#,
        value_label(&value),
        sel,
        label
    )
}

fn startup_option(selected: StartupBehavior, value: StartupBehavior, label: &str) -> String {
    let sel = if selected == value { " selected" } else { "" };
    let val = match value {
        StartupBehavior::NewTabPage => "new-tab-page",
        StartupBehavior::Homepage => "homepage",
        StartupBehavior::RestoreSession => "restore-session",
    };
    format!(r#"<option value="{}"{}>{}</option>"#, val, sel, label)
}

fn value_label(name: &ThemeName) -> &'static str {
    match name {
        ThemeName::Light => "light",
        ThemeName::Dark => "dark",
        ThemeName::System => "system",
    }
}

fn checkbox_setting(id: &str, label: &str, checked: bool, note: &str) -> String {
    let checked_attr = if checked { " checked" } else { "" };
    format!(
        r#"<div class="form-row checkbox-row">
<label class="checkbox-label" for="{id}">
<input type="checkbox" id="{id}" name="{id}" value="true" class="checkbox-input"{checked_attr}>
<span class="checkbox-text">{label}</span>
</label>
<p class="note">{note}</p>
</div>"#,
        id = html_escape(id),
        label = html_escape(label),
        checked_attr = checked_attr,
        note = html_escape(note),
    )
}

fn history_section_label(now_days: i64, then_days: i64) -> &'static str {
    let diff = now_days - then_days;
    if diff == 0 {
        "Today"
    } else if diff == 1 {
        "Yesterday"
    } else if diff <= 7 {
        "Last 7 days"
    } else if diff <= 30 {
        "Last 30 days"
    } else {
        "Older"
    }
}

fn format_history_timestamp(now_secs: u64, visited_at: u64) -> String {
    let diff = now_secs.saturating_sub(visited_at);
    if diff < 60 {
        return "Just now".to_string();
    }
    let now_days = (now_secs / 86400) as i64;
    let then_days = (visited_at / 86400) as i64;
    let rem = visited_at % 86400;
    let hh = (rem / 3600) as u32;
    let mm = ((rem % 3600) / 60) as u32;
    if now_days == then_days {
        return format!("{:02}:{:02}", hh, mm);
    }
    if now_days == then_days + 1 {
        return format!("{:02}:{:02}", hh, mm);
    }
    let (year, month, day) = unix_days_to_ymd(then_days);
    let now_year = unix_days_to_ymd(now_days).0;
    let month_name = month_name(month);
    if year == now_year {
        format!("{} {}, {:02}:{:02}", month_name, day, hh, mm)
    } else {
        format!("{} {}, {}, {:02}:{:02}", month_name, day, year, hh, mm)
    }
}

fn is_leap_year(y: i64) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}

fn month_days(year: i64) -> [i64; 12] {
    [
        31,
        if is_leap_year(year) { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ]
}

fn unix_days_to_ymd(mut days: i64) -> (i64, u32, u32) {
    let mut year = 1970;
    loop {
        let dim = if is_leap_year(year) { 366 } else { 365 };
        if days < dim {
            break;
        }
        days -= dim;
        year += 1;
    }
    let dim = month_days(year);
    let mut month = 1;
    for d in dim {
        if days < d {
            break;
        }
        days -= d;
        month += 1;
    }
    (year, month, (days + 1) as u32)
}

fn month_name(month: u32) -> &'static str {
    match month {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        12 => "Dec",
        _ => "???",
    }
}

pub fn build_local_page(
    url: &str,
    user_data: &UserData,
    page_source: Option<&str>,
) -> Option<String> {
    let theme = Theme::from_name(user_data.settings.theme, Theme::system_preference_light())
        .with_accent_color(user_data.settings.accent_color.as_deref());
    if url == "about:home" || url.starts_with("about:home?") {
        return Some(build_home_page(
            &user_data.settings,
            &user_data.bookmarks,
            &user_data.history,
            &user_data.closed_tabs,
            &theme,
        ));
    }
    if url == "about:about" {
        return Some(build_about_page(&theme));
    }
    if url == "about:settings" || url.starts_with("about:settings?") {
        let params: Vec<&str> = url
            .splitn(2, '?')
            .nth(1)
            .map(|qs| qs.split('&').collect())
            .unwrap_or_default();
        let banner = if params.iter().any(|p| *p == "saved=1") {
            Some("Settings saved.")
        } else if params.iter().any(|p| *p == "reset=1") {
            Some("Settings reset to defaults.")
        } else {
            None
        };
        return Some(build_settings_page(&user_data.settings, &theme, banner));
    }
    if url == "about:bookmarks" || url.starts_with("about:bookmarks?") {
        let params: Vec<&str> = url
            .splitn(2, '?')
            .nth(1)
            .map(|qs| qs.split('&').collect())
            .unwrap_or_default();
        let edit_url = params.iter().find_map(|p| {
            let mut it = p.splitn(2, '=');
            if it.next() == Some("edit") {
                it.next()
                    .and_then(|v| urlencoding::decode(v).ok())
                    .map(|s| s.into_owned())
            } else {
                None
            }
        });
        let banner = if params.iter().any(|p| *p == "saved=1") {
            Some("Bookmark updated.")
        } else {
            None
        };
        let folder = params.iter().find_map(|p| {
            let mut it = p.splitn(2, '=');
            if it.next() == Some("folder") {
                it.next()
                    .and_then(|v| urlencoding::decode(v).ok())
                    .map(|s| s.into_owned())
            } else {
                None
            }
        });
        return Some(build_bookmarks_page(
            &user_data.bookmarks,
            &theme,
            edit_url.as_deref(),
            banner,
            folder.as_deref(),
        ));
    }
    if url == "about:history" || url.starts_with("about:history?") {
        return Some(build_history_page(&user_data.history, &theme));
    }
    if url == "about:source" {
        return Some(build_source_page(page_source.unwrap_or("")));
    }
    if url == "about:blank" {
        let theme_css = theme.css_variables();
        return Some(format!(
            r#"<!DOCTYPE html>
<html><head><title>Blank Page</title>
<style>
{0}
body {{ font-family: system-ui, sans-serif; background: var(--bg); color: var(--fg); margin: 0; }}
</style>
</head><body></body></html>"#,
            theme_css
        ));
    }
    if url == "about:shortcuts" {
        return Some(build_shortcuts_page(&theme));
    }
    let _ = theme;
    None
}

fn hex_to_rgb_tuple(hex: &str) -> (u8, u8, u8) {
    let hex = hex.trim_start_matches('#');
    if hex.len() == 6 {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&hex[0..2], 16),
            u8::from_str_radix(&hex[2..4], 16),
            u8::from_str_radix(&hex[4..6], 16),
        ) {
            return (r, g, b);
        }
    }
    (0, 0, 0)
}

fn rgb_vars_from_theme(theme: &Theme) -> String {
    let (fg_r, fg_g, fg_b) = hex_to_rgb_tuple(&theme.page_fg);
    let (bg_r, bg_g, bg_b) = hex_to_rgb_tuple(&theme.page_bg);
    let (ac_r, ac_g, ac_b) = theme.accent;
    format!(
        r#":root {{ --fg-rgb: {},{},{}; --bg-rgb: {},{},{}; --accent-rgb: {},{},{}; }}
"#,
        fg_r, fg_g, fg_b, bg_r, bg_g, bg_b, ac_r, ac_g, ac_b
    )
}

pub fn build_home_page(
    settings: &Settings,
    bookmarks: &[Bookmark],
    history: &[HistoryEntry],
    closed_tabs: &[String],
    theme: &Theme,
) -> String {
    let search_url = html_escape(&settings.search_engine_url);
    let home_url = html_escape(&settings.homepage);
    let theme_css = theme.css_variables();
    let mut bm_folders: Vec<(String, Vec<&Bookmark>)> = Vec::new();
    let mut bm_uncategorized: Vec<&Bookmark> = Vec::new();
    let mut seen_folder_placeholders: Vec<String> = Vec::new();
    for bm in bookmarks.iter().rev().take(10) {
        if is_bookmark_folder(&bm.url) {
            if let Some(name) = bookmark_folder_name(&bm.url) {
                let name = name.trim().to_string();
                if !name.is_empty() && !seen_folder_placeholders.contains(&name) {
                    seen_folder_placeholders.push(name.clone());
                    if let Some(pos) = bm_folders.iter().position(|(f, _)| f == &name) {
                        // The placeholder already has a populated folder group; keep it.
                        let _ = pos;
                    } else {
                        bm_folders.push((name, Vec::new()));
                    }
                }
            }
            continue;
        }
        let folder = bm.folder.as_deref().unwrap_or("").trim();
        if folder.is_empty() {
            bm_uncategorized.push(bm);
        } else if let Some(pos) = bm_folders.iter().position(|(f, _)| f == folder) {
            bm_folders[pos].1.push(bm);
        } else {
            bm_folders.push((folder.to_string(), vec![bm]));
        }
    }
    let mut bm_items = String::new();
    for (folder, items) in bm_folders.iter() {
        let escaped_folder = html_escape(folder);
        let links: String = items
            .iter()
            .map(|bm| {
                format!(
                    r#"<li><a href="{}">{}</a></li>"#,
                    html_escape(&bm.url),
                    html_escape(&bm.title)
                )
            })
            .collect();
        let folder_empty_hint = if items.is_empty() {
            " <em>(empty folder)</em>"
        } else {
            ""
        };
        bm_items.push_str(&format!(
            r#"<div class="bookmark-folder-group"><h3>{}{}</h3><ul>{}</ul></div>"#,
            escaped_folder, folder_empty_hint, links
        ));
    }
    for bm in bm_uncategorized.iter() {
        bm_items.push_str(&format!(
            r#"<li><a href="{}">{}</a></li>"#,
            html_escape(&bm.url),
            html_escape(&bm.title)
        ));
    }
    let mut hist_items = String::new();
    for h in history.iter().rev().take(10) {
        hist_items.push_str(&format!(
            r#"<li><a href="{}">{}</a></li>"#,
            html_escape(&h.url),
            html_escape(&h.title)
        ));
    }

    let mut top_sites = Vec::new();
    for h in history.iter() {
        if let Some(pos) = top_sites.iter().position(|(_, u, _)| *u == h.url) {
            top_sites[pos].0 += 1;
        } else {
            top_sites.push((1, h.url.as_str(), h.title.as_str()));
        }
    }
    top_sites.sort_by(|a, b| b.0.cmp(&a.0));
    let top_sites_html: String = top_sites
        .iter()
        .take(6)
        .map(|(count, url, title)| {
            let plural = if *count == 1 { "" } else { "s" };
            format!(
                r#"<a class="top-site" href="{}"><span class="top-site-title">{}</span><span class="top-site-count">{} visit{}</span></a>"#,
                html_escape(url),
                html_escape(title),
                count,
                plural
            )
        })
        .collect();

    let search_engine_escaped = search_url.replace('\\', "\\\\").replace('\'', "\\'");
    let quick_actions: Vec<(&str, &str, &str)> = vec![
        (
            "Bookmarks",
            "about:bookmarks",
            r#"<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M3 2h10v12L8 10l-5 4V2z"/></svg>"#,
        ),
        (
            "History",
            "about:history",
            r#"<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M8 1a7 7 0 1 1 0 14A7 7 0 0 1 8 1zm0 1a6 6 0 1 0 0 12A6 6 0 0 0 8 2zm-.5 2h1v4.5l3 1.8-.5.8-3.5-2.1V4z"/></svg>"#,
        ),
        (
            "Downloads",
            "about:downloads",
            r#"<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M8 2v7.2l2.1-2.1.7.7-3.2 3.2-3.2-3.2.7-.7L7.5 9.2V2h1zM3 12h10v1H3v-1z"/></svg>"#,
        ),
        (
            "Settings",
            "about:settings",
            r#"<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M8 5a3 3 0 1 0 0 6 3 3 0 0 0 0-6zm0 1a2 2 0 1 1 0 4 2 2 0 0 1 0-4zm4.6-2.6l.7.4-.7 1.4.9.6 1.4-.7.4.7-1.4.7.2.9h1.4v.8h-1.4l-.2.9 1.4.7-.4.7-1.4-.7-.9.6.7 1.4-.7.4-.7-1.4-.9.6v1.4h-.8v-1.4l-.9-.6-.7 1.4-.7-.4.7-1.4-.9-.6-1.4.7-.4-.7 1.4-.7-.2-.9H1V8h1.4l.2-.9L1.2 6.4l.4-.7 1.4.7.9-.6-.7-1.4.7-.4.7 1.4.9-.6V2h.8v1.4l.9.6.7-1.4z"/></svg>"#,
        ),
        (
            "Add Bookmark",
            "about:add-bookmark",
            r#"<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M7 2h2v5h5v2H9v5H7V9H2V7h5V2z"/></svg>"#,
        ),
    ];
    let quick_actions_html: String = quick_actions
        .iter()
        .map(|(label, href, icon)| {
            format!(
                r#"<a class="quick-action" href="{}">{}{}</a>"#,
                html_escape(href),
                icon,
                html_escape(label)
            )
        })
        .collect();
    format!(
        r#"<!DOCTYPE html>
<html>
<head><title>New Tab - Incognidium</title>
<style>
{0}
body {{ font-family: system-ui, sans-serif; background: var(--bg); color: var(--fg); margin: 0; }}
.container {{ max-width: 720px; margin: 80px auto; text-align: center; padding: 0 16px; }}
h1 {{ font-weight: 400; }}
.search-box {{ display: flex; justify-content: center; margin: 32px 0; }}
input[type="search"] {{ width: 100%; max-width: 480px; padding: 12px 16px; font-size: 16px; border: 1px solid var(--border); border-radius: 24px; background: var(--container); color: var(--fg); }}
input[type="submit"] {{ margin-left: 8px; padding: 12px 20px; border: none; border-radius: 24px; background: var(--accent); color: #fff; cursor: pointer; }}
.columns {{ display: flex; gap: 32px; text-align: left; justify-content: center; flex-wrap: wrap; }}
.column {{ min-width: 220px; }}
ul {{ list-style: none; padding: 0; }}
li {{ margin: 8px 0; }}
a {{ color: var(--link); text-decoration: none; }}
a:hover {{ text-decoration: underline; }}
a.history-link {{ display: block; }}
.bookmark-folder-group {{ margin-bottom: 16px; }}
.bookmark-folder-group h3 {{ font-size: 13px; font-weight: bold; color: var(--fg); text-transform: uppercase; letter-spacing: 0.5px; margin: 0 0 8px; padding-bottom: 4px; border-bottom: 1px solid var(--border); }}
a.history-link:hover .title {{ text-decoration: underline; }}
.meta {{ color: var(--muted); font-size: 13px; margin-top: -16px; }}
.top-sites {{ display: flex; gap: 12px; flex-wrap: wrap; justify-content: center; margin: 24px 0 40px; }}
.top-site {{ display: flex; flex-direction: column; align-items: center; justify-content: center; width: 96px; height: 72px; padding: 8px; background: var(--container); border: 1px solid var(--border); border-radius: 8px; color: var(--fg); text-decoration: none; }}
.top-site:hover {{ background: var(--border); text-decoration: none; }}
.top-site-title {{ font-size: 14px; font-weight: 500; text-align: center; overflow: hidden; text-overflow: ellipsis; width: 100%; white-space: nowrap; }}
.top-site-count {{ font-size: 11px; color: var(--muted); margin-top: 4px; }}
.quick-actions {{ display: flex; gap: 12px; justify-content: center; margin: 24px 0 8px; flex-wrap: wrap; }}
.quick-action {{ display: inline-flex; align-items: center; padding: 10px 16px; background: var(--container); border: 1px solid var(--border); border-radius: 8px; color: var(--fg); text-decoration: none; font-size: 14px; font-weight: 500; }}
.quick-action:hover {{ background: var(--border); text-decoration: none; }}
.quick-action svg {{ width: 16px; height: 16px; margin-right: 8px; vertical-align: middle; fill: currentColor; }}
.closed-section {{ text-align: left; max-width: 560px; margin: 24px auto 0; }}
.closed-section h2 {{ font-size: 16px; font-weight: 600; margin: 0 0 8px; }}
.closed-list {{ list-style: none; padding: 0; margin: 0; }}
.closed-list li {{ display: flex; align-items: center; justify-content: space-between; gap: 12px; margin: 6px 0; padding: 6px 8px; border-radius: 6px; }}
.closed-list li:hover {{ background: var(--container); }}
.closed-list a {{ color: var(--link); text-decoration: none; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; flex: 1; }}
.closed-list a:hover {{ text-decoration: underline; }}
.closed-list .reopen {{ flex-shrink: 0; font-size: 13px; padding: 2px 8px; border-radius: 4px; background: var(--container); border: 1px solid var(--border); color: var(--fg); }}
</style>
</head>
<body>
<div class="container">
<h1>Incognidium</h1>
<form class="search-box" method="GET" action="about:home/search">
<input type="search" name="q" placeholder="Search or enter address" autofocus />
<input type="submit" value="Search" />
</form>
<p class="meta">Search: {1} · Home: {2}</p>
<div class="quick-actions">
{7}
</div>
<div class="top-sites">
{5}
</div>
<div class="columns">
<div class="column">
<h2>Bookmarks</h2>
<ul>{3}</ul>
</div>
<div class="column">
<h2>History</h2>
<ul>{4}</ul>
</div>
</div>
{8}
</div>
<script>
(function(){{
  var form = document.querySelector('.search-box');
  var input = form && form.querySelector('input[type="search"]');
  if (!form || !input) return;
  form.addEventListener('submit', function(e) {{
    var q = input.value.trim();
    if (!q) return;
    if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(q) || q.indexOf('.') !== -1 || q === 'localhost') {{
      return;
    }}
    e.preventDefault();
    var engine = '{6}';
    var url = engine.indexOf('%s') !== -1 ? engine.replace('%s', encodeURIComponent(q)) : engine + '?q=' + encodeURIComponent(q);
    window.location.href = url;
  }});
}})();
</script>

</body>
</html>"#,
        theme_css,
        search_url,
        home_url,
        if bm_items.is_empty() {
            "<li><em>No bookmarks yet.</em></li>".to_string()
        } else {
            bm_items
        },
        if hist_items.is_empty() {
            "<li><em>No history yet.</em></li>".to_string()
        } else {
            hist_items
        },
        top_sites_html,
        search_engine_escaped,
        quick_actions_html,
        if closed_tabs.is_empty() {
            String::new()
        } else {
            let items: String = closed_tabs
                .iter()
                .rev()
                .take(5)
                .map(|url| {
                    let display = if url.len() > 60 {
                        &url[..60]
                    } else {
                        url.as_str()
                    };
                    format!(
                        r#"<li><a href="{}">{}</a><a class="reopen" href="{}">Reopen</a></li>"#,
                        html_escape(url),
                        html_escape(display),
                        html_escape(url)
                    )
                })
                .collect();
            format!(
                r#"<div class="closed-section"><h2>Recently closed</h2><ul class="closed-list">{}</ul></div>"#,
                items
            )
        },
    )
}

pub fn build_about_page(theme: &Theme) -> String {
    let theme_css = theme.css_variables();
    format!(
        r#"<!DOCTYPE html>
<html><head><title>About Incognidium</title>
<style>
{theme_css}
body {{ font-family:system-ui,sans-serif; max-width:720px; margin:40px auto; padding:0 16px; background: var(--bg); color: var(--fg); }}
a {{ color: var(--link); }}
</style>
</head>
<body>
<h1>Incognidium</h1>
<p>A lightweight web browser built from scratch in Rust.</p>
<p><a href="about:settings">Open Settings</a></p>
</body></html>"#,
        theme_css = theme_css,
    )
}

pub fn build_settings_page(settings: &Settings, theme: &Theme, banner: Option<&str>) -> String {
    let search = html_escape(&settings.search_engine_url);
    #[derive(Debug, PartialEq)]
    struct SearchPreset {
        value: &'static str,
        label: &'static str,
        template: &'static str,
    }
    let search_presets = [
        SearchPreset {
            value: "duckduckgo",
            label: "DuckDuckGo",
            template: "https://duckduckgo.com/?q=%s",
        },
        SearchPreset {
            value: "google",
            label: "Google",
            template: "https://www.google.com/search?q=%s",
        },
        SearchPreset {
            value: "bing",
            label: "Bing",
            template: "https://www.bing.com/search?q=%s",
        },
    ];
    let selected_preset_value = search_presets
        .iter()
        .find(|p| settings.search_engine_url == p.template)
        .map(|p| p.value)
        .unwrap_or("custom");
    let preset_options: String = search_presets
        .iter()
        .map(|p| {
            let selected = if selected_preset_value == p.value {
                " selected"
            } else {
                ""
            };
            format!(
                r#"<option value="{}"{}>{}</option>"#,
                p.value, selected, p.label
            )
        })
        .collect();
    let custom_selected = if selected_preset_value == "custom" {
        " selected"
    } else {
        ""
    };
    let search_url_hidden_class = if selected_preset_value == "custom" {
        ""
    } else {
        " search-url-hidden"
    };

    let home = html_escape(&settings.homepage);
    let theme_css = theme.css_variables();
    let light_opt = theme_option(settings.theme, ThemeName::Light, "Light");
    let dark_opt = theme_option(settings.theme, ThemeName::Dark, "Dark");
    let system_opt = theme_option(settings.theme, ThemeName::System, "System");
    let new_tab_opt = startup_option(
        settings.startup_behavior,
        StartupBehavior::NewTabPage,
        "New Tab Page",
    );
    let homepage_opt = startup_option(
        settings.startup_behavior,
        StartupBehavior::Homepage,
        "Homepage",
    );
    let restore_opt = startup_option(
        settings.startup_behavior,
        StartupBehavior::RestoreSession,
        "Restore Session",
    );
    let saved_banner = banner
        .map(|msg| format!(r#"<p class="saved">{}</p>"#, html_escape(msg)))
        .unwrap_or_default();
    let hints_checkbox = checkbox_setting(
        "show_toolbar_hints",
        "Show toolbar hints",
        settings.show_toolbar_hints,
        "Show a short description in the status bar when hovering toolbar buttons.",
    );
    let bookmarks_bar_checkbox = checkbox_setting(
        "show_bookmarks_bar",
        "Show bookmarks bar",
        settings.show_bookmarks_bar,
        "Display the bookmarks bar below the toolbar for quick access.",
    );
    let status_bar_checkbox = checkbox_setting(
        "show_status_bar",
        "Show status bar",
        settings.show_status_bar,
        "Display the status bar at the bottom of the window.",
    );
    let default_zoom = settings.default_zoom;
    let default_zoom_opt = [0.5f32, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0]
        .iter()
        .map(|z| {
            let pct = (*z * 100.0) as i32;
            let selected = if (z - default_zoom).abs() < 0.001 {
                " selected"
            } else {
                ""
            };
            format!(r#"<option value="{}"{}>{}%</option>"#, z, selected, pct)
        })
        .collect::<String>();
    let downloads = html_escape(settings.downloads_dir.as_deref().unwrap_or(""));
    let default_accent = format!(
        "#{:02x}{:02x}{:02x}",
        theme.accent.0, theme.accent.1, theme.accent.2
    );
    let accent_color = settings.accent_color.as_deref().unwrap_or(&default_accent);
    let accent_color_escaped = html_escape(accent_color);
    format!(
        r#"<!DOCTYPE html>
<html>
<head><title>Settings - Incognidium</title>
<style>
{theme_css}
body {{ font-size: 16px; color: var(--fg); background: var(--bg); }}
.container {{ max-width: 720px; margin: 40px auto; padding: 24px; background: var(--container); border: 1px solid var(--border); border-radius: 8px; }}
h1 {{ font-size: 28px; color: var(--fg); display: inline-block; }}
.form-row {{ margin-bottom: 16px; }}
.checkbox-row .checkbox-label {{ display: flex; align-items: center; cursor: pointer; }}
.checkbox-input {{ width: 18px; height: 18px; margin-right: 10px; accent-color: var(--accent); }}
.checkbox-text {{ font-weight: bold; color: var(--fg); }}
label {{ display: block; font-weight: bold; margin-bottom: 6px; color: var(--fg); }}
input[type="text"], select {{ width: 100%; box-sizing: border-box; padding: 8px; font-size: 14px; border: 1px solid var(--border); border-radius: 4px; background: var(--bg); color: var(--fg); }}
.search-url-hidden {{ display: none; }}
button {{ padding: 8px 16px; font-size: 14px; background: var(--accent); color: #fff; border: none; border-radius: 4px; cursor: pointer; }}
.note {{ color: var(--muted); font-size: 13px; margin-top: 8px; }}
.saved {{ background: var(--accent); color: #fff; padding: 10px 14px; border-radius: 4px; margin-bottom: 16px; }}
.reset-settings {{ margin-left: 12px; padding: 8px 16px; font-size: 14px; background: transparent; color: var(--muted); border: 1px solid var(--border); border-radius: 4px; cursor: pointer; }}
.reset-settings:hover {{ color: var(--fg); border-color: var(--fg); }}
.settings-shortcuts-link {{ margin-left: 12px; font-size: 14px; color: var(--link); text-decoration: none; }}
.settings-shortcuts-link:hover {{ text-decoration: underline; }}
.secondary-button {{ display: inline-block; padding: 8px 16px; font-size: 14px; color: var(--fg); background: var(--container); border: 1px solid var(--border); border-radius: 4px; text-decoration: none; margin-right: 8px; }}
.secondary-button:hover {{ background: var(--border); }}
.import-export {{ margin-top: 24px; }}
.theme-preview {{ margin: 20px 0; }}
.theme-preview h3 {{ font-size: 14px; margin: 0 0 10px; color: var(--fg); }}
.preview-card {{ border: 1px solid var(--border); border-radius: 8px; overflow: hidden; background: var(--container); }}
.preview-toolbar {{ display: flex; align-items: center; gap: 8px; padding: 10px 12px; background: var(--toolbar-bg, var(--border)); border-bottom: 1px solid var(--border); }}
.preview-dot {{ width: 10px; height: 10px; border-radius: 50%; background: var(--accent); }}
.preview-line {{ height: 8px; background: var(--border); border-radius: 4px; margin: 6px 0; width: 100%; }}
.preview-body {{ padding: 14px; }}
.preview-heading {{ height: 16px; width: 45%; background: var(--fg); border-radius: 4px; margin-bottom: 12px; opacity: 0.85; }}
.preview-button {{ display: inline-block; margin-top: 12px; padding: 6px 12px; background: var(--accent); color: #fff; border-radius: 4px; font-size: 12px; }}
.preset-colors {{ display: flex; gap: 8px; margin-top: 10px; flex-wrap: wrap; }}
.preset {{ width: 24px; height: 24px; border-radius: 50%; border: 2px solid var(--border); background: var(--preset-bg); cursor: pointer; }}
.preset:hover {{ border-color: var(--fg); transform: scale(1.1); }}
.preset:focus {{ outline: 2px solid var(--accent); outline-offset: 2px; }}
.settings-search {{ width: 100%; box-sizing: border-box; padding: 8px 12px; margin: 12px 0 16px; font-size: 14px; border: 1px solid var(--border); border-radius: 4px; background: var(--bg); color: var(--fg); }}
.settings-search::placeholder {{ color: var(--muted); }}
.search-wrap {{ display: flex; gap: 8px; align-items: center; margin: 12px 0 16px; }}
.search-wrap .settings-search {{ flex: 1; margin: 0; }}
.search-clear {{ flex: none; padding: 4px 10px; font-size: 16px; line-height: 1; border: 1px solid var(--border); border-radius: 4px; background: var(--container); color: var(--fg); cursor: pointer; }}
.search-clear:hover {{ background: var(--border); }}
.no-results {{ display: none; color: var(--muted); font-size: 14px; padding: 12px 0; }}
</style>
</head>
<body>
<div class="container">
<h1>Settings</h1>
{saved_banner}
<div class="search-wrap"><input class="settings-search" type="search" placeholder="Search settings" aria-label="Search settings" autocomplete="off" /><button type="button" class="search-clear" aria-label="Clear filter">&times;</button></div>
<p class="no-results" id="settings-no-results">No settings match your search.</p>
<form method="GET" action="about:settings/set">
<div class="form-row">
<label for="search_engine_preset">Search engine preset</label>
<select id="search_engine_preset" name="search_engine_preset">
{preset_options}
<option value="custom"{custom_selected}>Custom</option>
</select>
</div>
<div class="form-row">
<label for="search_engine_url">Search engine URL</label>
<input type="text" id="search_engine_url" name="search_engine_url" value="{search}" class="search-url-input{search_url_hidden_class}">
<p class="note">Use %s as a placeholder for the query text.</p>
</div>
<div class="form-row">
<label for="homepage">Homepage</label>
<input type="text" id="homepage" name="homepage" value="{home}">
<p class="note">URL to load on startup. Use about:home for the built-in start page.</p>
</div>
<div class="form-row">
<label for="theme">Theme</label>
<select id="theme" name="theme">
{light_opt}
{dark_opt}
{system_opt}
</select>
<p class="note">Choose the browser chrome and built-in page appearance.</p>
</div>
<div class="form-row">
<label for="startup_behavior">Startup page</label>
<select id="startup_behavior" name="startup_behavior">
{new_tab_opt}
{homepage_opt}
{restore_opt}
</select>
<p class="note">Choose what page to show when the browser starts.</p>
</div>
<div class="form-row">
<label for="downloads_dir">Downloads folder</label>
<input type="text" id="downloads_dir" name="downloads_dir" value="{downloads}">
<p class="note">Leave blank to use the default Downloads folder.</p>
</div>
{hints_checkbox}
{bookmarks_bar_checkbox}
{status_bar_checkbox}
<div class="form-row">
<label for="default_zoom">Default zoom</label>
<select id="default_zoom" name="default_zoom">
{default_zoom_opt}
</select>
<p class="note">Default page zoom level used when the browser starts.</p>
</div>
<div class="form-row">
<label for="accent_color">Accent color</label>
<input type="color" id="accent_color" name="accent_color" value="{accent_color}">
<p class="note">Override the default theme accent color.</p>
<div class="preset-colors">
  <button type='button' class='preset' data-color='#0d6efd' aria-label='Blue'></button>
  <button type='button' class='preset' data-color='#198754' aria-label='Green'></button>
  <button type='button' class='preset' data-color='#dc3545' aria-label='Red'></button>
  <button type='button' class='preset' data-color='#fd7e14' aria-label='Orange'></button>
  <button type='button' class='preset' data-color='#6f42c1' aria-label='Purple'></button>
  <button type='button' class='preset' data-color='#d63384' aria-label='Pink'></button>
</div>
</div>
<div class="theme-preview">
      <h3>Preview</h3>
      <div class="preview-card">
        <div class="preview-toolbar">
          <div class="preview-dot"></div>
          <div class="preview-line" style="width:60%"></div>
        </div>
        <div class="preview-body">
          <div class="preview-heading"></div>
          <div class="preview-line"></div>
          <div class="preview-line" style="width:80%"></div>
          <div class="preview-button">Button</div>
        </div>
      </div>
    </div>
    <button type="submit">Save settings</button>
    <button type="button" class="reset-settings" id="reset-settings">Reset to defaults</button>
    <a class="settings-shortcuts-link" href="about:shortcuts">Keyboard shortcuts</a>
    <div class="form-row import-export">
      <label>Backup and restore</label>
      <a class="secondary-button" href="about:settings?export=1">Export settings</a>
      <a class="secondary-button" href="about:settings?import=1">Import settings</a>
      <p class="note">Export copies the current settings JSON to the clipboard; Import reads settings JSON from the clipboard and applies it.</p>
    </div>
</form>
</div>
<script>
(function(){{
  var input = document.querySelector('.settings-search');
  if (!input) return;
  var rows = document.querySelectorAll('.form-row');
  function filterRows() {{
    var query = input.value.toLowerCase();
    var anyVisible = false;
    rows.forEach(function(row) {{
      var visible = row.textContent.toLowerCase().indexOf(query) !== -1;
      row.style.display = visible ? '' : 'none';
      if (visible) anyVisible = true;
    }});
    var noResults = document.getElementById('settings-no-results');
    if (noResults) noResults.style.display = (query && !anyVisible) ? 'block' : 'none';
  }}
  input.addEventListener('input', filterRows);
  var clearBtn = document.querySelector('.search-clear');
  if (clearBtn) clearBtn.addEventListener('click', function() {{ input.value = ''; filterRows(); input.focus(); }});
}})();
</script>
<script>
(function(){{
  var picker = document.getElementById('accent_color');
  var preview = document.querySelector('.theme-preview');
  if (!picker || !preview) return;
  function updatePreview() {{
    preview.style.setProperty('--accent', picker.value);
  }}
  picker.addEventListener('input', updatePreview);
  updatePreview();
  document.querySelectorAll('.preset-colors .preset').forEach(function(btn) {{
    btn.style.setProperty('--preset-bg', btn.getAttribute('data-color'));
    btn.addEventListener('click', function() {{
      picker.value = btn.getAttribute('data-color');
      updatePreview();
    }});
  }});
  var resetBtn = document.getElementById('reset-settings');
  if (resetBtn) {{
    resetBtn.addEventListener('click', function() {{
      if (confirm('Reset all settings to their defaults?')) {{
        window.location.href = 'about:settings/reset';
      }}
    }});
  }}
}})();
</script>
<script>
(function(){{
  var preset = document.getElementById('search_engine_preset');
  var urlInput = document.getElementById('search_engine_url');
  if (!preset || !urlInput) return;
  var templates = {{
    duckduckgo: "https://duckduckgo.com/?q=%s",
    google: "https://www.google.com/search?q=%s",
    bing: "https://www.bing.com/search?q=%s"
  }};
  function update(){{
    var val = preset.value;
    if (val !== 'custom'){{
      urlInput.value = templates[val];
      urlInput.classList.add('search-url-hidden');
    }} else {{
      urlInput.classList.remove('search-url-hidden');
    }}
  }}
  preset.addEventListener('change', update);
  update();
}})();
</script>
</body>
</html>"#,
        theme_css = theme_css,
        light_opt = light_opt,
        dark_opt = dark_opt,
        system_opt = system_opt,
        saved_banner = saved_banner,
        hints_checkbox = hints_checkbox,
        bookmarks_bar_checkbox = bookmarks_bar_checkbox,
        status_bar_checkbox = status_bar_checkbox,
        downloads = downloads,
        accent_color = accent_color_escaped,
        new_tab_opt = new_tab_opt,
        homepage_opt = homepage_opt,
        restore_opt = restore_opt,
    )
}

pub fn build_bookmarks_page(
    bookmarks: &[Bookmark],
    theme: &Theme,
    edit_url: Option<&str>,
    banner: Option<&str>,
    folder: Option<&str>,
) -> String {
    let theme_css = theme.css_variables();
    let edit_url_str = edit_url.unwrap_or("");
    let rows: String = bookmarks
        .iter()
        .rev()
        .map(|b| {
            let url = html_escape(&b.url);
            let title = html_escape(&b.title);
            if is_bookmark_folder(&b.url) {
                let name = bookmark_folder_name(&b.url).unwrap_or_default();
                let escaped_name = html_escape(&name);
                let delete_url = format!("about:bookmarks?delete={}", urlencoding::encode(&b.url));
                let edit_url_param = format!("about:bookmarks?edit={}", urlencoding::encode(&b.url));
                if edit_url_str == b.url {
                    return format!(
                        r#"<li class="bookmark editing folder-row">
<form method="GET" action="about:bookmarks">
<input type="hidden" name="save_folder" value="1" />
<input type="hidden" name="old_folder" value="{escaped_name}" />
<div class="form-row"><label for="edit-folder-title">Folder name</label><input type="text" id="edit-folder-title" name="new_folder_title" value="{escaped_name}" autofocus /></div>
<div class="form-actions"><button type="submit" class="btn btn-primary">Save</button><a class="btn" href="about:bookmarks">Cancel</a></div>
</form>
</li>"#,
                    );
                }
                return format!(
                    r#"<li class="bookmark folder-row" data-folder="{escaped_name}"><span class="folder-icon">&#128193;</span> <span class="folder-title">{title}</span><span class="url">Folder — <a class="edit" href="{edit_url_param}">edit</a> · <a class="delete" href="{delete_url}" onclick="return confirm('Delete this folder? Bookmarks inside will become uncategorized.')">delete</a></span></li>"#,
                );
            }
            let folder = b.folder.as_deref().unwrap_or("").trim();
            let escaped_folder = html_escape(folder);
            let folder_label = if folder.is_empty() {
                String::new()
            } else {
                format!(r#"<span class="folder">{}</span> · "#, escaped_folder)
            };
            let delete_url = format!("about:bookmarks?delete={}", urlencoding::encode(&b.url));
            let edit_url_param = format!("about:bookmarks?edit={}", urlencoding::encode(&b.url));
            if edit_url_str == b.url {
                let escaped_old_url = html_escape(&b.url);
                let escaped_title = html_escape(&b.title);
                return format!(
                    r#"<li class="bookmark editing">
<form method="GET" action="about:bookmarks">
<input type="hidden" name="save" value="1" />
<input type="hidden" name="old_url" value="{escaped_old_url}" />
<div class="form-row"><label for="edit-title">Title</label><input type="text" id="edit-title" name="new_title" value="{escaped_title}" autofocus /></div>
<div class="form-row"><label for="edit-url">Address</label><input type="text" id="edit-url" name="new_url" value="{escaped_old_url}" /></div>
<div class="form-row"><label for="edit-folder">Folder</label><input type="text" id="edit-folder" class="folder-input" list="folder-list" name="new_folder" value="{escaped_folder}" placeholder="e.g. Work" /></div>
<div class="form-actions"><button type="submit" class="btn btn-primary">Save</button><a class="btn" href="about:bookmarks">Cancel</a></div>
</form>
</li>"#,
                    escaped_folder = escaped_folder,
                );
            }
            format!(
                r#"<li class="bookmark" data-folder="{escaped_folder}"><a href="{url}">{title}</a><span class="url">{folder_label}{url} — <a class="edit" href="{edit_url_param}">edit</a> · <a class="delete" href="{delete_url}" onclick="return confirm('Are you sure you want to delete this bookmark?')">delete</a></span></li>"#,
            )
        })
        .collect();
    let folder_datalist = {
        let mut folders: Vec<String> = Vec::new();
        for b in bookmarks.iter().rev() {
            if is_bookmark_folder(&b.url) {
                if let Some(name) = bookmark_folder_name(&b.url) {
                    let trimmed = name.trim();
                    if !trimmed.is_empty() && !folders.iter().any(|f| f == trimmed) {
                        folders.push(trimmed.to_string());
                    }
                }
            } else if let Some(ref f) = b.folder {
                let trimmed = f.trim();
                if !trimmed.is_empty() && !folders.iter().any(|x| x == trimmed) {
                    folders.push(trimmed.to_string());
                }
            }
        }
        if folders.is_empty() {
            String::new()
        } else {
            let options = folders
                .iter()
                .map(|f| format!(r#"<option value="{}">"#, html_escape(f)))
                .collect::<String>();
            format!(r#"<datalist id="folder-list">{}</datalist>"#, options)
        }
    };
    let folder_filter = {
        let mut folders: Vec<String> = Vec::new();
        for b in bookmarks.iter().rev() {
            if is_bookmark_folder(&b.url) {
                if let Some(name) = bookmark_folder_name(&b.url) {
                    let trimmed = name.trim();
                    if !trimmed.is_empty() && !folders.iter().any(|f| f == trimmed) {
                        folders.push(trimmed.to_string());
                    }
                }
            } else if let Some(ref f) = b.folder {
                let trimmed = f.trim();
                if !trimmed.is_empty() && !folders.iter().any(|x| x == trimmed) {
                    folders.push(trimmed.to_string());
                }
            }
        }
        if folders.is_empty() {
            String::new()
        } else {
            let options = folders
                .iter()
                .map(|f| {
                    let selected = folder == Some(f.as_str());
                    format!(
                        r#"<option value="{}"{}>{}</option>"#,
                        html_escape(f),
                        if selected { " selected" } else { "" },
                        html_escape(f)
                    )
                })
                .collect::<String>();
            format!(
                r#"<select class="bookmark-folder-filter" aria-label="Filter by folder"><option value="">All folders</option>{}</select>"#,
                options,
            )
        }
    };
    let count = bookmarks.len();
    let saved_banner = banner
        .map(|msg| format!(r#"<p class="saved">{}</p>"#, html_escape(msg)))
        .unwrap_or_default();
    format!(
        r#"<!DOCTYPE html>
<html>
<head><title>Bookmarks - Incognidium</title>
<style>
{theme_css}
body {{ font-size: 16px; color: var(--fg); background: var(--bg); }}
.container {{ max-width: 720px; margin: 40px auto; padding: 24px; background: var(--container); border: 1px solid var(--border); border-radius: 8px; }}
h1 {{ font-size: 28px; color: var(--fg); display: inline-block; }}
.bookmark-search {{ width: 100%; box-sizing: border-box; padding: 8px 12px; margin: 12px 0 16px; font-size: 14px; border: 1px solid var(--border); border-radius: 4px; background: var(--bg); color: var(--fg); }}
.bookmark-search::placeholder {{ color: var(--muted); }}
.search-wrap {{ display: flex; gap: 8px; align-items: center; margin: 12px 0 16px; }}
.search-wrap .bookmark-search {{ flex: 1; margin: 0; }}
.search-clear {{ flex: none; padding: 4px 10px; font-size: 16px; line-height: 1; border: 1px solid var(--border); border-radius: 4px; background: var(--container); color: var(--fg); cursor: pointer; }}
.search-clear:hover {{ background: var(--border); }}
.bookmark-actions-secondary {{ display: flex; gap: 10px; margin: 0 0 16px; flex-wrap: wrap; }}
.bookmark-actions-secondary .btn {{ display: inline-block; padding: 6px 12px; font-size: 13px; border-radius: 4px; text-decoration: none; border: 1px solid var(--border); background: var(--container); color: var(--fg); cursor: pointer; }}
.bookmark-actions-secondary .btn:hover {{ background: var(--border); }}
.bookmark-folder-filter {{ width: 100%; box-sizing: border-box; padding: 8px 12px; margin: 0 0 12px; font-size: 14px; border: 1px solid var(--border); border-radius: 4px; background: var(--bg); color: var(--fg); }}
ul {{ list-style: none; padding: 0; }}
li.bookmark {{ margin-bottom: 14px; border-bottom: 1px solid var(--border); padding-bottom: 10px; }}
li.bookmark.editing {{ background: var(--bg); border: 1px solid var(--border); border-radius: 6px; padding: 12px; }}
li.bookmark.folder-row {{ display: flex; align-items: center; flex-wrap: wrap; }}
li.bookmark.folder-row .folder-icon {{ font-size: 18px; margin-right: 8px; }}
li.bookmark.folder-row .folder-title {{ font-weight: 500; }}
a {{ font-size: 16px; color: var(--link); text-decoration: none; }}
a:hover {{ text-decoration: underline; }}
a.history-link {{ display: block; }}
a.history-link:hover .title {{ text-decoration: underline; }}
.url {{ display: block; font-size: 12px; color: var(--muted); margin-top: 2px; }}
.edit, .delete {{ font-size: 12px; color: var(--muted); }}
.folder {{ display: inline-block; padding: 1px 6px; background: var(--border); border-radius: 4px; font-size: 11px; color: var(--fg); }}
.clear-all {{ font-size: 12px; color: var(--muted); margin-left: 12px; }}
.empty {{ color: var(--muted); font-style: italic; }}
.history-no-results {{ display: none; color: var(--muted); font-size: 14px; padding: 12px 0; }}
.bookmark-no-results {{ display: none; color: var(--muted); font-size: 14px; padding: 12px 0; }}
.bookmark-actions {{ display: flex; justify-content: space-between; align-items: center; margin-bottom: 8px; }}
.saved {{ background: var(--accent); color: #fff; padding: 10px 14px; border-radius: 4px; margin-bottom: 16px; }}
.form-row {{ margin-bottom: 10px; }}
.form-row label {{ display: block; font-size: 12px; font-weight: bold; margin-bottom: 4px; color: var(--fg); }}
.form-row input {{ width: 100%; box-sizing: border-box; padding: 8px; font-size: 14px; border: 1px solid var(--border); border-radius: 4px; background: var(--container); color: var(--fg); }}
.form-actions {{ display: flex; gap: 8px; margin-top: 12px; }}
.btn {{ display: inline-block; padding: 6px 12px; font-size: 13px; border-radius: 4px; text-decoration: none; border: 1px solid var(--border); background: var(--container); color: var(--fg); cursor: pointer; }}
.btn:hover {{ background: var(--border); }}
.btn-primary {{ background: var(--accent); border-color: var(--accent); color: #fff; }}
.btn-primary:hover {{ filter: brightness(1.1); background: var(--accent); }}
</style>
</head>
<body>
<div class="container">
<div class="bookmark-actions">
<h1>Bookmarks ({count})</h1>
<a class="clear-all" href="about:bookmarks?clear=1" onclick="return confirm('Are you sure you want to clear all bookmarks?')">Clear all bookmarks</a>
</div>
{folder_filter}
{saved_banner}
<div class="search-wrap"><input class="bookmark-search" type="search" placeholder="Filter bookmarks" aria-label="Filter bookmarks" autocomplete="off" /><button type="button" class="search-clear" aria-label="Clear filter">&times;</button></div>
<div class="bookmark-actions-secondary">
  <a class="btn" href="about:bookmarks?new_folder=1">New folder</a>
  <a class="btn" href="about:bookmarks?export=1">Export bookmarks</a>
  <button type="button" class="btn" id="bookmark-import-btn">Import bookmarks</button>
  <input type="file" id="bookmark-import-file" accept=".json" style="display:none" />
</div>
<p class="bookmark-no-results" id="bookmark-no-results">No bookmarks match your filter.</p>
{list}
</div>
<script>
(function(){{
  var input = document.querySelector('.bookmark-search');
  var select = document.querySelector('.bookmark-folder-filter');
  if (!input) return;
  var list = document.querySelector('ul');
  var items = list ? Array.prototype.slice.call(list.querySelectorAll('li.bookmark:not(.editing)')) : [];
  function filter() {{
    var query = input.value.toLowerCase();
    var folder = select ? select.value : '';
    var anyVisible = false;
    items.forEach(function(item) {{
      var matchesText = item.textContent.toLowerCase().indexOf(query) !== -1;
      var matchesFolder = !folder || item.getAttribute('data-folder') === folder;
      var visible = matchesText && matchesFolder;
      item.style.display = visible ? '' : 'none';
      if (visible) anyVisible = true;
    }});
    var noResults = document.getElementById('bookmark-no-results');
    if (noResults) noResults.style.display = (query || folder) && !anyVisible ? 'block' : 'none';
  }}
  input.addEventListener('input', filter);
  var clearBtn = document.querySelector('.search-clear');
  if (clearBtn) clearBtn.addEventListener('click', function() {{ input.value = ''; filter(); input.focus(); }});
  if (select) select.addEventListener('change', filter);
  if (select && select.value) filter();
}})();
</script>
<script>
(function(){{
  var btn = document.getElementById('bookmark-import-btn');
  var input = document.getElementById('bookmark-import-file');
  if (!btn || !input) return;
  btn.addEventListener('click', function() {{ input.click(); }});
  input.addEventListener('change', function() {{
    var file = input.files[0];
    if (!file) return;
    var reader = new FileReader();
    reader.onload = function() {{
      var text = reader.result;
      var url = 'about:bookmarks?import=1&data=' + encodeURIComponent(text);
      window.location.href = url;
    }};
    reader.readAsText(file);
  }});
}})();
</script>{folder_datalist}</body></html>"#,
        theme_css = theme_css,
        count = count,
        folder_filter = folder_filter,
        folder_datalist = folder_datalist,
        list = if rows.is_empty() {
            r#"<p class="empty">No bookmarks yet. Open the menu and choose Add Bookmark, or create a folder above.</p>"#
                .to_string()
        } else {
            format!("<ul>{}</ul>", rows)
        }
    )
}

pub fn build_history_page(history: &[HistoryEntry], theme: &Theme) -> String {
    let theme_css = theme.css_variables();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let now_days = (now / 86400) as i64;
    let mut rows = String::new();
    let mut current_section: Option<&'static str> = None;
    for (idx, e) in history.iter().rev().enumerate() {
        let then_days = (e.visited_at / 86400) as i64;
        let section = history_section_label(now_days, then_days);
        if current_section != Some(section) {
            rows.push_str(&format!(r#"<li class="history-section">{}</li>"#, section));
            current_section = Some(section);
        }
        let url = html_escape(&e.url);
        let title = html_escape(&e.title);
        let when = format_history_timestamp(now, e.visited_at);
        rows.push_str(&format!(
            r#"<li class="history" data-timestamp="{visited_at}"><a class="history-link" href="{url}"><span class="title">{title}</span><span class="meta">{when} — {url}</span></a><a class="delete" href="about:history?delete={idx}" onclick="return confirm('Are you sure you want to delete this history item?')">delete</a></li>"#,
            visited_at = e.visited_at,
        ));
    }
    let count = history.len();
    format!(
        r#"<!DOCTYPE html>
<html>
<head><title>History - Incognidium</title>
<style>
{theme_css}
body {{ font-size: 16px; color: var(--fg); background: var(--bg); }}
.container {{ max-width: 720px; margin: 40px auto; padding: 24px; background: var(--container); border: 1px solid var(--border); border-radius: 8px; }}
h1 {{ font-size: 28px; color: var(--fg); display: inline-block; }}
ul {{ list-style: none; padding: 0; }}
li.history,
.history-section {{ margin-bottom: 14px; border-bottom: 1px solid var(--border); padding-bottom: 10px; }}
a {{ font-size: 16px; color: var(--link); text-decoration: none; }}
a:hover {{ text-decoration: underline; }}
a.history-link {{ display: block; }}
a.history-link:hover .title {{ text-decoration: underline; }}
.meta {{ display: block; font-size: 12px; color: var(--muted); margin-top: 2px; }}
.empty {{ color: var(--muted); font-style: italic; }}
.history-search {{ width: 100%; box-sizing: border-box; padding: 8px 12px; margin: 12px 0 16px; font-size: 14px; border: 1px solid var(--border); border-radius: 4px; background: var(--bg); color: var(--fg); }}
.history-search::placeholder {{ color: var(--muted); }}
.search-wrap {{ display: flex; gap: 8px; align-items: center; margin: 12px 0 16px; }}
.search-wrap .history-search {{ flex: 1; margin: 0; }}
.search-clear {{ flex: none; padding: 4px 10px; font-size: 16px; line-height: 1; border: 1px solid var(--border); border-radius: 4px; background: var(--container); color: var(--fg); cursor: pointer; }}
.search-clear:hover {{ background: var(--border); }}
.clear-all {{ font-size: 12px; color: var(--muted); margin-left: 12px; }}
.delete {{ font-size: 12px; color: var(--muted); margin-left: 8px; }}
.history-actions {{ display: flex; justify-content: space-between; align-items: center; margin-bottom: 8px; }}
.history-date-filter {{ display: flex; gap: 8px; margin: 0 0 16px; flex-wrap: wrap; }}
.date-filter {{ padding: 6px 12px; font-size: 13px; border: 1px solid var(--border); border-radius: 4px; background: var(--container); color: var(--fg); cursor: pointer; }}
.date-filter:hover {{ background: var(--border); }}
.date-filter.active {{ background: var(--accent); border-color: var(--accent); color: #fff; }}
</style>
</head>
<body>
<div class="container">
<div class="history-actions">
<h1>History ({count})</h1>
<a class="clear-all" href="about:history?clear=1" onclick="return confirm('Are you sure you want to clear all history?')">Clear all history</a>
</div>
<div class="search-wrap"><input class="history-search" type="search" placeholder="Filter history" aria-label="Filter history" autocomplete="off" /><button type="button" class="search-clear" aria-label="Clear filter">&times;</button></div>

<div class="history-date-filter" role="group" aria-label="Filter by date"><button type="button" class="date-filter active" data-days="all">All</button> <button type="button" class="date-filter" data-days="1">Today</button> <button type="button" class="date-filter" data-days="2">Yesterday</button> <button type="button" class="date-filter" data-days="7">7 days</button> <button type="button" class="date-filter" data-days="30">30 days</button></div>
<p class="history-no-results" id="history-no-results">No history matches your filter.</p>
{list}
</div>
<script>
(function(){{
  var input = document.querySelector('.history-search');
  if (!input) return;
  var list = document.querySelector('ul');
  var items = list ? Array.prototype.slice.call(list.querySelectorAll('li.history')) : [];
  var sections = list ? Array.prototype.slice.call(list.querySelectorAll('li.history-section')) : [];
  var now = Math.floor(Date.now() / 1000);
var day = 24 * 60 * 60;
var activeDays = 'all';
function itemMatches(item, query){{
  var textMatch = item.textContent.toLowerCase().indexOf(query) !== -1;
  if (!textMatch) return false;
  if (activeDays === 'all') return true;
  var ts = parseInt(item.getAttribute('data-timestamp'), 10) || 0;
  var cutoff = now - (parseInt(activeDays, 10) * day);
  return ts >= cutoff;
}}
function update(){{
  var query = input.value.toLowerCase();
  var anyVisible = false;
  items.forEach(function(item) {{
    var visible = itemMatches(item, query);
    item.style.display = visible ? '' : 'none';
    if (visible) anyVisible = true;
  }});
  sections.forEach(function(section){{
    var visible = false;
    var next = section.nextElementSibling;
    while (next && !next.classList.contains('history-section')){{
      if (next.style.display !== 'none' && next.classList.contains('history')) {{ visible = true; break; }}
      next = next.nextElementSibling;
    }}
    section.style.display = visible ? '' : 'none';
  }});
  var noResults = document.getElementById('history-no-results');
  if (noResults) noResults.style.display = (query && !anyVisible) ? 'block' : 'none';
}}
input.addEventListener('input', update);
  var clearBtn = document.querySelector('.search-clear');
  if (clearBtn) clearBtn.addEventListener('click', function() {{ input.value = ''; update(); input.focus(); }});
document.querySelectorAll('.history-date-filter .date-filter').forEach(function(btn){{
  btn.addEventListener('click', function(){{
    document.querySelectorAll('.history-date-filter .date-filter').forEach(function(b) {{ b.classList.remove('active'); }});
    btn.classList.add('active');
    activeDays = btn.getAttribute('data-days');
    update();
  }});
}});
}})();
</script></body></html>"#,
        theme_css = theme_css,
        count = count,
        list = if rows.is_empty() {
            r#"<p class="empty">No history yet. Start browsing to populate your history.</p>"#
                .to_string()
        } else {
            format!("<ul>{}</ul>", rows)
        }
    )
}

pub fn build_source_page(source: &str) -> String {
    let escaped = html_escape(source);
    format!(
        r#"<!DOCTYPE html>
<html>
<head><title>Page Source - Incognidium</title>
<style>
body {{ font-size: 13px; color: #222; background: #fff; margin: 0; padding: 16px; font-family: monospace; }}
pre {{ white-space: pre-wrap; word-break: break-all; margin: 0; }}
</style>
</head><body><pre>{escaped}</pre></body></html>"#
    )
}

pub fn build_shortcuts_page(theme: &Theme) -> String {
    let theme_css = theme.css_variables();
    let rgb_vars = rgb_vars_from_theme(theme);
    format!(
        r#"<!DOCTYPE html>
<html>
<head><title>Keyboard Shortcuts - Incognidium</title>
<style>
{theme_css}{rgb_vars}
body {{ font-family: system-ui, sans-serif; font-size: 16px; color: var(--fg); background: var(--bg); margin: 0; padding: 0; }}
.container {{ max-width: 720px; margin: 40px auto; padding: 24px; background: var(--container); border: 1px solid var(--border); border-radius: 8px; }}
h1 {{ font-size: 28px; font-weight: 500; margin-bottom: 8px; color: var(--fg); }}
.intro {{ color: var(--muted); margin-bottom: 24px; }}
table {{ width: 100%; border-collapse: collapse; margin-bottom: 16px; }}
th, td {{ padding: 10px 12px; text-align: left; border-bottom: 1px solid var(--border); }}
th {{ font-weight: 600; background: var(--border); color: var(--fg); }}
tr.even {{ background: rgba(var(--fg-rgb), 0.04); }}
.shortcut {{ font-family: monospace; font-size: 14px; color: var(--accent); white-space: nowrap; }}
.group-header td {{ font-weight: 600; color: var(--fg); background: rgba(var(--accent-rgb), 0.08); border-top: 1px solid var(--border); }}
.search-wrap {{ display: flex; gap: 8px; align-items: center; margin: 12px 0 16px; }}
.search-wrap .shortcut-search {{ flex: 1; margin: 0; }}
.shortcut-search {{ width: 100%; box-sizing: border-box; padding: 8px 12px; font-size: 14px; border: 1px solid var(--border); border-radius: 4px; background: var(--bg); color: var(--fg); }}
.shortcut-search::placeholder {{ color: var(--muted); }}
.search-clear {{ flex: none; padding: 4px 10px; font-size: 16px; line-height: 1; border: 1px solid var(--border); border-radius: 4px; background: var(--container); color: var(--fg); cursor: pointer; }}
.search-clear:hover {{ background: var(--border); }}
.shortcut-no-results {{ display: none; color: var(--muted); font-style: italic; margin: 8px 0 16px; }}
</style>
</head>
<body>
<div class="container">
<h1>Keyboard Shortcuts</h1>
<p class="intro">Common keyboard shortcuts for navigating and using the browser.</p>
<div class="search-wrap"><input class="shortcut-search" type="search" placeholder="Filter shortcuts" aria-label="Filter shortcuts" autocomplete="off" /><button type="button" class="search-clear" aria-label="Clear filter">&times;</button></div>
<table>
<thead>
<tr><th>Action</th><th>Shortcut</th></tr>
</thead>
<tbody>
<tr class="group-header"><td colspan="2">Navigation</td></tr>
<tr><td>New Tab</td><td class="shortcut">Ctrl+T</td></tr>
<tr><td>New Window</td><td class="shortcut">Ctrl+N</td></tr>
<tr><td>Open Location</td><td class="shortcut">Ctrl+L</td></tr>
<tr><td>Close Window</td><td class="shortcut">Ctrl+W</td></tr>
<tr><td>Save Page As...</td><td class="shortcut">Ctrl+S</td></tr>
<tr><td>Back</td><td class="shortcut">Alt+Left</td></tr>
<tr><td>Forward</td><td class="shortcut">Alt+Right</td></tr>
<tr><td>Reload</td><td class="shortcut">Ctrl+R</td></tr>
<tr><td>Hard Reload</td><td class="shortcut">Ctrl+Shift+R</td></tr>
<tr><td>Stop</td><td class="shortcut">Esc</td></tr>
<tr><td>Home</td><td class="shortcut">Alt+Home</td></tr>
<tr><td>Toggle Bookmarks Bar</td><td class="shortcut">Ctrl+Shift+B</td></tr>
<tr class="group-header"><td colspan="2">View</td></tr>
<tr><td>Zoom In</td><td class="shortcut">Ctrl++</td></tr>
<tr><td>Zoom Out</td><td class="shortcut">Ctrl+-</td></tr>
<tr><td>Reset Zoom</td><td class="shortcut">Ctrl+0</td></tr>
<tr><td>Full Screen</td><td class="shortcut">F11</td></tr>
<tr class="group-header"><td colspan="2">Edit</td></tr>
<tr><td>Find</td><td class="shortcut">Ctrl+F</td></tr>
<tr><td>Quick Find</td><td class="shortcut">/</td></tr>
<tr><td>Find Next Match</td><td class="shortcut">F3</td></tr>
<tr><td>Find Previous Match</td><td class="shortcut">Shift+F3</td></tr>
<tr><td>Find Previous Match (from find bar)</td><td class="shortcut">Shift+Enter</td></tr>
<tr><td>Case-Sensitive Find</td><td class="shortcut">Alt+C</td></tr>
<tr><td>Paste and Go</td><td class="shortcut">Ctrl+Shift+V</td></tr>
<tr><td>Cut</td><td class="shortcut">Ctrl+X</td></tr>
<tr><td>Copy</td><td class="shortcut">Ctrl+C</td></tr>
<tr><td>Paste</td><td class="shortcut">Ctrl+V</td></tr>
<tr><td>Select All</td><td class="shortcut">Ctrl+A</td></tr>
<tr><td>Undo</td><td class="shortcut">Ctrl+Z</td></tr>
<tr class="group-header"><td colspan="2">Tools</td></tr>
<tr><td>Downloads</td><td class="shortcut">Ctrl+J</td></tr>
<tr><td>Settings</td><td class="shortcut">Ctrl+,</td></tr>
<tr><td>Developer Tools</td><td class="shortcut">F12</td></tr>
<tr><td>Clear Console</td><td class="shortcut">Ctrl+K</td></tr>
<tr><td>Console</td><td class="shortcut">Ctrl+I</td></tr>
<tr><td>Scroll Console</td><td class="shortcut">↑ ↓ PgUp PgDown Home End</td></tr>
<tr class="group-header"><td colspan="2">Bookmarks &amp; History</td></tr>
<tr><td>Reopen Closed Tab</td><td class="shortcut">Ctrl+Shift+T</td></tr>
<tr><td>Show All History</td><td class="shortcut">Ctrl+H</td></tr>
<tr><td>Show Bookmarks</td><td class="shortcut">Ctrl+Shift+O</td></tr>
<tr><td>Add Bookmark</td><td class="shortcut">Ctrl+D</td></tr>
</tbody>
</table>
<p class="shortcut-no-results" id="shortcut-no-results">No shortcuts match your filter.</p>
</div>
<script>
(function(){{
  var input = document.querySelector('.shortcut-search');
  if (!input) return;
  var rows = Array.prototype.slice.call(document.querySelectorAll('tbody tr'));
  var noResults = document.getElementById('shortcut-no-results');
  function updateZebra(){{
    var visibleRows = Array.prototype.slice.call(document.querySelectorAll('tbody tr:not(.group-header)')).filter(function(r){{ return r.style.display !== 'none'; }});
    visibleRows.forEach(function(row, idx){{
      if (idx % 2 === 1) {{ row.classList.add('even'); }} else {{ row.classList.remove('even'); }}
    }});
  }}
  function update(){{
    var query = input.value.toLowerCase();
    var anyVisible = false;
    var groupHasVisible = false;
    for (var i = rows.length - 1; i >= 0; i--) {{
      var row = rows[i];
      if (row.classList.contains('group-header')) {{
        row.style.display = groupHasVisible ? '' : 'none';
        groupHasVisible = false;
      }} else {{
        var text = row.textContent.toLowerCase();
        var visible = query === '' || text.indexOf(query) !== -1;
        row.style.display = visible ? '' : 'none';
        if (visible) {{ anyVisible = true; groupHasVisible = true; }}
      }}
    }}
    updateZebra();
    if (noResults) noResults.style.display = (query && !anyVisible) ? 'block' : 'none';
  }}
  input.addEventListener('input', update);
  var clearBtn = document.querySelector('.search-clear');
  if (clearBtn) clearBtn.addEventListener('click', function(){{
    input.value = '';
    update();
    input.focus();
  }});
  update();
}})();
</script>

</body>
</html>"#,
        theme_css = theme_css,
    )
}

pub fn build_error_page(url: &str, message: &str, homepage: &str, theme: &Theme) -> String {
    let url_escaped = html_escape(url);
    let message_escaped = html_escape(message);
    let home = if homepage.is_empty() {
        "about:home".to_string()
    } else {
        html_escape(homepage)
    };
    let theme_css = theme.css_variables();
    format!(
        r#"<!DOCTYPE html>
<html>
<head><title>Error - Incognidium</title>
<style>
{theme_css}
body {{ font-family: system-ui, sans-serif; background: var(--bg); color: var(--fg); margin: 0; }}
.container {{ max-width: 640px; margin: 80px auto; padding: 0 16px; text-align: center; }}
h1 {{ font-size: 48px; font-weight: 400; margin-bottom: 16px; color: var(--fg); }}
.error-message {{ font-size: 18px; margin: 16px 0; color: var(--fg); }}
.failed-url {{ font-size: 14px; color: var(--muted); margin-bottom: 32px; word-break: break-all; }}
.actions {{ display: flex; gap: 12px; justify-content: center; flex-wrap: wrap; }}
.btn {{ display: inline-block; padding: 10px 20px; font-size: 14px; border-radius: 6px; text-decoration: none; cursor: pointer; }}
.btn-primary {{ background: var(--accent); color: #fff; border: 1px solid var(--accent); }}
.btn-primary:hover {{ opacity: 0.9; }}
.btn-secondary {{ background: var(--container); color: var(--fg); border: 1px solid var(--border); }}
.btn-secondary:hover {{ background: var(--border); }}
.reload-hint {{ font-size: 13px; color: var(--muted); margin-top: 20px; }}
</style>
</head>
<body>
<div class="container">
<h1>Unable to load page</h1>
<p class="error-message">{message_escaped}</p>
<p class="failed-url">{url_escaped}</p>
<div class="actions">
<a class="btn btn-primary" href="{url_escaped}">Retry</a>
<a class="btn btn-secondary" href="{home}">Home</a>
</div>
<p class="reload-hint">Reload via browser chrome: menu <b>View &gt; Reload</b> or <b>Ctrl+R</b>.</p>
</div>

</body>
</html>"#,
        theme_css = theme_css,
        message_escaped = message_escaped,
        url_escaped = url_escaped,
        home = home,
    )
}
