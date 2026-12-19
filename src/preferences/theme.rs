//! HiyoDyna palette projected onto the GPUI Kit theme.

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{App, Hsla, px, rgb};

use crate::settings::AccentPreset;

/// Converts a HiyoDyna `[B, G, R]` token into a theme color.
fn color([b, g, r]: [u8; 3]) -> Hsla {
    rgb(u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)).into()
}

pub(crate) fn install(cx: &mut App) {
    // Load the dark preset first: switching mode replaces colors.
    Theme::change(ThemeMode::Dark, None, cx);
    Theme::update(cx, |theme| {
        theme.font_size = px(13.0);
        theme.radius = px(10.0);
        theme.radius_lg = px(14.0);
        let colors = &mut theme.colors;
        colors.background = color(crate::theme::BG);
        colors.foreground = color(crate::theme::TEXT);
        colors.border = color(crate::theme::BORDER);
        colors.accent = color(crate::theme::SURFACE_RAISED);
        colors.accent_foreground = color(crate::theme::TEXT);
        colors.muted = color(crate::theme::SURFACE);
        colors.muted_foreground = color(crate::theme::MUTED);
        colors.secondary = color(crate::theme::SURFACE_RAISED);
        colors.secondary_foreground = color(crate::theme::TEXT);
        colors.popover = color(crate::theme::SURFACE);
        colors.popover_foreground = color(crate::theme::TEXT);
        colors.danger = color(crate::theme::DANGER);
        colors.success = color(crate::theme::SUCCESS);
        colors.warning = color(crate::theme::WARNING);
        colors.info = color(crate::theme::AMBER);
    });
    apply_accent(AccentPreset::Ice, cx);
}

thread_local! {
    /// The accent currently applied, so syncing settings does not refresh
    /// every window on each unrelated change.
    static ACCENT: std::cell::Cell<Option<[u8; 3]>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn apply_accent(accent: AccentPreset, cx: &mut App) {
    apply_accent_color(accent.bgra(), cx);
}

/// Repaints the UI in the Island's accent after it changes.
pub(crate) fn apply_accent_color(accent: [u8; 3], cx: &mut App) {
    if ACCENT.with(|current| current.replace(Some(accent))) == Some(accent) {
        return;
    }
    let tint = color(accent);
    Theme::update(cx, |theme| {
        theme.colors.primary = tint;
        theme.colors.primary_foreground = color(crate::theme::BG);
        theme.colors.primary_hover = color(crate::theme::mix(accent, crate::theme::TEXT, 0.2));
        theme.colors.ring = tint;
    });
}
