use athena_types::CliConfig;
use ratatui::style::{Color, Modifier, Style};

/// Centralized Odyssey cream + green palette for the Athena TUI cockpit.
/// Supports `"odyssey"` (default, cream + botanical green on dark),
/// `"odyssey-light"` (parchment cream canvas + forest green ink), `"ansi"` (16-color fallback),
/// and `NO_COLOR`.
#[derive(Debug, Clone)]
pub struct Theme {
    pub bg_canvas: Color,
    pub bg_surface: Color,
    pub bg_selected: Color,
    pub fg_primary: Color,
    pub fg_strong: Color,
    pub fg_muted: Color,
    pub fg_subtle: Color,
    pub accent: Color,
    pub accent_soft: Color,
    pub border: Color,
    pub success: Color,
    pub error: Color,
    pub warn: Color,
    pub overlay_bg: Color,
    pub kw: Color,
    pub str_lit: Color,
    pub num_lit: Color,
    pub comment: Color,
    pub no_color: bool,
}

impl Default for Theme {
    fn default() -> Self {
        Self::odyssey()
    }
}

impl Theme {
    pub fn from_config(cli: &CliConfig) -> Self {
        let no_color = std::env::var_os("NO_COLOR").is_some();
        Self::from_config_with_no_color(cli, no_color)
    }

    pub fn from_config_with_no_color(cli: &CliConfig, no_color: bool) -> Self {
        if no_color {
            return Self::no_color();
        }
        let mut theme = match cli.theme.trim().to_ascii_lowercase().as_str() {
            "odyssey-light" | "odyssey_light" | "light" | "cream" => Self::odyssey_light(),
            "ansi" | "16" | "basic" => Self::ansi(),
            _ => Self::odyssey(),
        };
        if let Some(c) = cli.colors.accent.as_deref().and_then(parse_hex_color) {
            theme.accent = c;
        }
        if let Some(c) = cli.colors.cream.as_deref().and_then(parse_hex_color) {
            theme.fg_primary = c;
            theme.accent_soft = c;
        }
        if let Some(c) = cli.colors.bg.as_deref().and_then(parse_hex_color) {
            theme.bg_canvas = c;
        }
        if let Some(c) = cli.colors.surface.as_deref().and_then(parse_hex_color) {
            theme.bg_surface = c;
            theme.overlay_bg = c;
        }
        theme
    }

    #[allow(dead_code)]
    pub fn from_name(name: &str) -> Self {
        let cfg = CliConfig {
            theme: name.to_string(),
            ..CliConfig::default()
        };
        Self::from_config(&cfg)
    }

    /// Warm cream foreground + botanical green accents on dark terminals.
    pub fn odyssey() -> Self {
        Self {
            bg_canvas: Color::Reset,
            bg_surface: Color::Rgb(26, 34, 29),     // #1A221D
            bg_selected: Color::Rgb(34, 48, 40),    // #223028
            fg_primary: Color::Rgb(243, 238, 226),  // #F3EEE2
            fg_strong: Color::Rgb(250, 246, 236),   // #FAF6EC
            fg_muted: Color::Rgb(151, 163, 154),    // #97A39A
            fg_subtle: Color::Rgb(99, 114, 104),    // #637268
            accent: Color::Rgb(79, 169, 122),       // #4FA97A
            accent_soft: Color::Rgb(232, 223, 200), // #E8DFC8
            border: Color::Rgb(43, 55, 48),         // #2B3730
            success: Color::Rgb(90, 196, 138),      // #5AC48A
            error: Color::Rgb(217, 119, 108),       // #D9776C
            warn: Color::Rgb(217, 180, 103),        // #D9B467
            overlay_bg: Color::Rgb(20, 27, 23),     // #141B17
            kw: Color::Rgb(79, 169, 122),           // #4FA97A
            str_lit: Color::Rgb(217, 180, 103),     // #D9B467
            num_lit: Color::Rgb(232, 223, 200),     // #E8DFC8
            comment: Color::Rgb(99, 114, 104),      // #637268
            no_color: false,
        }
    }

    /// Warm parchment cream paper canvas + deep forest green ink.
    pub fn odyssey_light() -> Self {
        Self {
            bg_canvas: Color::Rgb(246, 242, 233),   // #F6F2E9
            bg_surface: Color::Rgb(237, 231, 218),  // #EDE7DA
            bg_selected: Color::Rgb(220, 231, 223), // #DCE7DF
            fg_primary: Color::Rgb(27, 36, 30),     // #1B241E
            fg_strong: Color::Rgb(19, 28, 22),      // #131C16
            fg_muted: Color::Rgb(95, 107, 98),      // #5F6B62
            fg_subtle: Color::Rgb(138, 145, 136),   // #8A9188
            accent: Color::Rgb(27, 107, 69),        // #1B6B45
            accent_soft: Color::Rgb(38, 83, 61),    // #26533D
            border: Color::Rgb(214, 206, 192),      // #D6CEC0
            success: Color::Rgb(22, 101, 52),       // #166534
            error: Color::Rgb(166, 58, 50),         // #A63A32
            warn: Color::Rgb(143, 101, 22),         // #8F6516
            overlay_bg: Color::Rgb(241, 236, 224),  // #F1ECE0
            kw: Color::Rgb(27, 107, 69),            // #1B6B45
            str_lit: Color::Rgb(143, 101, 22),      // #8F6516
            num_lit: Color::Rgb(38, 83, 61),        // #26533D
            comment: Color::Rgb(138, 145, 136),     // #8A9188
            no_color: false,
        }
    }

    /// Clean 16-color fallback for terminals without TrueColor.
    pub fn ansi() -> Self {
        Self {
            bg_canvas: Color::Reset,
            bg_surface: Color::Reset,
            bg_selected: Color::DarkGray,
            fg_primary: Color::White,
            fg_strong: Color::White,
            fg_muted: Color::DarkGray,
            fg_subtle: Color::DarkGray,
            accent: Color::Green,
            accent_soft: Color::White,
            border: Color::DarkGray,
            success: Color::Green,
            error: Color::Red,
            warn: Color::Yellow,
            overlay_bg: Color::Reset,
            kw: Color::Green,
            str_lit: Color::Yellow,
            num_lit: Color::White,
            comment: Color::DarkGray,
            no_color: false,
        }
    }

    /// Completely unstyled theme used when `NO_COLOR` is set.
    pub fn no_color() -> Self {
        Self {
            bg_canvas: Color::Reset,
            bg_surface: Color::Reset,
            bg_selected: Color::Reset,
            fg_primary: Color::Reset,
            fg_strong: Color::Reset,
            fg_muted: Color::Reset,
            fg_subtle: Color::Reset,
            accent: Color::Reset,
            accent_soft: Color::Reset,
            border: Color::Reset,
            success: Color::Reset,
            error: Color::Reset,
            warn: Color::Reset,
            overlay_bg: Color::Reset,
            kw: Color::Reset,
            str_lit: Color::Reset,
            num_lit: Color::Reset,
            comment: Color::Reset,
            no_color: true,
        }
    }

    pub fn has_opaque_canvas(&self) -> bool {
        !self.no_color && self.bg_canvas != Color::Reset
    }

    pub fn canvas(&self) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default().bg(self.bg_canvas).fg(self.fg_primary)
        }
    }

    pub fn strong_bold(&self) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default()
                .fg(self.fg_strong)
                .add_modifier(Modifier::BOLD)
        }
    }

    pub fn brand_bold(&self) -> Style {
        self.accent_bold()
    }

    pub fn accent_bold(&self) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default()
                .fg(self.accent)
                .add_modifier(Modifier::BOLD)
        }
    }

    pub fn accent_soft(&self) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default().fg(self.accent_soft)
        }
    }

    pub fn accent_soft_bold(&self) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default()
                .fg(self.accent_soft)
                .add_modifier(Modifier::BOLD)
        }
    }

    pub fn muted(&self) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default().fg(self.fg_muted)
        }
    }

    pub fn subtle(&self) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default().fg(self.fg_subtle)
        }
    }

    pub fn text(&self) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default().fg(self.fg_primary)
        }
    }

    pub fn border(&self) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default().fg(self.border)
        }
    }

    pub fn border_focus(&self) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default().fg(self.accent)
        }
    }

    pub fn pill(&self) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default().fg(self.accent_soft).bg(self.bg_surface)
        }
    }

    pub fn success(&self) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default().fg(self.success)
        }
    }

    pub fn warning(&self) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default().fg(self.warn)
        }
    }

    pub fn error(&self) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default().fg(self.error)
        }
    }

    pub fn surface_bg(&self) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default().bg(self.bg_surface)
        }
    }

    pub fn selected_bg(&self) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default().bg(self.bg_selected)
        }
    }

    pub fn user_surface(&self) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default().fg(self.fg_primary).bg(self.bg_surface)
        }
    }

    pub fn user_bar(&self) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default()
                .fg(self.accent)
                .bg(self.bg_surface)
                .add_modifier(Modifier::BOLD)
        }
    }

    pub fn user_label(&self) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default()
                .fg(self.accent)
                .bg(self.bg_surface)
                .add_modifier(Modifier::BOLD)
        }
    }

    pub fn user_muted(&self) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default().fg(self.fg_muted).bg(self.bg_surface)
        }
    }
}

/// Parses `#RRGGBB` or `RRGGBB` into a `ratatui::style::Color::Rgb`.
/// Returns `None` gracefully on invalid lengths or non-hex digits.
pub fn parse_hex_color(raw: &str) -> Option<Color> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(Color::Rgb(r, g, b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use athena_types::CliColorsConfig;

    #[test]
    fn from_config_loads_odyssey_light_ansi_and_no_color() {
        let odyssey = Theme::from_config_with_no_color(&CliConfig::default(), false);
        assert_eq!(odyssey.bg_canvas, Color::Reset);
        assert_eq!(odyssey.accent, Color::Rgb(79, 169, 122));
        assert_eq!(odyssey.fg_primary, Color::Rgb(243, 238, 226));
        assert!(!odyssey.no_color);

        let light_cfg = CliConfig {
            theme: "odyssey-light".to_string(),
            ..CliConfig::default()
        };
        let light = Theme::from_config_with_no_color(&light_cfg, false);
        assert_eq!(light.bg_canvas, Color::Rgb(246, 242, 233));
        assert_eq!(light.accent, Color::Rgb(27, 107, 69));
        assert_eq!(light.fg_primary, Color::Rgb(27, 36, 30));

        let ansi_cfg = CliConfig {
            theme: "ansi".to_string(),
            ..CliConfig::default()
        };
        let ansi = Theme::from_config_with_no_color(&ansi_cfg, false);
        assert_eq!(ansi.accent, Color::Green);
        assert_eq!(ansi.fg_primary, Color::White);
        assert_eq!(ansi.error, Color::Red);

        let plain = Theme::from_config_with_no_color(&light_cfg, true);
        assert!(plain.no_color);
        assert_eq!(plain.accent_bold(), Style::default());
        assert_eq!(plain.canvas(), Style::default());
    }

    #[test]
    fn custom_hex_overrides_apply_and_invalid_hex_falls_back_gracefully() {
        let cfg = CliConfig {
            theme: "odyssey".to_string(),
            colors: CliColorsConfig {
                accent: Some("#112233".to_string()),
                cream: Some("ABCDEF".to_string()),
                bg: Some("#0A0B0C".to_string()),
                surface: Some("invalid-hex".to_string()),
            },
            ..CliConfig::default()
        };
        let theme = Theme::from_config_with_no_color(&cfg, false);
        assert_eq!(theme.accent, Color::Rgb(0x11, 0x22, 0x33));
        assert_eq!(theme.fg_primary, Color::Rgb(0xAB, 0xCD, 0xEF));
        assert_eq!(theme.accent_soft, Color::Rgb(0xAB, 0xCD, 0xEF));
        assert_eq!(theme.bg_canvas, Color::Rgb(0x0A, 0x0B, 0x0C));
        // Invalid hex leaves default Odyssey surface unchanged.
        assert_eq!(theme.bg_surface, Color::Rgb(26, 34, 29));

        assert_eq!(parse_hex_color("#123"), None);
        assert_eq!(parse_hex_color("ZZZZZZ"), None);
        assert_eq!(parse_hex_color("#4FA97A"), Some(Color::Rgb(79, 169, 122)));
    }
}
