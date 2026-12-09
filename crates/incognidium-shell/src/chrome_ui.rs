//! Native chrome UI helpers for the Incognidium shell.
//!
//! Toolbar buttons, page text selection, and simple downloads live here so
//! `main.rs` can stay focused on event-loop plumbing.

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use incognidium_chrome::{user_data_dir, Bookmark, HistoryEntry, Theme};
use incognidium_layout::FlatBox;
use incognidium_net::fetch_bytes_with_referer;
use serde::{Deserialize, Serialize};
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Rect, Transform};

use crate::{draw_rounded_rect, draw_rounded_rect_stroke, draw_toolbar_text, measure_toolbar_text};

fn rgb_f((r, g, b): (u8, u8, u8)) -> (f32, f32, f32) {
    (r as f32, g as f32, b as f32)
}
fn split_rgba((r, g, b, a): (u8, u8, u8, u8)) -> ((u8, u8, u8), u8) {
    ((r, g, b), a)
}

fn system_time_secs() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn elapsed_since(start: u64) -> Duration {
    let start_time = SystemTime::UNIX_EPOCH + Duration::from_secs(start);
    SystemTime::now()
        .duration_since(start_time)
        .unwrap_or(Duration::ZERO)
}

fn downloads_path() -> PathBuf {
    user_data_dir().join("downloads.json")
}

/// Horizontal positions of the navigation toolbar buttons.
pub const BTN_BACK_X: f32 = 6.0;
pub const BTN_FORWARD_X: f32 = 40.0;
pub const BTN_RELOAD_X: f32 = 74.0;
pub const BTN_HOME_X: f32 = 108.0;
pub const BTN_DOWNLOADS_X: f32 = 142.0;
pub const BTN_FIND_X: f32 = 176.0;
pub const BTN_SETTINGS_X: f32 = 210.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarButton {
    Back,
    Forward,
    Reload,
    Home,
    Downloads,
    Find,
    Settings,
}

impl ToolbarButton {
    pub fn all() -> &'static [ToolbarButton] {
        &[
            ToolbarButton::Back,
            ToolbarButton::Forward,
            ToolbarButton::Reload,
            ToolbarButton::Home,
            ToolbarButton::Downloads,
            ToolbarButton::Find,
            ToolbarButton::Settings,
        ]
    }

    pub fn from_point(x: f32, y: f32) -> Option<ToolbarButton> {
        // Expand the vertical hit target by a few pixels so the buttons feel
        // easier to click near the toolbar borders.
        let pad = 3.0;
        let top = crate::MENU_BAR_HEIGHT as f32 + crate::BTN_Y - pad;
        let bottom = top + crate::BTN_SIZE + pad * 2.0;
        if y < top || y > bottom {
            return None;
        }
        for btn in Self::all() {
            let bx = btn.x();
            // Expand each button's horizontal hit target slightly into the gaps
            // so neighbouring buttons still don't overlap.
            if x >= bx - pad && x <= bx + crate::BTN_SIZE + pad {
                return Some(*btn);
            }
        }
        None
    }

    pub fn x(&self) -> f32 {
        match self {
            ToolbarButton::Back => BTN_BACK_X,
            ToolbarButton::Forward => BTN_FORWARD_X,
            ToolbarButton::Reload => BTN_RELOAD_X,
            ToolbarButton::Home => BTN_HOME_X,
            ToolbarButton::Downloads => BTN_DOWNLOADS_X,
            ToolbarButton::Find => BTN_FIND_X,
            ToolbarButton::Settings => BTN_SETTINGS_X,
        }
    }

    pub fn hint(&self) -> &'static str {
        match self {
            ToolbarButton::Back => "Go back (Alt+Left)",
            ToolbarButton::Forward => "Go forward (Alt+Right)",
            ToolbarButton::Reload => "Reload / Stop (Ctrl+R / Esc)",
            ToolbarButton::Home => "Go home (Alt+Home)",
            ToolbarButton::Downloads => "Show downloads (Ctrl+J)",
            ToolbarButton::Find => "Find in page (Ctrl+F)",
            ToolbarButton::Settings => "Open settings",
        }
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn lerp_color(a: (f32, f32, f32), b: (f32, f32, f32), t: f32) -> (f32, f32, f32) {
    (lerp(a.0, b.0, t), lerp(a.1, b.1, t), lerp(a.2, b.2, t))
}

/// Draw a single toolbar button at physical coordinates.
pub fn draw_toolbar_button(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    button: ToolbarButton,
    enabled: bool,
    hovered: bool,
    press_elapsed: Duration,
    scale: f32,
    is_loading: bool,
    active_downloads: usize,
    active_progress: (usize, Option<usize>, bool),
    theme: &Theme,
) {
    let sz = crate::BTN_SIZE * scale;
    let radius = (crate::BTN_SIZE / 2.0) * scale;
    let ms = press_elapsed.as_secs_f32() * 1000.0;
    let press_t = (1.0 - (ms / 120.0).min(1.0)).max(0.0) * 0.55;

    let base = rgb_f(theme.toolbar_bg);
    let hover = rgb_f(theme.button_hover);
    let pressed = rgb_f(theme.button_pressed);
    let bg = lerp_color(
        lerp_color(base, hover, if hovered { 1.0 } else { 0.0 }),
        pressed,
        press_t,
    );
    draw_rounded_rect(
        pixmap, x, y, sz, sz, radius, bg.0 as u8, bg.1 as u8, bg.2 as u8,
    );

    // Subtle hover highlight and pressed shadow using theme.button_shadow.
    let (shadow_rgb, shadow_alpha_u8) = split_rgba(theme.button_shadow);
    let shadow = rgb_f(shadow_rgb);
    let shadow_alpha = shadow_alpha_u8 as f32 / 255.0;
    let highlight = lerp_color(shadow, (255.0, 255.0, 255.0), 0.6);
    if hovered {
        draw_top_left_bevel(
            pixmap,
            x,
            y,
            sz,
            radius,
            highlight,
            0.35 * shadow_alpha,
            scale,
        );
    }
    if press_t > 0.0 {
        draw_bottom_right_bevel(
            pixmap,
            x,
            y,
            sz,
            radius,
            shadow,
            press_t * 0.55 * shadow_alpha,
            scale,
        );
    }

    let fg = if enabled {
        theme.chrome_fg
    } else {
        theme.button_disabled
    };
    let cx = x + sz / 2.0;
    let cy = y + sz / 2.0;
    let s = 7.0 * scale;

    match button {
        ToolbarButton::Back => draw_chevron(pixmap, cx + s * 0.5, cy, -s, 0.0, fg),
        ToolbarButton::Forward => draw_chevron(pixmap, cx - s * 0.5, cy, s, 0.0, fg),
        ToolbarButton::Reload => {
            if is_loading {
                draw_x_icon(pixmap, cx, cy, s * 1.15, fg);
            } else {
                draw_reload_icon(pixmap, cx, cy, s * 0.95, fg);
            }
        }
        ToolbarButton::Home => draw_home_icon(pixmap, cx, cy, s * 1.15, fg),
        ToolbarButton::Downloads => {
            draw_download_icon(pixmap, cx, cy, s * 1.15, fg);
            if active_downloads > 0 {
                let badge_r = 4.5 * scale;
                let badge_x = x + sz - badge_r - 2.0 * scale;
                let badge_y = y + badge_r + 2.0 * scale;
                draw_badge(
                    pixmap,
                    badge_x,
                    badge_y,
                    badge_r,
                    active_downloads,
                    scale,
                    theme,
                );

                // Thin circular progress ring around the icon.
                let outer_r = 10.5 * scale;
                let thickness = 2.0 * scale;
                let (count, pct, _indeterminate) = active_progress;
                let start_angle = -std::f32::consts::FRAC_PI_2;
                let arc_path = if let Some(p) = pct {
                    let sweep = 2.0 * std::f32::consts::PI * (p as f32 / 100.0);
                    build_arc_path(cx, cy, outer_r, start_angle, start_angle + sweep)
                } else {
                    // Indeterminate / unknown total: show a static partial arc.
                    let sweep = 2.0 * std::f32::consts::PI * 0.33;
                    let offset = start_angle + (count as f32 * 0.15);
                    build_arc_path(cx, cy, outer_r, offset, offset + sweep)
                };
                stroke_path(pixmap, &arc_path, theme.accent, thickness);
            }
        }
        ToolbarButton::Find => draw_find_icon(pixmap, cx, cy, s * 1.15, fg),
        ToolbarButton::Settings => draw_gear_icon(pixmap, cx, cy, s * 1.15, fg),
    }
}

pub(crate) fn draw_chevron(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    dx: f32,
    dy: f32,
    color: (u8, u8, u8),
) {
    let head_x = cx + dx;
    let head_y = cy + dy;
    let tail_x = cx - dx;
    let k = dy.abs().max(dx.abs()) * 0.65;
    let mut pb = PathBuilder::new();
    pb.move_to(head_x, head_y);
    pb.line_to(tail_x, cy - k);
    pb.move_to(head_x, head_y);
    pb.line_to(tail_x, cy + k);
    stroke_path(pixmap, &pb, color, 2.25);
}

fn draw_reload_icon(pixmap: &mut Pixmap, cx: f32, cy: f32, r: f32, color: (u8, u8, u8)) {
    let steps = 32;
    let mut pb = PathBuilder::new();
    // 270° arc starting at the right (0°) and sweeping clockwise, leaving a
    // 90° gap centered at the top-right (315° in y-down coordinates).
    let start_angle = 0.0;
    let sweep = std::f32::consts::PI * 1.5;
    for i in 0..=steps {
        let a = start_angle + sweep * (i as f32 / steps as f32);
        let px = cx + r * a.cos();
        let py = cy + r * a.sin();
        if i == 0 {
            pb.move_to(px, py);
        } else {
            pb.line_to(px, py);
        }
    }

    // Small open arrowhead at the top of the gap, pointing clockwise.
    let end_a = start_angle + sweep;
    let tip_x = cx + r * end_a.cos();
    let tip_y = cy + r * end_a.sin();
    let tx = -end_a.sin();
    let ty = end_a.cos();
    let head_len = r * 0.22;
    let wing_len = r * 0.13;
    let nx = -ty;
    let ny = tx;
    let apex_x = tip_x + tx * head_len;
    let apex_y = tip_y + ty * head_len;
    let wing1_x = tip_x + nx * wing_len;
    let wing1_y = tip_y + ny * wing_len;
    let wing2_x = tip_x - nx * wing_len;
    let wing2_y = tip_y - ny * wing_len;

    let mut head = PathBuilder::new();
    head.move_to(wing1_x, wing1_y);
    head.line_to(apex_x, apex_y);
    head.move_to(wing2_x, wing2_y);
    head.line_to(apex_x, apex_y);

    stroke_path(pixmap, &pb, color, 2.25);
    stroke_path(pixmap, &head, color, 2.25);
}

fn draw_home_icon(pixmap: &mut Pixmap, cx: f32, cy: f32, s: f32, color: (u8, u8, u8)) {
    let mut pb = PathBuilder::new();
    pb.move_to(cx - s, cy);
    pb.line_to(cx, cy - s * 0.9);
    pb.line_to(cx + s, cy);
    pb.move_to(cx + s * 0.55, cy - s * 0.5);
    pb.line_to(cx + s * 0.55, cy - s * 0.85);
    pb.line_to(cx + s * 0.35, cy - s * 0.7);
    pb.move_to(cx - s * 0.75, cy);
    pb.line_to(cx - s * 0.75, cy + s * 0.8);
    pb.line_to(cx + s * 0.75, cy + s * 0.8);
    pb.line_to(cx + s * 0.75, cy);
    pb.move_to(cx - s * 0.15, cy + s * 0.8);
    pb.line_to(cx - s * 0.15, cy + s * 0.35);
    pb.line_to(cx + s * 0.15, cy + s * 0.35);
    pb.line_to(cx + s * 0.15, cy + s * 0.8);
    stroke_path(pixmap, &pb, color, 2.0);
}

fn draw_download_icon(pixmap: &mut Pixmap, cx: f32, cy: f32, s: f32, color: (u8, u8, u8)) {
    let mut pb = PathBuilder::new();
    pb.move_to(cx, cy - s * 0.5);
    pb.line_to(cx, cy + s * 0.45);
    pb.move_to(cx - s * 0.45, cy + s * 0.1);
    pb.line_to(cx, cy + s * 0.55);
    pb.line_to(cx + s * 0.45, cy + s * 0.1);
    pb.move_to(cx - s * 0.65, cy + s * 0.55);
    pb.line_to(cx - s * 0.65, cy + s * 0.75);
    pb.line_to(cx + s * 0.65, cy + s * 0.75);
    pb.line_to(cx + s * 0.65, cy + s * 0.55);
    stroke_path(pixmap, &pb, color, 2.0);
}

fn draw_x_icon(pixmap: &mut Pixmap, cx: f32, cy: f32, s: f32, color: (u8, u8, u8)) {
    let mut pb = PathBuilder::new();
    pb.move_to(cx - s * 0.55, cy - s * 0.55);
    pb.line_to(cx + s * 0.55, cy + s * 0.55);
    pb.move_to(cx + s * 0.55, cy - s * 0.55);
    pb.line_to(cx - s * 0.55, cy + s * 0.55);
    stroke_path(pixmap, &pb, color, 2.0);
}
fn draw_find_icon(pixmap: &mut Pixmap, cx: f32, cy: f32, s: f32, color: (u8, u8, u8)) {
    let mut pb = PathBuilder::new();
    let r = s * 0.45;
    let steps = 24;
    for i in 0..=steps {
        let a = (i as f32 / steps as f32) * std::f32::consts::TAU;
        let px = cx - s * 0.1 + r * a.cos();
        let py = cy - s * 0.1 + r * a.sin();
        if i == 0 {
            pb.move_to(px, py);
        } else {
            pb.line_to(px, py);
        }
    }
    pb.move_to(cx + s * 0.25, cy + s * 0.25);
    pb.line_to(cx + s * 0.65, cy + s * 0.65);
    stroke_path(pixmap, &pb, color, 2.0);
}
fn draw_gear_icon(pixmap: &mut Pixmap, cx: f32, cy: f32, s: f32, color: (u8, u8, u8)) {
    let teeth = 8;
    let outer = s * 0.55;
    let inner = s * 0.38;
    let hole = s * 0.18;
    let mut pb = PathBuilder::new();
    for i in 0..=teeth * 2 {
        let a = (i as f32 / (teeth * 2) as f32) * std::f32::consts::TAU;
        let r = if i % 2 == 0 { outer } else { inner };
        let px = cx + r * a.cos();
        let py = cy + r * a.sin();
        if i == 0 {
            pb.move_to(px, py);
        } else {
            pb.line_to(px, py);
        }
    }
    pb.close();
    let steps = 20;
    for i in 0..=steps {
        let a = (i as f32 / steps as f32) * std::f32::consts::TAU;
        let px = cx + hole * a.cos();
        let py = cy + hole * a.sin();
        if i == 0 {
            pb.move_to(px, py);
        } else {
            pb.line_to(px, py);
        }
    }
    pb.close();
    stroke_path(pixmap, &pb, color, 2.0);
}

#[rustfmt::skip]
fn draw_badge(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    r: f32,
    count: usize,
    scale: f32,
    theme: &Theme,
) {
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(
        theme.accent.0,
        theme.accent.1,
        theme.accent.2,
        255,
    ));
    let mut pb = PathBuilder::new();
    let steps = 20;
    for i in 0..=steps {
        let a = (i as f32 / steps as f32) * std::f32::consts::TAU;
        let px = cx + r * a.cos();
        let py = cy + r * a.sin();
        if i == 0 {
            pb.move_to(px, py);
        } else {
            pb.line_to(px, py);
        }
    }
    pb.close();
    if let Some(path) = pb.finish() {
        pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
    // Subtle dark border for contrast on light and dark toolbars.
    let mut border_paint = Paint::default();
    border_paint.set_color(Color::from_rgba8(
        theme.toolbar_border.0,
        theme.toolbar_border.1,
        theme.toolbar_border.2,
        255,
    ));
    let mut border_pb = PathBuilder::new();
    let steps = 20;
    for i in 0..=steps {
        let a = (i as f32 / steps as f32) * std::f32::consts::TAU;
        let px = cx + r * a.cos();
        let py = cy + r * a.sin();
        if i == 0 {
            border_pb.move_to(px, py);
        } else {
            border_pb.line_to(px, py);
        }
    }
    border_pb.close();
    if let Some(path) = border_pb.finish() {
        pixmap.stroke_path(
            &path,
            &border_paint,
            &tiny_skia::Stroke {
                width: 1.5 * scale,
                line_cap: tiny_skia::LineCap::Round,
                line_join: tiny_skia::LineJoin::Round,
                dash: None,
                miter_limit: 4.0,
            },
            Transform::identity(),
            None,
        );
    }

    let label = if count > 9 {
        "9+".to_string()
    } else {
        count.to_string()
    };
    let w = measure_toolbar_text(&label, scale * 0.65);
    let text_x = cx - w / 2.0;
    let text_y = cy + r * 0.55;
    draw_toolbar_text(
        pixmap,
        text_x,
        text_y,
        &label,
        0xff,
        0xff,
        0xff,
        scale * 0.65,
    );
}

fn build_arc_path(cx: f32, cy: f32, r: f32, start: f32, end: f32) -> PathBuilder {
    let steps = 32;
    let mut pb = PathBuilder::new();
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let a = start + (end - start) * t;
        let px = cx + r * a.cos();
        let py = cy + r * a.sin();
        if i == 0 {
            pb.move_to(px, py);
        } else {
            pb.line_to(px, py);
        }
    }
    pb
}

fn stroke_path(pixmap: &mut Pixmap, pb: &PathBuilder, color: (u8, u8, u8), width: f32) {
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(color.0, color.1, color.2, 255));
    if let Some(path) = pb.clone().finish() {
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

// ---------------------------------------------------------------------------
fn stroke_path_alpha(
    pixmap: &mut Pixmap,
    pb: &PathBuilder,
    color: (u8, u8, u8),
    alpha: u8,
    width: f32,
) {
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(color.0, color.1, color.2, alpha));
    if let Some(path) = pb.clone().finish() {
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

fn draw_top_left_bevel(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    sz: f32,
    radius: f32,
    color: (f32, f32, f32),
    alpha: f32,
    scale: f32,
) {
    let inset = 1.25 * scale;
    let start = radius * 0.6;
    let end = sz * 0.62;
    if end <= start {
        return;
    }
    let a = (alpha * 255.0) as u8;
    let mut pb = PathBuilder::new();
    pb.move_to(x + start, y + inset);
    pb.line_to(x + end, y + inset);
    pb.move_to(x + inset, y + start);
    pb.line_to(x + inset, y + end);
    stroke_path_alpha(
        pixmap,
        &pb,
        (color.0 as u8, color.1 as u8, color.2 as u8),
        a,
        1.25 * scale,
    );
}

fn draw_bottom_right_bevel(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    sz: f32,
    radius: f32,
    color: (f32, f32, f32),
    alpha: f32,
    scale: f32,
) {
    let inset = 1.25 * scale;
    let start = radius * 0.6;
    let end = sz * 0.62;
    if end <= start {
        return;
    }
    let a = (alpha * 255.0) as u8;
    let mut pb = PathBuilder::new();
    pb.move_to(x + sz - end, y + sz - inset);
    pb.line_to(x + sz - start, y + sz - inset);
    pb.move_to(x + sz - inset, y + sz - end);
    pb.line_to(x + sz - inset, y + sz - start);
    stroke_path_alpha(
        pixmap,
        &pb,
        (color.0 as u8, color.1 as u8, color.2 as u8),
        a,
        1.25 * scale,
    );
}

pub fn draw_scrollbar(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    scroll: f32,
    max_scroll: f32,
    track_color: (u8, u8, u8),
    thumb_color: (u8, u8, u8),
    radius: f32,
) {
    crate::draw_rounded_rect(
        pixmap,
        x,
        y,
        w,
        h,
        radius,
        track_color.0,
        track_color.1,
        track_color.2,
    );
    if max_scroll <= 0.0 {
        return;
    }
    let thumb_h = (h * h / (h + max_scroll)).max(w);
    let travel = (h - thumb_h).max(0.0);
    let thumb_y = y + (scroll / max_scroll * travel).min(travel).max(0.0);
    crate::draw_rounded_rect(
        pixmap,
        x,
        thumb_y,
        w,
        thumb_h,
        radius,
        thumb_color.0,
        thumb_color.1,
        thumb_color.2,
    );
}
pub fn draw_tooltip(
    pixmap: &mut Pixmap,
    cursor_x: f32,
    cursor_y: f32,
    text: &str,
    scale: f32,
    theme: &Theme,
) {
    let padding_x = 8.0 * scale;
    let padding_y = 5.0 * scale;
    let text_scale = 0.9 * scale;
    let text_height = 13.0 * text_scale;
    let text_width = measure_toolbar_text(text, text_scale);
    let tooltip_w = text_width + padding_x * 2.0;
    let tooltip_h = text_height + padding_y * 2.0;
    let corner = 4.0 * scale;
    let offset = 10.0 * scale;

    let max_x = (pixmap.width() as f32 - tooltip_w).max(0.0);
    let max_y = (pixmap.height() as f32 - tooltip_h).max(0.0);
    let mut x = cursor_x + offset;
    let mut y = cursor_y + offset;
    if x > max_x {
        x = (cursor_x - tooltip_w - offset).max(0.0);
    }
    if y > max_y {
        y = (cursor_y - tooltip_h - offset).max(0.0);
    }

    let bg = theme.dropdown_bg;
    let fg = theme.chrome_fg;
    let border = theme.dropdown_border;

    draw_rounded_rect(pixmap, x, y, tooltip_w, tooltip_h, corner, bg.0, bg.1, bg.2);
    draw_rounded_rect_stroke(
        pixmap,
        x,
        y,
        tooltip_w,
        tooltip_h,
        corner,
        1.0 * scale,
        border.0,
        border.1,
        border.2,
    );
    draw_toolbar_text(
        pixmap,
        x + padding_x,
        y + padding_y + text_height * 0.8,
        text,
        fg.0,
        fg.1,
        fg.2,
        text_scale,
    );
}
// Text selection
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct TextSelection {
    pub start: Option<(f32, f32)>,
    pub end: Option<(f32, f32)>,
    pub text: String,
}

impl TextSelection {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_dragging(&self) -> bool {
        self.start.is_some()
    }

    pub fn begin(&mut self, x: f32, y: f32) {
        self.start = Some((x, y));
        self.end = Some((x, y));
        self.text.clear();
    }

    pub fn drag(&mut self, x: f32, y: f32) {
        self.end = Some((x, y));
    }

    /// Clear the active drag geometry while preserving the most recently
    /// selected text so menu commands such as Copy can still access it.
    pub fn clear(&mut self) {
        self.start = None;
        self.end = None;
    }

    pub fn rect(&self) -> Option<(f32, f32, f32, f32)> {
        let (x1, y1) = self.start?;
        let (x2, y2) = self.end?;
        let x = x1.min(x2);
        let y = y1.min(y2);
        let w = (x2 - x1).abs();
        let h = (y2 - y1).abs();
        Some((x, y, w, h))
    }

    pub fn collect_text(&self, flat_boxes: &[FlatBox]) -> String {
        let Some((rx, ry, rw, rh)) = self.rect() else {
            return String::new();
        };
        let mut out = String::new();
        let mut seen = HashSet::new();
        for fb in flat_boxes {
            let Some(ref txt) = fb.text else { continue };
            if txt.trim().is_empty() {
                continue;
            }
            if !rect_intersects(rx, ry, rw, rh, fb.x, fb.y, fb.width, fb.height) {
                continue;
            }
            let key = (txt.as_str(), fb.x as i32, fb.y as i32);
            if !seen.insert(key) {
                continue;
            }
            if !out.is_empty() && !out.ends_with(' ') && !txt.starts_with(' ') {
                out.push(' ');
            }
            out.push_str(txt);
        }
        out
    }

    /// Select the entire page by covering a very large rectangle. The actual
    /// bounds are clipped by `collect_text` against the available flat boxes.
    pub fn select_all_page(&mut self) {
        self.start = Some((-1e9, -1e9));
        self.end = Some((1e9, 1e9));
    }
}

fn rect_intersects(x1: f32, y1: f32, w1: f32, h1: f32, x2: f32, y2: f32, w2: f32, h2: f32) -> bool {
    x1 < x2 + w2 && x1 + w1 > x2 && y1 < y2 + h2 && y1 + h1 > y2
}

pub fn draw_selection_highlight(
    pixmap: &mut Pixmap,
    selection: &TextSelection,
    flat_boxes: &[FlatBox],
    scale: f32,
    theme: &Theme,
) {
    let Some((rx, ry, rw, rh)) = selection.rect() else {
        return;
    };
    let mut paint = Paint::default();
    let (sr, sg, sb, sa) = theme.selection_highlight;
    paint.set_color(Color::from_rgba8(sr, sg, sb, sa));
    for fb in flat_boxes {
        let Some(ref txt) = fb.text else { continue };
        if txt.trim().is_empty() {
            continue;
        }
        if !rect_intersects(rx, ry, rw, rh, fb.x, fb.y, fb.width, fb.height) {
            continue;
        }
        let sx = fb.x * scale;
        let sy = fb.y * scale;
        let sw = fb.width.max(1.0) * scale;
        let sh = fb.height.max(1.0) * scale;
        if let Some(rect) = Rect::from_xywh(sx, sy, sw, sh) {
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
}

// ---------------------------------------------------------------------------
// Downloads
// ---------------------------------------------------------------------------

/// Summarize active download progress for toolbar/menus.
///
/// Returns the number of active downloads, the average completion percentage
/// across active downloads with known totals (None if no active download has
/// a known total), and whether any active download has an indeterminate
/// (unknown total) progress.
pub fn download_progress_summary(items: &[Download]) -> (usize, Option<usize>, bool) {
    let mut active = 0;
    let mut total_pct = 0;
    let mut with_total = 0;
    let mut indeterminate = false;
    for d in items {
        if !matches!(
            d.status,
            DownloadStatus::Pending | DownloadStatus::InProgress
        ) {
            continue;
        }
        active += 1;
        match d.total_bytes {
            Some(total) if total > 0 => {
                total_pct += (d.bytes_received * 100) / total;
                with_total += 1;
            }
            _ => indeterminate = true,
        }
    }
    let avg_pct = if with_total > 0 {
        Some(total_pct / with_total)
    } else {
        None
    };
    (active, avg_pct, indeterminate)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DownloadStatus {
    Pending,
    InProgress,
    Done,
    Failed(String),
    Cancelled,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Download {
    pub id: u64,
    pub url: String,
    pub filename: String,
    pub path: PathBuf,
    pub status: DownloadStatus,
    pub bytes_received: usize,
    pub total_bytes: Option<usize>,
    pub start_time: u64,
    #[serde(skip)]
    pub cancel: Arc<AtomicBool>,
}

#[derive(Clone, Debug)]
pub enum DownloadUpdate {
    Progress(u64, usize, Option<usize>),
    Done(u64),
    Failed(u64, String),
    Cancelled(u64),
}

pub struct DownloadManager {
    items: Vec<Download>,
    next_id: u64,
    pub pending_updates: Arc<Mutex<Vec<DownloadUpdate>>>,
    active_handles: Vec<(u64, JoinHandle<()>)>,
}

impl DownloadManager {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            next_id: 1,
            pending_updates: Arc::new(Mutex::new(Vec::new())),
            active_handles: Vec::new(),
        }
    }

    /// Load previously saved downloads from disk. Active downloads that were
    /// interrupted are marked as failed so the list stays accurate.
    pub fn load() -> Self {
        let mut mgr = Self::new();
        let path = downloads_path();
        if !path.exists() {
            return mgr;
        }
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("[downloads] Failed to read {}: {e}", path.display());
                return mgr;
            }
        };
        let mut items: Vec<Download> = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("[downloads] Failed to parse {}: {e}", path.display());
                return mgr;
            }
        };
        let mut next_id = 1;
        for d in &mut items {
            if matches!(
                d.status,
                DownloadStatus::Pending | DownloadStatus::InProgress
            ) {
                d.status = DownloadStatus::Failed("Interrupted".to_string());
            }
            next_id = next_id.max(d.id + 1);
        }
        mgr.items = items;
        mgr.next_id = next_id;
        mgr
    }

    fn save_downloads(&self) {
        let path = downloads_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let text = match serde_json::to_string_pretty(&self.items) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("[downloads] Failed to serialize downloads: {e}");
                return;
            }
        };
        if let Err(e) = fs::write(&path, text) {
            eprintln!("[downloads] Failed to save {}: {e}", path.display());
        }
    }

    pub fn items(&self) -> &[Download] {
        &self.items
    }

    #[cfg(test)]
    pub fn items_mut(&mut self) -> &mut Vec<Download> {
        &mut self.items
    }

    pub fn active_count(&self) -> usize {
        self.items
            .iter()
            .filter(|d| {
                matches!(
                    d.status,
                    DownloadStatus::Pending | DownloadStatus::InProgress
                )
            })
            .count()
    }

    pub fn clear_completed(&mut self) {
        let before = self.items.len();
        let remaining: std::collections::HashSet<u64> = self
            .items
            .iter()
            .filter(|d| {
                !matches!(
                    d.status,
                    DownloadStatus::Done | DownloadStatus::Failed(_) | DownloadStatus::Cancelled
                )
            })
            .map(|d| d.id)
            .collect();
        self.items.retain(|d| remaining.contains(&d.id));
        self.active_handles.retain(|(id, _)| remaining.contains(id));
        if self.items.len() != before {
            self.save_downloads();
        }
    }

    pub fn clear_all(&mut self) {
        let before = self.items.len();
        self.items.retain(|d| {
            !matches!(
                d.status,
                DownloadStatus::Done | DownloadStatus::Failed(_) | DownloadStatus::Cancelled
            )
        });
        let remaining: std::collections::HashSet<u64> = self.items.iter().map(|d| d.id).collect();
        self.active_handles.retain(|(id, _)| remaining.contains(id));
        if self.items.len() != before {
            self.save_downloads();
        }
    }

    #[rustfmt::skip]
    pub fn start(
        &mut self,
        url: &str,
        suggested_name: Option<&str>,
        referer: &str,
        custom_dir: Option<&str>,
    ) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let filename = pick_filename(suggested_name, url);
        let dir = downloads_dir(custom_dir);
        let _ = std::fs::create_dir_all(&dir);
        let path = unique_path(&dir, &filename);
        let cancel = Arc::new(AtomicBool::new(false));
        let item = Download {
            id,
            url: url.to_string(),
            filename: path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(&filename)
                .to_string(),
            path: path.clone(),
            status: DownloadStatus::Pending,
            bytes_received: 0,
            total_bytes: None,
            start_time: system_time_secs(),
            cancel: cancel.clone(),
        };
        self.items.push(item);
        self.save_downloads();

        let pending = self.pending_updates.clone();
        let url = url.to_string();
        let referer = referer.to_string();
        let handle = std::thread::spawn(move || {
            pending
                .lock()
                .unwrap()
                .push(DownloadUpdate::Progress(id, 0, None));
            match fetch_bytes_with_referer(&url, Some(&referer)) {
                Ok(bytes) => {
                    let total = Some(bytes.len());
                    pending
                        .lock()
                        .unwrap()
                        .push(DownloadUpdate::Progress(id, bytes.len(), total));
                    if cancel.load(Ordering::Relaxed) {
                        pending.lock().unwrap().push(DownloadUpdate::Cancelled(id));
                        return;
                    }
                    match std::fs::write(&path, &bytes) {
                        Ok(_) => pending.lock().unwrap().push(DownloadUpdate::Done(id)),
                        Err(e) => pending
                            .lock()
                            .unwrap()
                            .push(DownloadUpdate::Failed(id, e.to_string())),
                    }
                }
                Err(e) => {
                    pending
                        .lock()
                        .unwrap()
                        .push(DownloadUpdate::Failed(id, e.to_string()));
                }
            }
        });
        self.active_handles.push((id, handle));
        id
    }

    pub fn drain_updates(&mut self) -> (Vec<(String, DownloadStatus)>, bool) {
        let mut updates = self.pending_updates.lock().unwrap();
        let mut completed = Vec::new();
        let changed = !updates.is_empty();
        let mut terminal = false;
        if !changed {
            return (completed, false);
        }
        for update in updates.drain(..) {
            match update {
                DownloadUpdate::Progress(id, received, total) => {
                    if let Some(d) = self.items.iter_mut().find(|d| d.id == id) {
                        if !matches!(d.status, DownloadStatus::Done | DownloadStatus::Cancelled) {
                            d.status = DownloadStatus::InProgress;
                            d.bytes_received = received;
                            d.total_bytes = total;
                        }
                    }
                }
                DownloadUpdate::Done(id) => {
                    if let Some(d) = self.items.iter_mut().find(|d| d.id == id) {
                        d.status = DownloadStatus::Done;
                        completed.push((d.filename.clone(), DownloadStatus::Done));
                        terminal = true;
                    }
                }
                DownloadUpdate::Failed(id, err) => {
                    if let Some(d) = self.items.iter_mut().find(|d| d.id == id) {
                        let status = DownloadStatus::Failed(err);
                        d.status = status.clone();
                        completed.push((d.filename.clone(), status));
                        terminal = true;
                    }
                }
                DownloadUpdate::Cancelled(id) => {
                    if let Some(d) = self.items.iter_mut().find(|d| d.id == id) {
                        if !matches!(d.status, DownloadStatus::Done | DownloadStatus::Cancelled) {
                            d.status = DownloadStatus::Cancelled;
                            terminal = true;
                        }
                    }
                }
            }
        }
        if terminal {
            self.save_downloads();
        }
        (completed, changed)
    }

    pub fn cancel(&mut self, id: u64) -> bool {
        if let Some(d) = self.items.iter_mut().find(|d| d.id == id) {
            if matches!(
                d.status,
                DownloadStatus::Pending | DownloadStatus::InProgress
            ) {
                d.cancel.store(true, Ordering::Relaxed);
                d.status = DownloadStatus::Cancelled;
                self.active_handles.retain(|(hid, _)| *hid != id);
                let _ = self
                    .pending_updates
                    .lock()
                    .unwrap()
                    .push(DownloadUpdate::Cancelled(id));
                self.save_downloads();
                return true;
            }
        }
        false
    }

    #[rustfmt::skip]
    pub fn retry(&mut self, id: u64) -> bool {
        let idx = self.items.iter().position(|d| d.id == id);
        let Some(idx) = idx else {
            return false;
        };
        if !matches!(
            self.items[idx].status,
            DownloadStatus::Failed(_) | DownloadStatus::Cancelled
        ) {
            return false;
        }
        let d = &self.items[idx];
        let new_id = self.next_id;
        self.next_id += 1;
        let url = d.url.clone();
        let referer = d.url.clone();
        let path = d.path.clone();
        let pending = self.pending_updates.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = cancel.clone();
        let handle = std::thread::spawn(move || {
            pending
                .lock()
                .unwrap()
                .push(DownloadUpdate::Progress(new_id, 0, None));
            match fetch_bytes_with_referer(&url, Some(&referer)) {
                Ok(bytes) => {
                    if cancel_worker.load(Ordering::Relaxed) {
                        pending
                            .lock()
                            .unwrap()
                            .push(DownloadUpdate::Cancelled(new_id));
                        return;
                    }
                    let total = Some(bytes.len());
                    pending.lock().unwrap().push(DownloadUpdate::Progress(
                        new_id,
                        bytes.len(),
                        total,
                    ));
                    match std::fs::write(&path, &bytes) {
                        Ok(_) => pending.lock().unwrap().push(DownloadUpdate::Done(new_id)),
                        Err(e) => pending
                            .lock()
                            .unwrap()
                            .push(DownloadUpdate::Failed(new_id, e.to_string())),
                    }
                }
                Err(e) => {
                    pending
                        .lock()
                        .unwrap()
                        .push(DownloadUpdate::Failed(new_id, e.to_string()));
                }
            }
        });
        self.items[idx].id = new_id;
        self.items[idx].status = DownloadStatus::Pending;
        self.items[idx].bytes_received = 0;
        self.items[idx].total_bytes = None;
        self.items[idx].start_time = system_time_secs();
        self.items[idx].cancel = cancel;
        self.active_handles.push((new_id, handle));
        self.save_downloads();
        true
    }

    pub fn remove(&mut self, id: u64) -> bool {
        let before = self.items.len();
        self.items.retain(|d| d.id != id);
        self.active_handles.retain(|(hid, _)| *hid != id);
        let removed = self.items.len() != before;
        if removed {
            self.save_downloads();
        }
        removed
    }
}

pub(crate) fn downloads_dir(custom_dir: Option<&str>) -> PathBuf {
    if let Some(dir) = custom_dir {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Downloads")
}

pub(crate) fn pick_filename(suggested: Option<&str>, url: &str) -> String {
    if let Some(s) = suggested {
        let s = s.trim();
        if !s.is_empty() {
            return sanitize_filename(s);
        }
    }
    let fallback = "download";
    let parsed = url::Url::parse(url).ok();
    let segment = parsed
        .as_ref()
        .and_then(|u| u.path_segments())
        .and_then(|mut s| s.next_back())
        .unwrap_or(fallback);
    let name = segment.split('?').next().unwrap_or(segment).trim();
    if name.is_empty() {
        return fallback.to_string();
    }
    sanitize_filename(name)
}

pub(crate) fn sanitize_filename(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ' | '(' | ')') {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    let out = out.trim().to_string();
    if out.is_empty() {
        "download".to_string()
    } else {
        out
    }
}

pub(crate) fn unique_path(dir: &PathBuf, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let stem = candidate
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(name)
        .to_string();
    let ext = candidate
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e))
        .unwrap_or_default();
    for i in 2..10000 {
        let candidate = dir.join(format!("{} ({}){}", stem, i, ext));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!(
        "{}_{}",
        stem,
        std::time::UNIX_EPOCH
            .elapsed()
            .map(|d| d.as_millis())
            .unwrap_or(0)
    ))
}

#[rustfmt::skip]
pub fn build_downloads_page(items: &[Download], theme: &Theme) -> String {
    let theme_css = theme.css_variables();
    let mut rows = String::new();
    for (idx, d) in items.iter().enumerate().rev() {
        let status_slug = match d.status {
            DownloadStatus::Pending => "pending",
            DownloadStatus::InProgress => "in-progress",
            DownloadStatus::Done => "completed",
            DownloadStatus::Failed(_) => "failed",
            DownloadStatus::Cancelled => "cancelled",
        };
        let status_badge = status_badge(&d.status);
        let size_info = download_size_line(d);
        let progress_html = progress_bar(d);
        let speed_html = download_speed_line(d);
        let actions = download_actions(idx, d);
        let elapsed = format_elapsed(d.start_time);

        rows.push_str(&format!(
            r#"<li class="download" data-status="{status_slug}">
<div class="download-row">
<div class="download-main">
<div class="download-info">
<div class="download-title">{}</div>
<div class="download-url"><a href="{}">{}</a></div>
<div class="download-meta">{} · {} · {}</div>
{}
</div>
<div class="download-status">{}</div>
</div>
<div class="download-actions">{}</div>
</div>
</li>"#,
            html_escape(&d.filename),
            html_escape(&d.url),
            html_escape(&d.url),
            size_info,
            elapsed,
            speed_html,
            progress_html,
            status_badge,
            actions,
        ));
    }
    if rows.is_empty() {
        rows.push_str(r#"<li class="download empty"><em>No downloads yet.</em></li>"#);
    }
    let count = items.len();
    let clearable_count = items
        .iter()
        .filter(|d| {
            matches!(
                d.status,
                DownloadStatus::Done | DownloadStatus::Failed(_) | DownloadStatus::Cancelled
            )
        })
        .count();
    let failed_count = items
        .iter()
        .filter(|d| matches!(d.status, DownloadStatus::Failed(_) | DownloadStatus::Cancelled))
        .count();
    let retry_failed_html = if failed_count > 0 {
        format!(
            r#"<a class="clear-btn" href="about:downloads?retry_failed=1">Retry failed ({})</a>"#,
            failed_count
        )
    } else {
        String::new()
    };
    let clearable_count_html = if clearable_count > 0 {
        format!(
            r#"<span class="clear-count">{} clearable</span>"#,
            clearable_count
        )
    } else {
        String::new()
    };
    let (active_count, avg_pct, _indeterminate) = download_progress_summary(items);
    let overall_progress_html = if active_count > 0 {
        let pct = avg_pct.unwrap_or(0);
        let label = if let Some(p) = avg_pct {
            format!("{}%", p)
        } else {
            "Downloading...".to_string()
        };
        format!(
            r#"<div class="downloads-overall"><div class="overall-label">Downloading {active_count} files — {label}</div><div class="overall-track"><div class="overall-bar" style="width: {pct}%;"></div></div></div>"#,
            active_count = active_count,
            label = label,
            pct = pct
        )
    } else {
        String::new()
    };
    format!(
        r#"<!DOCTYPE html>
<html>
<head><title>Downloads - Incognidium</title>
<style>
{}
body {{ font-size: 16px; color: var(--fg); background: var(--bg); }}
.container {{ max-width: 720px; margin: 40px auto; padding: 24px; background: var(--container); border: 1px solid var(--border); border-radius: 8px; }}
h1 {{ font-size: 28px; color: var(--fg); display: inline-block; }}
ul {{ list-style: none; padding: 0; margin: 0; }}
li.download {{ margin-bottom: 16px; border-bottom: 1px solid var(--border); padding-bottom: 16px; }}
li.download:last-child {{ border-bottom: none; }}
.download-main {{ display: flex; justify-content: space-between; gap: 16px; align-items: flex-start; }}
.download-info {{ flex: 1; min-width: 0; }}
.download-title {{ font-size: 16px; font-weight: 500; color: var(--fg); word-break: break-all; }}
.download-url {{ font-size: 12px; color: var(--muted); margin-top: 2px; word-break: break-all; }}
.download-url a {{ color: var(--muted); }}
.download-meta {{ font-size: 12px; color: var(--muted); margin-top: 6px; }}
.download-status {{ flex-shrink: 0; }}
.badge {{ display: inline-block; padding: 4px 10px; border-radius: 12px; font-size: 12px; font-weight: 600; text-transform: uppercase; letter-spacing: 0.3px; }}
.download-row {{ display: block; }}
.progress {{ max-width: 320px; }}
.progress-track {{ height: 10px; background: var(--border); border-radius: 5px; overflow: hidden; margin-top: 10px; max-width: 320px; }}
.progress-bar {{ height: 100%; background: var(--accent); border-radius: 5px; transition: width 0.25s; }}
.bar-indeterminate {{ width: 40%; animation: indeterminate 1.2s infinite linear; }}
.progress-label {{ font-size: 12px; color: var(--muted); margin-top: 4px; }}
@keyframes indeterminate {{ 0% {{ margin-left: -40%; }} 50% {{ margin-left: 30%; }} 100% {{ margin-left: 100%; }} }}
.download-actions {{ display: flex; gap: 10px; margin-top: 10px; flex-wrap: wrap; }}
.btn {{ display: inline-block; padding: 5px 12px; font-size: 12px; border-radius: 4px; text-decoration: none; border: 1px solid var(--border); background: var(--container); color: var(--fg); }}
.btn:hover {{ background: var(--border); }}
.btn-primary {{ background: var(--accent); border-color: var(--accent); color: #fff; }}
.btn-primary:hover {{ filter: brightness(1.1); background: var(--accent); }}
.empty {{ color: var(--muted); font-style: italic; }}
.download-no-results {{ display: none; color: var(--muted); font-size: 14px; padding: 12px 0; }}
.downloads-header {{ display: flex; justify-content: space-between; align-items: center; margin-bottom: 8px; flex-wrap: wrap; gap: 8px; }}
.downloads-header h1 {{ margin: 0; }}
.clear-count {{ font-size: 13px; color: var(--muted); margin-left: 8px; }}
.clear-all {{ font-size: 12px; color: var(--muted); }}
.clear-actions {{ display: flex; gap: 8px; align-items: center; margin-left: auto; }}
.clear-btn {{ display: inline-block; padding: 6px 12px; background: var(--container); border: 1px solid var(--border); border-radius: 4px; color: var(--fg); text-decoration: none; font-size: 13px; }}
.clear-btn:hover {{ background: var(--border); }}
.download-search {{ width: 100%; box-sizing: border-box; padding: 8px 12px; margin: 12px 0 16px; font-size: 14px; border: 1px solid var(--border); border-radius: 4px; background: var(--bg); color: var(--fg); }}
.download-search::placeholder {{ color: var(--muted); }}
.search-wrap {{ display: flex; gap: 8px; align-items: center; margin: 12px 0 16px; }}
.search-wrap .download-search {{ flex: 1; margin: 0; }}
.search-clear {{ flex: none; padding: 4px 10px; font-size: 16px; line-height: 1; border: 1px solid var(--border); border-radius: 4px; background: var(--container); color: var(--fg); cursor: pointer; }}
.search-clear:hover {{ background: var(--border); }}
.download-filters {{ display: flex; gap: 8px; margin: 8px 0 12px; flex-wrap: wrap; }}
.filter-btn {{ display: inline-block; padding: 4px 10px; font-size: 13px; border-radius: 12px; text-decoration: none; border: 1px solid var(--border); background: var(--container); color: var(--fg); }}
.filter-btn:hover {{ background: var(--border); }}
.filter-btn.active {{ background: var(--accent); border-color: var(--accent); color: #fff; }}
.downloads-overall {{ margin: 4px 0 12px; }}
.overall-label {{ font-size: 13px; color: var(--muted); margin-bottom: 6px; }}
.overall-track {{ height: 6px; background: var(--border); border-radius: 3px; overflow: hidden; }}
.overall-bar {{ height: 100%; background: var(--accent); border-radius: 3px; transition: width 0.25s; }}
</style>
</head>
<body>
<div class="container">
<div class="downloads-header">
<h1>Downloads ({})</h1>{}
<div class="clear-actions">
{}
<a class="clear-btn" href="about:downloads?open_dir=1">Open folder</a>
<a class="clear-btn" href="about:downloads?clear=1" onclick="return confirm('Are you sure you want to clear completed downloads?')">Clear completed</a>
<a class="clear-btn" href="about:downloads?clear=all" onclick="return confirm('Are you sure you want to clear all downloads?')">Clear all</a>
</div>
{}
<div class="search-wrap"><input class="download-search" type="search" placeholder="Search downloads" aria-label="Search downloads" autocomplete="off" /><button type="button" class="search-clear" aria-label="Clear filter">&times;</button></div>
<div class="download-filters"><a class="filter-btn active" href='#' data-filter="all">All</a><a class="filter-btn" href='#' data-filter="active">Active</a><a class="filter-btn" href='#' data-filter="completed">Completed</a><a class="filter-btn" href='#' data-filter="failed">Failed</a></div>
<p class="download-no-results" id="download-no-results">No downloads match your filter.</p>
</div>
<ul>
{}
</ul>
</div>
<script>
(function(){{
  var input = document.querySelector('.download-search');
  var list = document.querySelector('ul');
  var items = list ? Array.prototype.slice.call(list.querySelectorAll('li.download:not(.empty)')) : [];
  var buttons = document.querySelectorAll('.filter-btn');
  var currentFilter = 'all';
  function applyFilter() {{
    var query = input ? input.value.toLowerCase() : '';
    var anyVisible = false;
    items.forEach(function(item) {{
      var matchesText = item.textContent.toLowerCase().indexOf(query) !== -1;
      var status = item.getAttribute('data-status');
      var matchesFilter = currentFilter === 'all' ||
        (currentFilter === 'active' && (status === 'pending' || status === 'in-progress')) ||
        (currentFilter === 'completed' && status === 'completed') ||
        (currentFilter === 'failed' && (status === 'failed' || status === 'cancelled'));
      var visible = matchesText && matchesFilter;
      item.style.display = visible ? '' : 'none';
      if (visible) anyVisible = true;
    }});
    buttons.forEach(function(btn) {{
      btn.classList.toggle('active', btn.getAttribute('data-filter') === currentFilter);
    }});
    var noResults = document.getElementById('download-no-results');
    if (noResults) noResults.style.display = (query || currentFilter !== 'all') && !anyVisible ? 'block' : 'none';
  }}
  if (input) input.addEventListener('input', applyFilter);
  var clearBtn = document.querySelector('.search-clear');
  if (clearBtn) clearBtn.addEventListener('click', function() {{ if (input) {{ input.value = ''; applyFilter(); input.focus(); }} }});
  buttons.forEach(function(btn) {{
    btn.addEventListener('click', function(e) {{
      e.preventDefault();
      currentFilter = btn.getAttribute('data-filter');
      applyFilter();
    }});
  }});
}})();
</script>
</body>
</html>"#,
        theme_css, count, clearable_count_html, retry_failed_html, overall_progress_html, rows,
    )
}

/// Build the "Clear browsing data" page where users can selectively remove
/// history, downloads, bookmarks, and recently closed tabs.
#[rustfmt::skip]
pub fn build_clear_data_page(
    history: &[HistoryEntry],
    downloads: &[Download],
    bookmarks: &[Bookmark],
    closed_tabs: &[String],
    theme: &Theme,
    banner: Option<&str>,
) -> String {
    let theme_css = theme.css_variables();
    let history_count = history.len();
    let download_count = downloads.len();
    let bookmark_count = bookmarks.len();
    let closed_count = closed_tabs.len();
    let banner_html = banner
        .map(|b| {
            format!(
                r#"<p class="banner">{}</p>"#,
                html_escape(b)
            )
        })
        .unwrap_or_default();
    let range_options = [
        ("1", "Last hour"),
        ("24", "Last 24 hours"),
        ("168", "Last 7 days"),
        ("720", "Last 4 weeks"),
        ("all", "All time"),
    ];
    let range_select: String = range_options
        .iter()
        .map(|(value, label)| {
            let selected = if *value == "all" { " selected" } else { "" };
            format!(
                r#"<option value="{}"{}>{}</option>"#,
                html_escape(value),
                selected,
                html_escape(label)
            )
        })
        .collect();
    format!(
        r#"<!DOCTYPE html>
<html>
<head><title>Clear Browsing Data - Incognidium</title>
<style>
{theme_css}
body {{ font-family: system-ui, sans-serif; font-size: 16px; color: var(--fg); background: var(--bg); }}
.container {{ max-width: 560px; margin: 40px auto; padding: 24px; background: var(--container); border: 1px solid var(--border); border-radius: 8px; }}
h1 {{ font-size: 28px; margin-bottom: 8px; color: var(--fg); }}
.intro {{ color: var(--muted); margin-bottom: 24px; }}
.banner {{ border: 1px solid var(--accent); background: rgba(127, 127, 127, 0.12); color: var(--fg); padding: 10px 14px; border-radius: 6px; margin-bottom: 20px; }}
.form-row {{ display: flex; align-items: flex-start; gap: 12px; padding: 14px 0; border-bottom: 1px solid var(--border); }}
.form-row:last-of-type {{ border-bottom: none; }}
.form-row input[type="checkbox"] {{ margin-top: 3px; }}
.form-row label {{ flex: 1; }}
.row-title {{ display: block; font-weight: 500; color: var(--fg); }}
.row-meta {{ display: block; font-size: 13px; color: var(--muted); margin-top: 2px; }}
.range-select {{ margin-top: 8px; padding: 6px 10px; font-size: 14px; border: 1px solid var(--border); border-radius: 4px; background: var(--bg); color: var(--fg); }}
.actions {{ display: flex; gap: 12px; margin-top: 28px; }}
.btn {{ display: inline-block; padding: 8px 16px; font-size: 14px; border-radius: 4px; text-decoration: none; border: 1px solid var(--border); background: var(--container); color: var(--fg); cursor: pointer; }}
.btn:hover {{ background: var(--border); }}
.btn-primary {{ background: var(--accent); border-color: var(--accent); color: #fff; }}
.btn-primary:hover {{ filter: brightness(1.1); background: var(--accent); }}
.warning {{ color: var(--muted); font-size: 13px; margin-top: 16px; }}
</style>
</head>
<body>
<div class="container">
<h1>Clear browsing data</h1>
<p class="intro">Choose what data to remove from this browser.</p>
{banner_html}
<form method="GET" action="about:clear-data">
<input type="hidden" name="go" value="1">
<div class="form-row">
  <input type="checkbox" id="select-all">
  <label for="select-all">
    <span class="row-title">Select all</span>
  </label>
</div>
<div class="form-row">
  <input type="checkbox" id="history" name="history" value="1">
  <label for="history">
    <span class="row-title">Browsing history ({history_count} items)</span>
    <span class="row-meta">Sites you have visited while using this browser.</span>
    <select class="range-select" name="range">{range_select}</select>
  </label>
</div>
<div class="form-row">
  <input type="checkbox" id="downloads" name="downloads" value="1">
  <label for="downloads">
    <span class="row-title">Download history ({download_count} items)</span>
    <span class="row-meta">Files you have downloaded through this browser.</span>
  </label>
</div>
<div class="form-row">
  <input type="checkbox" id="bookmarks" name="bookmarks" value="1">
  <label for="bookmarks">
    <span class="row-title">Bookmarks ({bookmark_count} items)</span>
    <span class="row-meta">Pages you have saved to the bookmark bar and manager.</span>
  </label>
</div>
<div class="form-row">
  <input type="checkbox" id="closed" name="closed" value="1">
  <label for="closed">
    <span class="row-title">Recently closed tabs ({closed_count} items)</span>
    <span class="row-meta">Tabs you have closed during this session.</span>
  </label>
</div>
<div class="actions">
  <button class="btn btn-primary" type="submit">Clear data</button>
  <a class="btn" href="about:settings">Cancel</a>
</div>
<p class="warning">Deleted data cannot be recovered.</p>
</form>
</div>
<script>
(function(){{
  var selectAll = document.getElementById('select-all');
  var boxes = document.querySelectorAll('input[type="checkbox"]:not(#select-all)');
  if (!selectAll) return;
  selectAll.addEventListener('change', function() {{
    boxes.forEach(function(box) {{ box.checked = selectAll.checked; }});
  }});
  boxes.forEach(function(box) {{
    box.addEventListener('change', function() {{
      selectAll.checked = Array.prototype.every.call(boxes, function(b) {{ return b.checked; }});
    }});
  }});
}})();
</script>
</body>
</html>"#,
        theme_css = theme_css,
        banner_html = banner_html,
        history_count = history_count,
        download_count = download_count,
        bookmark_count = bookmark_count,
        closed_count = closed_count,
        range_select = range_select,
    )
}

#[rustfmt::skip]
fn status_badge(status: &DownloadStatus) -> String {
    let (label, style) = match status {
        DownloadStatus::Pending => ("Pending", r#"background: var(--border); color: var(--fg);"#),
        DownloadStatus::InProgress => ("Downloading", r#"background: var(--accent); color: #fff;"#),
        DownloadStatus::Done => ("Completed", r#"background: var(--accent); color: #fff;"#),
        DownloadStatus::Failed(_) => ("Failed", r#"background: #c0392b; color: #fff;"#),
        DownloadStatus::Cancelled => (
            "Cancelled",
            r#"background: var(--border); color: var(--fg);"#,
        ),
    };
    format!(
        r#"<span class="badge" style="{style}">{label}</span>"#,
        style = style,
        label = label
    )
}

fn download_size_line(d: &Download) -> String {
    let received = fmt_bytes(d.bytes_received);
    match d.total_bytes {
        Some(total) => {
            let total_str = fmt_bytes(total);
            if matches!(d.status, DownloadStatus::Done) {
                total_str
            } else {
                format!("{} of {}", received, total_str)
            }
        }
        None => received,
    }
}

#[rustfmt::skip]
fn progress_status_text(d: &Download) -> String {
    if let Some(total) = d.total_bytes {
        if total == 0 {
            return "0%".to_string();
        }
        format!("{}%", (d.bytes_received * 100) / total)
    } else {
        "Calculating size...".to_string()
    }
}

#[rustfmt::skip]
fn progress_bar(d: &Download) -> String {
    if !matches!(
        d.status,
        DownloadStatus::Pending | DownloadStatus::InProgress
    ) {
        return String::new();
    }
    let pct = d
        .total_bytes
        .map(|t| {
            if t == 0 {
                0
            } else {
                (d.bytes_received * 100) / t
            }
        })
        .unwrap_or(0);
    let label = progress_status_text(d);
    if d.total_bytes.is_some() {
        format!(
            r#"<div class="progress progress-track"><div class="bar progress-bar" style="width: {pct}%;"></div></div><div class="progress-label">{label}</div>"#,
            pct = pct,
            label = label
        )
    } else {
        format!(
            r#"<div class="progress progress-track"><div class="bar progress-bar bar-indeterminate"></div></div><div class="progress-label">{label}</div>"#,
            label = label
        )
    }
}

fn download_speed_line(d: &Download) -> String {
    if !matches!(
        d.status,
        DownloadStatus::InProgress | DownloadStatus::Pending
    ) {
        return String::new();
    }
    let elapsed = elapsed_since(d.start_time).as_secs_f64();
    if elapsed < 0.1 || d.bytes_received == 0 {
        return String::new();
    }
    let bytes_per_sec = d.bytes_received as f64 / elapsed;
    let speed = fmt_bytes_f(bytes_per_sec);
    let eta = match d.total_bytes {
        Some(total) if bytes_per_sec > 0.0 && d.bytes_received < total => {
            let remaining = (total - d.bytes_received) as f64 / bytes_per_sec;
            format!(" · {} remaining", fmt_duration(remaining))
        }
        _ => String::new(),
    };
    format!("{} / s{}", speed, eta)
}

#[rustfmt::skip]
fn download_actions(idx: usize, d: &Download) -> String {
    let mut actions = Vec::new();
    match d.status {
        DownloadStatus::Pending | DownloadStatus::InProgress => {
            actions.push(format!(
                r#"<a class="btn" href="about:downloads?cancel={}">Cancel</a>"#,
                idx
            ));
        }
        DownloadStatus::Failed(_) | DownloadStatus::Cancelled => {
            actions.push(format!(
                r#"<a class="btn btn-primary" href="about:downloads?retry={}">Retry</a>"#,
                idx
            ));
        }
        DownloadStatus::Done => {}
    }
    actions.push(format!(
        r#"<a class="btn" href="about:downloads?remove={}" onclick="return confirm('Are you sure you want to remove this download from the list?')">Remove</a>"#,
        idx
    ));
    if matches!(d.status, DownloadStatus::Done) {
        actions.push(format!(
            r#"<a class="btn" href="about:downloads?open={}">Open file</a>"#,
            idx
        ));
        actions.push(format!(
            r#"<a class="btn" href="about:downloads?show={}">Show in folder</a>"#,
            idx
        ));
        actions.push(format!(
            r#"<a class="btn" href="about:downloads?copy_url={}">Copy URL</a>"#,
            idx
        ));
    }
    actions.join("\n")
}

fn fmt_duration(seconds: f64) -> String {
    if seconds.is_infinite() || seconds.is_nan() || seconds < 0.0 {
        return "unknown".to_string();
    }
    let secs = seconds as u64;
    if secs < 60 {
        return format!("{}s", secs);
    }
    let minutes = secs / 60;
    let rem_secs = secs % 60;
    if minutes < 60 {
        return format!("{}m {}s", minutes, rem_secs);
    }
    let hours = minutes / 60;
    let rem_minutes = minutes % 60;
    if hours < 24 {
        return format!("{}h {}m", hours, rem_minutes);
    }
    let days = hours / 24;
    let rem_hours = hours % 24;
    format!("{}d {}h", days, rem_hours)
}

fn fmt_bytes_f(n: f64) -> String {
    if n < 1024.0 {
        format!("{:.0} B", n)
    } else if n < 1024.0 * 1024.0 {
        format!("{:.1} KB", n / 1024.0)
    } else if n < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} MB", n / (1024.0 * 1024.0))
    } else {
        format!("{:.1} GB", n / (1024.0 * 1024.0 * 1024.0))
    }
}

fn format_elapsed(start: u64) -> String {
    let elapsed = elapsed_since(start);
    let secs = elapsed.as_secs();
    let minutes = secs / 60;
    let hours = minutes / 60;
    let days = hours / 24;
    if days > 0 {
        format!("{}d {}h ago", days, hours % 24)
    } else if hours > 0 {
        format!("{}h {}m ago", hours, minutes % 60)
    } else if minutes > 0 {
        format!("{}m {}s ago", minutes, secs % 60)
    } else {
        format!("{}s ago", secs)
    }
}

fn fmt_bytes(n: usize) -> String {
    if n < 1024 {
        format!("{} B", n)
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else if n < 1024 * 1024 * 1024 {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1} GB", n as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::is_download_url;

    #[test]
    fn toolbar_button_hit_test() {
        let top = crate::MENU_BAR_HEIGHT as f32 + crate::BTN_Y;
        let y = top + crate::BTN_SIZE * 0.5;
        assert_eq!(
            ToolbarButton::from_point(6.0 + 2.0, y),
            Some(ToolbarButton::Back)
        );
        assert_eq!(
            ToolbarButton::from_point(40.0 + 2.0, y),
            Some(ToolbarButton::Forward)
        );
        assert_eq!(
            ToolbarButton::from_point(108.0 + 2.0, y),
            Some(ToolbarButton::Home)
        );
        assert_eq!(ToolbarButton::from_point(6.0 + 2.0, y - 100.0), None);
    }

    #[test]
    fn download_url_detection() {
        assert!(is_download_url("https://example.com/file.pdf"));
        assert!(is_download_url("/archive.zip"));
        assert!(is_download_url("image.PNG?w=200"));
        assert!(!is_download_url("/about"));
        assert!(!is_download_url("https://example.com/page.html"));
    }

    #[test]
    fn sanitize_filename_keeps_safe_chars() {
        assert_eq!(sanitize_filename("my-file.pdf"), "my-file.pdf");
        assert_eq!(sanitize_filename("a/b\\\\c.txt"), "a_b__c.txt");
        assert_eq!(sanitize_filename("  "), "download");
    }

    #[test]
    fn unique_path_deduplicates() {
        let dir = std::env::temp_dir();
        let base = format!(
            "incognidium_ui_test_{}",
            std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos()
        );
        let dir = dir.join(base);
        std::fs::create_dir_all(&dir).unwrap();
        let name = "file.txt";
        let p1 = unique_path(&dir, name);
        std::fs::write(&p1, "x").unwrap();
        let p2 = unique_path(&dir, name);
        assert_ne!(p1, p2);
        assert!(p2
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("file ("));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fmt_bytes_scales() {
        assert_eq!(fmt_bytes(512), "512 B");
        assert!(fmt_bytes(2048).starts_with("2.0 KB"));
        assert!(fmt_bytes(2 * 1024 * 1024).starts_with("2.0 MB"));
        assert!(fmt_bytes(3 * 1024 * 1024 * 1024).starts_with("3.0 GB"));
    }

    #[test]
    fn selection_rect_and_text() {
        let mut sel = TextSelection::new();
        sel.begin(10.0, 10.0);
        sel.drag(50.0, 30.0);
        assert_eq!(sel.rect(), Some((10.0, 10.0, 40.0, 20.0)));

        let boxes = vec![
            FlatBox {
                text: Some("hello".to_string()),
                x: 15.0,
                y: 15.0,
                width: 20.0,
                height: 10.0,
                ..Default::default()
            },
            FlatBox {
                text: Some("world".to_string()),
                x: 100.0,
                y: 15.0,
                width: 20.0,
                height: 10.0,
                ..Default::default()
            },
        ];
        assert_eq!(sel.collect_text(&boxes), "hello");
    }

    #[test]
    fn downloads_page_renders_statuses_and_actions() {
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        let theme = Theme::light();
        let items = vec![
            Download {
                id: 1,
                url: "https://example.com/file.zip".to_string(),
                filename: "file.zip".to_string(),
                path: std::path::PathBuf::from("/tmp/file.zip"),
                status: DownloadStatus::Done,
                bytes_received: 1024 * 1024 * 5,
                total_bytes: Some(1024 * 1024 * 5),
                start_time: system_time_secs(),
                cancel: Arc::new(AtomicBool::new(false)),
            },
            Download {
                id: 2,
                url: "https://example.com/big.iso".to_string(),
                filename: "big.iso".to_string(),
                path: std::path::PathBuf::from("/tmp/big.iso"),
                status: DownloadStatus::InProgress,
                bytes_received: 1024 * 1024 * 50,
                total_bytes: Some(1024 * 1024 * 100),
                start_time: system_time_secs(),
                cancel: Arc::new(AtomicBool::new(false)),
            },
            Download {
                id: 3,
                url: "https://example.com/missing.txt".to_string(),
                filename: "missing.txt".to_string(),
                path: std::path::PathBuf::from("/tmp/missing.txt"),
                status: DownloadStatus::Failed("404".to_string()),
                bytes_received: 0,
                total_bytes: None,
                start_time: system_time_secs(),
                cancel: Arc::new(AtomicBool::new(false)),
            },
            Download {
                id: 4,
                url: "https://example.com/huge.bin".to_string(),
                filename: "huge.bin".to_string(),
                path: std::path::PathBuf::from("/tmp/huge.bin"),
                status: DownloadStatus::Cancelled,
                bytes_received: 1024 * 1024,
                total_bytes: None,
                start_time: system_time_secs(),
                cancel: Arc::new(AtomicBool::new(false)),
            },
        ];
        let html = build_downloads_page(&items, &theme);
        assert!(html.contains("Completed"), "missing completed badge");
        assert!(html.contains("Downloading"), "missing downloading badge");
        assert!(html.contains("Failed"), "missing failed badge");
        assert!(html.contains("Cancelled"), "missing cancelled badge");
        assert!(html.contains("Open file"), "missing open file action");
        assert!(html.contains("Cancel"), "missing cancel action");
        assert!(html.contains("Retry"), "missing retry action");
        assert!(html.contains("Remove"), "missing remove action");
        assert!(html.contains("5.0 MB"), "missing formatted size");
        assert!(html.contains("progress"), "missing progress element");
        assert!(
            html.contains("Clear completed"),
            "missing clear completed button"
        );
        assert!(html.contains("Clear all"), "missing clear all button");
        assert!(html.contains("clear-count"), "missing clearable count");
    }

    #[test]
    fn download_manager_clear_all_keeps_active() {
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        let mut mgr = DownloadManager::new();
        let ids = vec![
            mgr.start("https://example.com/a.zip", None, "", None),
            mgr.start("https://example.com/b.zip", None, "", None),
            mgr.start("https://example.com/c.zip", None, "", None),
            mgr.start("https://example.com/d.zip", None, "", None),
        ];
        // Simulate statuses by mutating items directly (handles are not joined here).
        {
            let items = mgr.items_mut();
            items[0].status = DownloadStatus::Done;
            items[1].status = DownloadStatus::Failed("404".to_string());
            items[2].status = DownloadStatus::Cancelled;
            // items[3] stays Pending
        }
        mgr.clear_all();
        assert_eq!(mgr.items().len(), 1);
        assert_eq!(mgr.items()[0].id, ids[3]);
    }
}
