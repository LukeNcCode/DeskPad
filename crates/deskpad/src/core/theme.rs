use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

use crate::features::dock::config::{DockThemeMode, ThemeMode};
use crate::graphics::renderer::rgba;

/// Hysteresis thresholds so bright/dark wallpaper transitions never flicker the Top Menu Bar.
pub const TOPBAR_LUMA_TO_LIGHT: f32 = 0.64;
pub const TOPBAR_LUMA_TO_DARK: f32 = 0.52;

/// Calibrated macOS-style color palette for real-time DWM Acrylic panels & context menus.
#[derive(Debug, Clone, Copy)]
pub struct PanelPalette {
    /// `0xAA_BBGGRR` tint passed to `SetWindowCompositionAttribute(ACCENT_ENABLE_ACRYLICBLURBEHIND)`.
    pub dwm_acrylic_tint: u32,
    pub dwm_dark_attr: i32,
    pub text_primary: D2D1_COLOR_F,
    pub text_muted: D2D1_COLOR_F,
    pub divider: D2D1_COLOR_F,
    pub border_outer: D2D1_COLOR_F,
    pub row_hover: D2D1_COLOR_F,
    pub row_active_bg: D2D1_COLOR_F,
    pub row_active_border: D2D1_COLOR_F,
    pub toggle_off_bg: D2D1_COLOR_F,
    pub accent: D2D1_COLOR_F,
    pub green: D2D1_COLOR_F,
    pub green_soft: D2D1_COLOR_F,
    pub amber: D2D1_COLOR_F,
    pub danger: D2D1_COLOR_F,
    pub danger_bg: D2D1_COLOR_F,
    pub input_bg: D2D1_COLOR_F,
    pub input_border: D2D1_COLOR_F,
}

impl PanelPalette {
    pub fn dark() -> Self {
        Self {
            // Airy crystal obsidian real-time Acrylic (0x44_BBGGRR -> transparent & readable)
            dwm_acrylic_tint: 0x441C_1510,
            dwm_dark_attr: 1,
            text_primary: rgba(1.0, 1.0, 1.0, 0.96),
            text_muted: rgba(0.74, 0.80, 0.88, 0.56),
            divider: rgba(1.0, 1.0, 1.0, 0.11),
            border_outer: rgba(1.0, 1.0, 1.0, 0.18),
            row_hover: rgba(1.0, 1.0, 1.0, 0.11),
            row_active_bg: rgba(0.28, 0.66, 1.0, 0.22),
            row_active_border: rgba(0.45, 0.78, 1.0, 0.48),
            toggle_off_bg: rgba(1.0, 1.0, 1.0, 0.22),
            accent: rgba(0.32, 0.72, 1.0, 0.98),
            green: rgba(0.26, 0.86, 0.54, 0.96),
            green_soft: rgba(0.22, 0.82, 0.48, 0.22),
            amber: rgba(1.0, 0.78, 0.32, 0.96),
            danger: rgba(1.0, 0.42, 0.44, 0.98),
            danger_bg: rgba(0.95, 0.26, 0.28, 0.22),
            input_bg: rgba(0.06, 0.08, 0.12, 0.54),
            input_border: rgba(0.46, 0.78, 1.0, 0.55),
        }
    }

    pub fn light() -> Self {
        Self {
            // Frosted pearl milk-glass real-time Acrylic (0xB8_BBGGRR: B=F8, G=F5, R=F2)
            dwm_acrylic_tint: 0xB8F8_F5F2,
            dwm_dark_attr: 0,
            text_primary: rgba(0.08, 0.10, 0.14, 0.96),
            text_muted: rgba(0.34, 0.38, 0.46, 0.68),
            divider: rgba(0.08, 0.10, 0.16, 0.12),
            border_outer: rgba(0.08, 0.10, 0.16, 0.16),
            row_hover: rgba(0.06, 0.10, 0.18, 0.085),
            row_active_bg: rgba(0.10, 0.48, 0.96, 0.15),
            row_active_border: rgba(0.10, 0.48, 0.96, 0.42),
            toggle_off_bg: rgba(0.08, 0.12, 0.20, 0.22),
            accent: rgba(0.08, 0.46, 0.95, 0.98),
            green: rgba(0.10, 0.64, 0.34, 0.98),
            green_soft: rgba(0.12, 0.68, 0.36, 0.16),
            amber: rgba(0.84, 0.52, 0.04, 0.98),
            danger: rgba(0.84, 0.16, 0.18, 0.98),
            danger_bg: rgba(0.90, 0.18, 0.20, 0.13),
            input_bg: rgba(1.0, 1.0, 1.0, 0.78),
            input_border: rgba(0.08, 0.48, 0.96, 0.56),
        }
    }

    pub fn for_light(is_light: bool) -> Self {
        if is_light {
            Self::light()
        } else {
            Self::dark()
        }
    }
}

/// Resolves whether Acrylic Flyouts & Context Menus should render in Light Pearl mode.
pub fn resolve_panel_is_light(mode: ThemeMode, system_uses_light: bool) -> bool {
    match mode {
        ThemeMode::Auto => system_uses_light,
        ThemeMode::Dark => false,
        ThemeMode::Light => true,
    }
}

/// Resolves whether the bottom Liquid Glass Dock should render in Obsidian Smoked Dark Glass.
/// - `DockThemeMode::Dark`: always dark obsidian smoked glass.
/// - `DockThemeMode::Light`: always crystal-clear transparent glass.
/// - `DockThemeMode::Auto`: follows global `ThemeMode` (and Windows dark mode when `ThemeMode::Auto`).
pub fn resolve_dock_is_dark(
    dock_mode: DockThemeMode,
    global_mode: ThemeMode,
    system_uses_light: bool,
) -> bool {
    match dock_mode {
        DockThemeMode::Dark => true,
        DockThemeMode::Light => false,
        DockThemeMode::Auto => !resolve_panel_is_light(global_mode, system_uses_light),
    }
}

/// Resolves whether the Top Menu Bar should use Light Glass + Dark Ink based on user mode,
/// live top-edge luminance (`0.0..=1.0`), and hysteresis to prevent oscillation on mid-tone wallpapers.
pub fn resolve_topbar_is_light(
    mode: ThemeMode,
    prev_light: bool,
    top_strip_luma: Option<f32>,
    system_uses_light: bool,
) -> bool {
    match mode {
        ThemeMode::Dark => false,
        ThemeMode::Light => true,
        ThemeMode::Auto => match top_strip_luma {
            Some(luma) => {
                if prev_light {
                    luma >= TOPBAR_LUMA_TO_DARK
                } else {
                    luma > TOPBAR_LUMA_TO_LIGHT
                }
            }
            None => system_uses_light,
        },
    }
}

/// Linearly interpolates two Direct2D colors (used by TopBar smooth dark↔light spring transitions).
#[inline]
pub fn lerp_rgba(dark: D2D1_COLOR_F, light: D2D1_COLOR_F, t: f32) -> D2D1_COLOR_F {
    let k = t.clamp(0.0, 1.0);
    D2D1_COLOR_F {
        r: dark.r + (light.r - dark.r) * k,
        g: dark.g + (light.g - dark.g) * k,
        b: dark.b + (light.b - dark.b) * k,
        a: dark.a + (light.a - dark.a) * k,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topbar_auto_theme_hysteresis_prevents_flicker() {
        // Starts dark; mid-gray 0.58 stays dark (below 0.64)
        assert!(!resolve_topbar_is_light(ThemeMode::Auto, false, Some(0.58), false));
        // Bright white webpage 0.90 switches to light glass + dark ink
        assert!(resolve_topbar_is_light(ThemeMode::Auto, false, Some(0.90), false));
        // Still light at 0.58 (above 0.52 hysteresis floor)
        assert!(resolve_topbar_is_light(ThemeMode::Auto, true, Some(0.58), false));
        // Drops to dark below 0.52
        assert!(!resolve_topbar_is_light(ThemeMode::Auto, true, Some(0.45), true));
        // Explicit overrides ignore luma
        assert!(!resolve_topbar_is_light(ThemeMode::Dark, true, Some(0.99), true));
        assert!(resolve_topbar_is_light(ThemeMode::Light, false, Some(0.02), false));
    }

    #[test]
    fn panel_theme_follows_mode_or_windows_setting() {
        assert!(!resolve_panel_is_light(ThemeMode::Auto, false));
        assert!(resolve_panel_is_light(ThemeMode::Auto, true));
        assert!(!resolve_panel_is_light(ThemeMode::Dark, true));
        assert!(resolve_panel_is_light(ThemeMode::Light, false));
    }

    #[test]
    fn dock_theme_follows_global_appearance_and_supports_explicit_overrides() {
        // Auto Dock mode follows global ThemeMode + Windows dark/light setting
        assert!(resolve_dock_is_dark(DockThemeMode::Auto, ThemeMode::Auto, false));
        assert!(!resolve_dock_is_dark(DockThemeMode::Auto, ThemeMode::Auto, true));
        assert!(resolve_dock_is_dark(DockThemeMode::Auto, ThemeMode::Dark, true));
        assert!(!resolve_dock_is_dark(DockThemeMode::Auto, ThemeMode::Light, false));
        // Explicit Dock overrides ignore global ThemeMode and Windows setting
        assert!(resolve_dock_is_dark(DockThemeMode::Dark, ThemeMode::Light, true));
        assert!(resolve_dock_is_dark(DockThemeMode::Dark, ThemeMode::Auto, true));
        assert!(!resolve_dock_is_dark(DockThemeMode::Light, ThemeMode::Dark, false));
        assert!(!resolve_dock_is_dark(DockThemeMode::Light, ThemeMode::Auto, false));
    }
}
