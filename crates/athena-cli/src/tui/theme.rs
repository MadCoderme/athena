use ratatui::style::{Color, Modifier, Style};

/// Cohesive, calm engineering palette for the Athena V6 TUI cockpit.
/// Supports `"dark"` (default RGB), `"light"`, and `"ansi"` (16-color fallback).
#[derive(Debug, Clone)]
pub struct Theme {
    pub brand: Color,
    pub accent: Color,
    pub text: Color,
    pub muted: Color,
    pub border: Color,
    pub border_focus: Color,
    pub success: Color,
    pub warning: Color,
    pub error: Color,
    pub pill_bg: Color,
    pub pill_fg: Color,
    pub select_bg: Color,
    pub overlay_bg: Color,
    pub user_bg: Color,
    pub kw: Color,
    pub str_lit: Color,
    pub num_lit: Color,
    pub comment: Color,
}

impl Default for Theme {
    fn default() -> Self {
        Self::dark()
    }
}

impl Theme {
    pub fn from_name(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "light" => Self::light(),
            "ansi" | "16" | "basic" => Self::ansi(),
            _ => Self::dark(),
        }
    }

    pub fn dark() -> Self {
        Self {
            brand: Color::Rgb(122, 162, 247),       // #7AA2F7
            accent: Color::Rgb(56, 189, 248),       // #38BDF8
            text: Color::Rgb(226, 232, 240),        // #E2E8F0
            muted: Color::Rgb(100, 116, 139),       // #64748B
            border: Color::Rgb(65, 72, 104),        // #414868
            border_focus: Color::Rgb(56, 189, 248), // #38BDF8
            success: Color::Rgb(74, 222, 128),      // #4ADE80
            warning: Color::Rgb(251, 191, 36),      // #FBBF24
            error: Color::Rgb(248, 113, 113),       // #F87171
            pill_bg: Color::Rgb(36, 42, 58),        // dark slate pill
            pill_fg: Color::Rgb(125, 211, 252),     // soft cyan
            select_bg: Color::Rgb(38, 48, 72),      // highlighted row
            overlay_bg: Color::Rgb(20, 24, 34),     // popup surface
            user_bg: Color::Rgb(27, 34, 51),        // #1B2233 subtle user anchor tint
            kw: Color::Rgb(192, 132, 252),          // soft violet
            str_lit: Color::Rgb(134, 239, 172),     // soft green
            num_lit: Color::Rgb(253, 224, 71),      // soft yellow
            comment: Color::Rgb(100, 116, 139),     // muted slate
        }
    }

    pub fn light() -> Self {
        Self {
            brand: Color::Rgb(37, 99, 235),
            accent: Color::Rgb(2, 132, 199),
            text: Color::Rgb(15, 23, 42),
            muted: Color::Rgb(100, 116, 139),
            border: Color::Rgb(203, 213, 225),
            border_focus: Color::Rgb(2, 132, 199),
            success: Color::Rgb(22, 163, 74),
            warning: Color::Rgb(217, 119, 6),
            error: Color::Rgb(220, 38, 38),
            pill_bg: Color::Rgb(226, 232, 240),
            pill_fg: Color::Rgb(3, 105, 161),
            select_bg: Color::Rgb(219, 234, 254),
            overlay_bg: Color::Rgb(248, 250, 252),
            user_bg: Color::Rgb(239, 246, 255),
            kw: Color::Rgb(126, 34, 206),
            str_lit: Color::Rgb(21, 128, 61),
            num_lit: Color::Rgb(161, 98, 7),
            comment: Color::Rgb(100, 116, 139),
        }
    }

    pub fn ansi() -> Self {
        Self {
            brand: Color::Blue,
            accent: Color::Cyan,
            text: Color::Reset,
            muted: Color::DarkGray,
            border: Color::DarkGray,
            border_focus: Color::Cyan,
            success: Color::Green,
            warning: Color::Yellow,
            error: Color::Red,
            pill_bg: Color::DarkGray,
            pill_fg: Color::Cyan,
            select_bg: Color::DarkGray,
            overlay_bg: Color::Reset,
            user_bg: Color::Reset,
            kw: Color::Magenta,
            str_lit: Color::Green,
            num_lit: Color::Yellow,
            comment: Color::DarkGray,
        }
    }

    pub fn brand_bold(&self) -> Style {
        Style::default().fg(self.brand).add_modifier(Modifier::BOLD)
    }

    pub fn accent_bold(&self) -> Style {
        Style::default()
            .fg(self.accent)
            .add_modifier(Modifier::BOLD)
    }

    pub fn muted(&self) -> Style {
        Style::default().fg(self.muted)
    }

    pub fn text(&self) -> Style {
        Style::default().fg(self.text)
    }

    pub fn border(&self) -> Style {
        Style::default().fg(self.border)
    }

    pub fn border_focus(&self) -> Style {
        Style::default().fg(self.border_focus)
    }

    pub fn pill(&self) -> Style {
        Style::default().fg(self.pill_fg).bg(self.pill_bg)
    }

    pub fn success(&self) -> Style {
        Style::default().fg(self.success)
    }

    pub fn warning(&self) -> Style {
        Style::default().fg(self.warning)
    }

    pub fn error(&self) -> Style {
        Style::default().fg(self.error)
    }

    pub fn user_surface(&self) -> Style {
        Style::default().fg(self.text).bg(self.user_bg)
    }

    pub fn user_bar(&self) -> Style {
        Style::default()
            .fg(self.accent)
            .bg(self.user_bg)
            .add_modifier(Modifier::BOLD)
    }

    pub fn user_label(&self) -> Style {
        Style::default()
            .fg(self.accent)
            .bg(self.user_bg)
            .add_modifier(Modifier::BOLD)
    }

    pub fn user_muted(&self) -> Style {
        Style::default().fg(self.muted).bg(self.user_bg)
    }
}
