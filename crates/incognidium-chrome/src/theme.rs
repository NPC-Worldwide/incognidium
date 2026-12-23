//! Browser chrome theme definitions.
//!
//! Themes drive the colors of the toolbar, menus, address bar, and built-in
//! `about:` pages. Select a theme by name with [`Theme::from_name`], supplying
//! an explicit `system_light` flag to resolve the [`ThemeName::System`]
//! variant.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeName {
    Light,
    Dark,
    System,
}

impl Default for ThemeName {
    fn default() -> Self {
        ThemeName::Light
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub name: ThemeName,
    pub chrome_bg: (u8, u8, u8),
    pub chrome_fg: (u8, u8, u8),
    pub toolbar_bg: (u8, u8, u8),
    pub toolbar_border: (u8, u8, u8),
    pub toolbar_shadow: (u8, u8, u8, u8),
    pub button_hover: (u8, u8, u8),
    pub button_pressed: (u8, u8, u8),
    pub button_disabled: (u8, u8, u8),
    pub button_shadow: (u8, u8, u8, u8),
    pub address_bar_bg: (u8, u8, u8),
    pub address_bar_border: (u8, u8, u8),
    pub address_bar_focus_border: (u8, u8, u8),
    pub address_bar_secure_border: (u8, u8, u8),
    pub address_bar_insecure_border: (u8, u8, u8),
    pub address_bar_insecure_icon: (u8, u8, u8),
    pub address_bar_shadow: (u8, u8, u8, u8),
    pub menu_active_bg: (u8, u8, u8),
    pub menu_active_fg: (u8, u8, u8),
    pub menu_shadow: (u8, u8, u8, u8),
    pub menu_hover_bg: (u8, u8, u8),
    pub menu_hover_fg: (u8, u8, u8),
    pub dropdown_bg: (u8, u8, u8),
    pub dropdown_border: (u8, u8, u8),
    pub dropdown_hover_bg: (u8, u8, u8),
    pub dropdown_hover_fg: (u8, u8, u8),
    pub status_bar_bg: (u8, u8, u8),
    pub status_bar_fg: (u8, u8, u8),
    pub selection_highlight: (u8, u8, u8, u8),
    pub find_highlight: (u8, u8, u8, u8),
    pub find_current: (u8, u8, u8, u8),
    pub accent: (u8, u8, u8),
    pub page_bg: &'static str,
    pub page_fg: &'static str,
    pub page_muted: &'static str,
    pub container_bg: &'static str,
    pub container_border: &'static str,
    pub link_color: &'static str,
}

impl Theme {
    pub fn light() -> Self {
        Self {
            name: ThemeName::Light,
            chrome_bg: (0xf7, 0xf7, 0xf7),
            chrome_fg: (0x33, 0x33, 0x33),
            toolbar_bg: (0xf1, 0xf3, 0xf4),
            toolbar_border: (0xcc, 0xcc, 0xcc),
            toolbar_shadow: (0x00, 0x00, 0x00, 0x0f),
            button_hover: (0xe1, 0xe1, 0xe1),
            button_pressed: (0xc3, 0xc3, 0xc3),
            button_disabled: (0xbb, 0xbb, 0xbb),
            button_shadow: (0x00, 0x00, 0x00, 0x0a),
            address_bar_bg: (0xff, 0xff, 0xff),
            address_bar_border: (0xcc, 0xcc, 0xcc),
            address_bar_focus_border: (0x1a, 0x73, 0xe8),
            address_bar_secure_border: (0x99, 0xcc, 0x99),
            address_bar_insecure_border: (0xdd, 0x66, 0x22),
            address_bar_insecure_icon: (0xdd, 0x66, 0x22),
            address_bar_shadow: (0x00, 0x00, 0x00, 0x16),
            menu_active_bg: (0x22, 0x77, 0xee),
            menu_active_fg: (0xff, 0xff, 0xff),
            menu_shadow: (0x00, 0x00, 0x00, 0x1a),
            menu_hover_bg: (0xe8, 0xee, 0xf7),
            menu_hover_fg: (0x22, 0x77, 0xee),
            dropdown_bg: (0xff, 0xff, 0xff),
            dropdown_border: (0xcc, 0xcc, 0xcc),
            dropdown_hover_bg: (0x22, 0x77, 0xee),
            dropdown_hover_fg: (0xff, 0xff, 0xff),
            status_bar_bg: (0x33, 0x33, 0x33),
            status_bar_fg: (0xff, 0xff, 0xff),
            selection_highlight: (0x22, 0x77, 0xee, 0x44),
            find_highlight: (0xff, 0xf1, 0x76, 0xcc),
            find_current: (0xff, 0x99, 0x00, 0xdd),
            accent: (0x1a, 0x73, 0xe8),
            page_bg: "#f5f5f5",
            page_fg: "#222222",
            page_muted: "#666666",
            container_bg: "#ffffff",
            container_border: "#dddddd",
            link_color: "#1155cc",
        }
    }

    pub fn dark() -> Self {
        Self {
            name: ThemeName::Dark,
            chrome_bg: (0x2a, 0x2a, 0x2a),
            chrome_fg: (0xee, 0xee, 0xee),
            toolbar_bg: (0x20, 0x21, 0x24),
            toolbar_border: (0x44, 0x44, 0x44),
            toolbar_shadow: (0x00, 0x00, 0x00, 0x33),
            button_hover: (0x3a, 0x3a, 0x3a),
            button_pressed: (0x55, 0x55, 0x55),
            button_disabled: (0x77, 0x77, 0x77),
            button_shadow: (0x00, 0x00, 0x00, 0x30),
            address_bar_bg: (0x30, 0x31, 0x34),
            address_bar_border: (0x55, 0x55, 0x55),
            address_bar_focus_border: (0x8a, 0xb4, 0xf8),
            address_bar_secure_border: (0x55, 0x88, 0x55),
            address_bar_insecure_border: (0xee, 0x88, 0x55),
            address_bar_insecure_icon: (0xee, 0x88, 0x55),
            address_bar_shadow: (0x00, 0x00, 0x00, 0x55),
            menu_active_bg: (0x44, 0x77, 0xcc),
            menu_active_fg: (0xff, 0xff, 0xff),
            menu_shadow: (0x00, 0x00, 0x00, 0x5a),
            menu_hover_bg: (0x3a, 0x3e, 0x4a),
            menu_hover_fg: (0x88, 0xbb, 0xff),
            dropdown_bg: (0x2a, 0x2a, 0x2a),
            dropdown_border: (0x55, 0x55, 0x55),
            dropdown_hover_bg: (0x44, 0x77, 0xcc),
            dropdown_hover_fg: (0xff, 0xff, 0xff),
            status_bar_bg: (0x1a, 0x1a, 0x1a),
            status_bar_fg: (0xee, 0xee, 0xee),
            selection_highlight: (0x44, 0x88, 0xee, 0x55),
            find_highlight: (0xcc, 0x9e, 0x00, 0xcc),
            find_current: (0xff, 0x99, 0x33, 0xdd),
            accent: (0x8a, 0xb4, 0xf8),
            page_bg: "#1a1a1a",
            page_fg: "#eeeeee",
            page_muted: "#999999",
            container_bg: "#2a2a2a",
            container_border: "#444444",
            link_color: "#66b3ff",
        }
    }

    pub fn system(pref: bool) -> Self {
        let mut theme = if pref { Self::light() } else { Self::dark() };
        theme.name = ThemeName::System;
        theme
    }

    /// Returns whether the system prefers a light color scheme.
    ///
    /// This is a placeholder for actual OS-level detection; it currently
    /// defaults to `true` (light).
    pub fn system_preference_light() -> bool {
        true
    }

    /// Resolve a theme from a [`ThemeName`].
    ///
    /// `system_light` is used only when `name` is [`ThemeName::System`];
    /// `true` selects the light theme and `false` selects the dark theme.
    pub fn from_name(name: ThemeName, system_light: bool) -> Self {
        match name {
            ThemeName::Light => Self::light(),
            ThemeName::Dark => Self::dark(),
            ThemeName::System => Self::system(system_light),
        }
    }

    pub fn prefers_color_scheme_media(&self) -> &'static str {
        if self.name == ThemeName::Dark {
            "dark"
        } else {
            "light"
        }
    }

    pub fn css_variables(&self) -> String {
        format!(
            ":root {{ --bg: {}; --fg: {}; --muted: {}; --container: {}; --border: {}; \
             --link: {}; --accent: {}; }}\n",
            self.page_bg,
            self.page_fg,
            self.page_muted,
            self.container_bg,
            self.container_border,
            self.link_color,
            self.accent_css(),
        )
    }

    fn accent_css(&self) -> String {
        format!(
            "rgb({}, {}, {})",
            self.accent.0, self.accent.1, self.accent.2
        )
    }

    fn parse_hex_color(hex: &str) -> Option<(u8, u8, u8)> {
        let hex = hex.trim_start_matches('#').to_lowercase();
        if hex.len() != 6 {
            return None;
        }
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        Some((r, g, b))
    }

    pub fn with_accent_color(mut self, override_value: Option<&str>) -> Self {
        if let Some(hex) = override_value {
            if let Some((r, g, b)) = Self::parse_hex_color(hex) {
                self.accent = (r, g, b);
                self.address_bar_focus_border = (r, g, b);
                self.menu_active_bg = (r, g, b);
                self.dropdown_hover_bg = (r, g, b);
                self.selection_highlight = (r, g, b, self.selection_highlight.3);
                let sr = ((r as u16 + 255) / 2) as u8;
                let sg = ((g as u16 + 255) / 2) as u8;
                let sb = ((b as u16 + 255) / 2) as u8;
                self.address_bar_secure_border = (sr, sg, sb);
            }
        }
        self
    }

    pub fn with_insecure_colors(mut self, border: (u8, u8, u8), icon: (u8, u8, u8)) -> Self {
        self.address_bar_insecure_border = border;
        self.address_bar_insecure_icon = icon;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accent_color_changes_accent_when_given_valid_hex() {
        let theme = Theme::from_name(ThemeName::Light, true).with_accent_color(Some("#ff0000"));
        assert_eq!(theme.accent, (255, 0, 0));
    }

    #[test]
    fn accent_color_leaves_default_accent_when_none() {
        let default = Theme::from_name(ThemeName::Light, true);
        let theme = default.with_accent_color(None);
        assert_eq!(theme.accent, default.accent);
    }

    #[test]
    fn from_name_selects_light_theme() {
        let theme = Theme::from_name(ThemeName::Light, false);
        assert_eq!(theme.name, ThemeName::Light);
        assert_eq!(theme.page_bg, "#f5f5f5");
    }

    #[test]
    fn from_name_selects_dark_theme() {
        let theme = Theme::from_name(ThemeName::Dark, true);
        assert_eq!(theme.name, ThemeName::Dark);
        assert_eq!(theme.page_bg, "#1a1a1a");
    }

    #[test]
    fn from_name_uses_system_light_flag() {
        let light = Theme::from_name(ThemeName::System, true);
        let dark = Theme::from_name(ThemeName::System, false);
        assert_eq!(light.name, ThemeName::System);
        assert_eq!(dark.name, ThemeName::System);
        assert_eq!(light.page_bg, "#f5f5f5");
        assert_eq!(dark.page_bg, "#1a1a1a");
    }

    #[test]
    fn system_preference_light_defaults_to_true() {
        assert!(Theme::system_preference_light());
    }

    #[test]
    fn system_respects_default_system_preference() {
        let theme = Theme::system(Theme::system_preference_light());
        assert_eq!(theme.name, ThemeName::System);
        assert_eq!(theme.page_bg, "#f5f5f5");
    }
}
