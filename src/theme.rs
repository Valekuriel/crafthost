//! One flat, warm-dark visual language for the whole app.
//!
//! Every colour comes from the two small [`Palette`] tables below. Screens ask
//! [`accent`] and its siblings at paint time, so switching the scheme changes
//! only colours and never the layout. The same table feeds the terminal UI.

use std::cell::Cell;

use chrono::{Datelike, NaiveDate};
use egui::{Color32, FontFamily, FontId, Stroke, TextStyle};
use serde::{Deserialize, Serialize};

/// A complete colour scheme. Keep this a plain table: no per-screen branches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    /// Sidebar and title bar.
    pub sidebar: Color32,
    /// Main page and dialog surface.
    pub bg: Color32,
    /// Section surface. One step above the page, still flat.
    pub panel: Color32,
    /// A quiet row or control surface.
    pub card: Color32,
    pub card_hover: Color32,
    pub card_selected: Color32,
    /// Input and console surface.
    pub input: Color32,
    /// Quiet borders. These replace boxes and shadows.
    pub line: Color32,
    pub line_strong: Color32,
    pub text: Color32,
    pub text_strong: Color32,
    pub muted: Color32,
    pub label_muted: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_dim: Color32,
    pub on_accent: Color32,
    pub red: Color32,
    pub red_dim: Color32,
    pub blue: Color32,
    pub scroll_track: Color32,
    pub scroll_handle: Color32,
    pub scroll_handle_hover: Color32,
}

/// The default warm-dark scheme with the amber accent.
pub const AMBER: Palette = Palette {
    sidebar: Color32::from_rgb(28, 27, 25),
    bg: Color32::from_rgb(35, 33, 32),
    panel: Color32::from_rgb(41, 39, 37),
    card: Color32::from_rgb(46, 43, 40),
    card_hover: Color32::from_rgb(53, 50, 46),
    card_selected: Color32::from_rgb(61, 51, 35),
    input: Color32::from_rgb(27, 26, 24),
    line: Color32::from_rgb(63, 58, 51),
    line_strong: Color32::from_rgb(89, 79, 62),
    text: Color32::from_rgb(231, 225, 214),
    text_strong: Color32::from_rgb(245, 239, 228),
    muted: Color32::from_rgb(160, 151, 136),
    label_muted: Color32::from_rgb(186, 174, 154),
    accent: Color32::from_rgb(217, 164, 65),
    accent_hover: Color32::from_rgb(232, 181, 83),
    accent_dim: Color32::from_rgb(59, 48, 30),
    on_accent: Color32::from_rgb(24, 21, 16),
    red: Color32::from_rgb(207, 123, 104),
    red_dim: Color32::from_rgb(58, 38, 34),
    blue: Color32::from_rgb(154, 171, 173),
    scroll_track: Color32::from_rgb(35, 33, 32),
    scroll_handle: Color32::from_rgb(88, 81, 69),
    scroll_handle_hover: Color32::from_rgb(217, 164, 65),
};

/// The old neutral-dark scheme with the green accent. Same layout as Amber.
pub const CLASSIC: Palette = Palette {
    sidebar: Color32::from_rgb(13, 15, 18),
    bg: Color32::from_rgb(16, 18, 21),
    panel: Color32::from_rgb(22, 25, 29),
    card: Color32::from_rgb(30, 34, 39),
    card_hover: Color32::from_rgb(38, 43, 49),
    card_selected: Color32::from_rgb(36, 48, 38),
    input: Color32::from_rgb(12, 14, 16),
    line: Color32::from_rgb(42, 48, 54),
    line_strong: Color32::from_rgb(59, 68, 76),
    text: Color32::from_rgb(216, 222, 228),
    text_strong: Color32::from_rgb(242, 245, 247),
    muted: Color32::from_rgb(127, 138, 147),
    label_muted: Color32::from_rgb(169, 179, 188),
    accent: Color32::from_rgb(104, 196, 92),
    accent_hover: Color32::from_rgb(125, 213, 111),
    accent_dim: Color32::from_rgb(45, 74, 44),
    on_accent: Color32::from_rgb(11, 18, 10),
    red: Color32::from_rgb(207, 123, 104),
    red_dim: Color32::from_rgb(58, 38, 34),
    blue: Color32::from_rgb(154, 171, 173),
    scroll_track: Color32::from_rgb(16, 18, 21),
    scroll_handle: Color32::from_rgb(74, 85, 94),
    scroll_handle_hover: Color32::from_rgb(104, 196, 92),
};

/// Forced winter scheme from 24 December 2026 through 5 January 2027: warm
/// dark grey surfaces with a frost-blue and ice-white accent. No amber.
pub const WINTER: Palette = Palette {
    sidebar: Color32::from_rgb(28, 27, 25),
    bg: Color32::from_rgb(35, 33, 32),
    panel: Color32::from_rgb(40, 39, 38),
    card: Color32::from_rgb(45, 44, 43),
    card_hover: Color32::from_rgb(53, 52, 51),
    card_selected: Color32::from_rgb(42, 55, 72),
    input: Color32::from_rgb(25, 24, 23),
    line: Color32::from_rgb(66, 70, 78),
    line_strong: Color32::from_rgb(92, 103, 118),
    text: Color32::from_rgb(226, 232, 238),
    text_strong: Color32::from_rgb(232, 242, 251),
    muted: Color32::from_rgb(154, 164, 174),
    label_muted: Color32::from_rgb(183, 193, 203),
    accent: Color32::from_rgb(159, 199, 232),
    accent_hover: Color32::from_rgb(185, 216, 242),
    accent_dim: Color32::from_rgb(47, 69, 90),
    on_accent: Color32::from_rgb(16, 24, 32),
    red: Color32::from_rgb(217, 139, 122),
    red_dim: Color32::from_rgb(61, 47, 44),
    blue: Color32::from_rgb(168, 198, 221),
    scroll_track: Color32::from_rgb(35, 33, 32),
    scroll_handle: Color32::from_rgb(98, 108, 120),
    scroll_handle_hover: Color32::from_rgb(159, 199, 232),
};

/// Dreamy dark plum surfaces with a rose-pink accent for Pride Month.
pub const PRIDE: Palette = Palette {
    sidebar: Color32::from_rgb(26, 22, 30),
    bg: Color32::from_rgb(30, 26, 35),
    panel: Color32::from_rgb(36, 31, 42),
    card: Color32::from_rgb(42, 36, 49),
    card_hover: Color32::from_rgb(50, 43, 59),
    card_selected: Color32::from_rgb(60, 42, 74),
    input: Color32::from_rgb(22, 19, 26),
    line: Color32::from_rgb(66, 55, 78),
    line_strong: Color32::from_rgb(93, 78, 110),
    text: Color32::from_rgb(234, 226, 240),
    text_strong: Color32::from_rgb(248, 240, 252),
    muted: Color32::from_rgb(172, 158, 184),
    label_muted: Color32::from_rgb(198, 184, 210),
    accent: Color32::from_rgb(244, 143, 198),
    accent_hover: Color32::from_rgb(250, 170, 214),
    accent_dim: Color32::from_rgb(78, 40, 68),
    on_accent: Color32::from_rgb(32, 14, 28),
    red: Color32::from_rgb(230, 130, 140),
    red_dim: Color32::from_rgb(68, 38, 44),
    blue: Color32::from_rgb(160, 180, 235),
    scroll_track: Color32::from_rgb(30, 26, 35),
    scroll_handle: Color32::from_rgb(100, 84, 116),
    scroll_handle_hover: Color32::from_rgb(244, 143, 198),
};

/// Smoky dark surfaces with a pumpkin-orange accent for Halloween.
pub const HALLOWEEN: Palette = Palette {
    sidebar: Color32::from_rgb(24, 20, 22),
    bg: Color32::from_rgb(28, 23, 25),
    panel: Color32::from_rgb(34, 28, 30),
    card: Color32::from_rgb(40, 33, 36),
    card_hover: Color32::from_rgb(48, 40, 43),
    card_selected: Color32::from_rgb(64, 42, 26),
    input: Color32::from_rgb(20, 17, 18),
    line: Color32::from_rgb(64, 52, 54),
    line_strong: Color32::from_rgb(92, 74, 72),
    text: Color32::from_rgb(238, 228, 220),
    text_strong: Color32::from_rgb(252, 242, 232),
    muted: Color32::from_rgb(176, 160, 150),
    label_muted: Color32::from_rgb(202, 186, 172),
    accent: Color32::from_rgb(255, 158, 66),
    accent_hover: Color32::from_rgb(255, 180, 102),
    accent_dim: Color32::from_rgb(76, 48, 24),
    on_accent: Color32::from_rgb(26, 17, 8),
    red: Color32::from_rgb(226, 118, 102),
    red_dim: Color32::from_rgb(64, 38, 34),
    blue: Color32::from_rgb(170, 162, 202),
    scroll_track: Color32::from_rgb(28, 23, 25),
    scroll_handle: Color32::from_rgb(104, 88, 80),
    scroll_handle_hover: Color32::from_rgb(255, 158, 66),
};

/// Spring-green surfaces with a leaf-green accent for Easter weekend.
pub const EASTER: Palette = Palette {
    sidebar: Color32::from_rgb(24, 28, 24),
    bg: Color32::from_rgb(28, 33, 28),
    panel: Color32::from_rgb(33, 39, 33),
    card: Color32::from_rgb(39, 46, 39),
    card_hover: Color32::from_rgb(46, 54, 46),
    card_selected: Color32::from_rgb(42, 62, 44),
    input: Color32::from_rgb(21, 25, 21),
    line: Color32::from_rgb(58, 68, 58),
    line_strong: Color32::from_rgb(82, 98, 82),
    text: Color32::from_rgb(226, 236, 224),
    text_strong: Color32::from_rgb(240, 248, 238),
    muted: Color32::from_rgb(154, 170, 150),
    label_muted: Color32::from_rgb(184, 200, 178),
    accent: Color32::from_rgb(151, 214, 141),
    accent_hover: Color32::from_rgb(175, 228, 166),
    accent_dim: Color32::from_rgb(48, 74, 48),
    on_accent: Color32::from_rgb(16, 28, 14),
    red: Color32::from_rgb(214, 128, 112),
    red_dim: Color32::from_rgb(60, 40, 36),
    blue: Color32::from_rgb(160, 186, 220),
    scroll_track: Color32::from_rgb(28, 33, 28),
    scroll_handle: Color32::from_rgb(95, 110, 95),
    scroll_handle_hover: Color32::from_rgb(151, 214, 141),
};

/// Dark wine surfaces with a rose accent for Valentine's Day.
pub const VALENTINE: Palette = Palette {
    sidebar: Color32::from_rgb(30, 22, 25),
    bg: Color32::from_rgb(34, 25, 28),
    panel: Color32::from_rgb(40, 29, 33),
    card: Color32::from_rgb(46, 34, 38),
    card_hover: Color32::from_rgb(54, 41, 46),
    card_selected: Color32::from_rgb(66, 38, 46),
    input: Color32::from_rgb(26, 19, 22),
    line: Color32::from_rgb(70, 54, 60),
    line_strong: Color32::from_rgb(98, 76, 84),
    text: Color32::from_rgb(240, 228, 232),
    text_strong: Color32::from_rgb(252, 240, 244),
    muted: Color32::from_rgb(180, 160, 168),
    label_muted: Color32::from_rgb(205, 185, 193),
    accent: Color32::from_rgb(244, 130, 156),
    accent_hover: Color32::from_rgb(250, 158, 180),
    accent_dim: Color32::from_rgb(78, 36, 50),
    on_accent: Color32::from_rgb(32, 12, 20),
    red: Color32::from_rgb(232, 120, 120),
    red_dim: Color32::from_rgb(68, 36, 40),
    blue: Color32::from_rgb(170, 180, 220),
    scroll_track: Color32::from_rgb(34, 25, 28),
    scroll_handle: Color32::from_rgb(104, 86, 94),
    scroll_handle_hover: Color32::from_rgb(244, 130, 156),
};

/// Bright teal surfaces with a sea-green accent for April Fools' Day.
pub const APRIL_FOOLS: Palette = Palette {
    sidebar: Color32::from_rgb(24, 27, 31),
    bg: Color32::from_rgb(28, 32, 37),
    panel: Color32::from_rgb(33, 38, 44),
    card: Color32::from_rgb(39, 45, 51),
    card_hover: Color32::from_rgb(47, 54, 61),
    card_selected: Color32::from_rgb(34, 62, 69),
    input: Color32::from_rgb(21, 24, 28),
    line: Color32::from_rgb(58, 67, 75),
    line_strong: Color32::from_rgb(82, 96, 108),
    text: Color32::from_rgb(226, 235, 241),
    text_strong: Color32::from_rgb(241, 248, 252),
    muted: Color32::from_rgb(154, 168, 180),
    label_muted: Color32::from_rgb(184, 198, 208),
    accent: Color32::from_rgb(110, 214, 210),
    accent_hover: Color32::from_rgb(140, 231, 226),
    accent_dim: Color32::from_rgb(38, 74, 76),
    on_accent: Color32::from_rgb(10, 26, 26),
    red: Color32::from_rgb(220, 128, 112),
    red_dim: Color32::from_rgb(62, 40, 36),
    blue: Color32::from_rgb(160, 186, 220),
    scroll_track: Color32::from_rgb(28, 32, 37),
    scroll_handle: Color32::from_rgb(95, 110, 120),
    scroll_handle_hover: Color32::from_rgb(110, 214, 210),
};

/// The persisted appearance choice. Amber is the default for old configs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorScheme {
    #[default]
    Amber,
    Classic,
    /// Forced seasonal winter look. Never offered in the normal picker; it is
    /// active only inside its period and is never saved as the user's theme.
    Winter,
    /// Automatic June theme. Never saved as the user's base theme.
    Pride,
    /// Automatic 31 October theme. Never saved as the user's base theme.
    Halloween,
    /// Automatic Good Friday through Easter Monday theme.
    Easter,
    /// Automatic 14 February theme.
    Valentine,
    /// Automatic 1 April theme. Never saved as the user's base theme.
    #[serde(rename = "april_fools")]
    AprilFools,
}

impl ColorScheme {
    /// Normal themes the user can always pick as their saved base choice.
    pub const ALL: [Self; 2] = [Self::Amber, Self::Classic];

    pub fn label(self) -> &'static str {
        let key = match self {
            Self::Amber => "theme.amber",
            Self::Classic => "theme.classic",
            Self::Winter => "theme.winter",
            Self::Pride => "theme.pride",
            Self::Halloween => "theme.halloween",
            Self::Easter => "theme.easter",
            Self::Valentine => "theme.valentine",
            Self::AprilFools => "theme.april_fools",
        };
        if let Some(text) = crate::content_packages::translate(key) {
            return text;
        }
        match self {
            Self::Amber => "Amber",
            Self::Classic => "Classic",
            Self::Winter => "Winter",
            Self::Pride => "Pride Month",
            Self::Halloween => "Halloween",
            Self::Easter => "Easter",
            Self::Valentine => "Valentine's Day",
            Self::AprilFools => "April Fools' Day",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Amber => "amber",
            Self::Classic => "classic",
            Self::Winter => "winter",
            Self::Pride => "pride",
            Self::Halloween => "halloween",
            Self::Easter => "easter",
            Self::Valentine => "valentine",
            Self::AprilFools => "april_fools",
        }
    }

    pub fn palette(self) -> &'static Palette {
        if let Some(palette) = crate::content_packages::theme_palette(self.as_str()) {
            return palette;
        }
        match self {
            Self::Amber => &AMBER,
            Self::Classic => &CLASSIC,
            Self::Winter => &WINTER,
            Self::Pride => &PRIDE,
            Self::Halloween => &HALLOWEEN,
            Self::Easter => &EASTER,
            Self::Valentine => &VALENTINE,
            Self::AprilFools => &APRIL_FOOLS,
        }
    }
}

/// One theme period, local time, inclusive. A period is a whole month, one
/// calendar day, or an inclusive range that may cross New Year.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemePeriod {
    Month {
        month: u32,
    },
    Day {
        month: u32,
        day: u32,
    },
    Range {
        start: (u32, u32),
        end: (u32, u32),
    },
    /// Good Friday through Easter Monday of the date's year. Easter moves
    /// with the lunar calendar, so the dates come from the computus below.
    EasterWeekend,
}

/// Gregorian Easter Sunday for `year` (anonymous computus). Tested with fixed
/// dates for leap and non-leap years.
pub fn easter_sunday(year: i32) -> Option<NaiveDate> {
    let a = year % 19;
    let b = year / 100;
    let c = year % 100;
    let d = b / 4;
    let e = b % 4;
    let f = (b + 8) / 25;
    let g = (b - f + 1) / 3;
    let h = (19 * a + b - d - g + 15) % 30;
    let i = c / 4;
    let k = c % 4;
    let l = (32 + 2 * e + 2 * i - h - k) % 7;
    let m = (a + 11 * h + 22 * l) / 451;
    let month = (h + l - 7 * m + 114) / 31;
    let day = (h + l - 7 * m + 114) % 31 + 1;
    NaiveDate::from_ymd_opt(year, month as u32, day as u32)
}

const MONTH_NAMES: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

fn month_name(month: u32) -> &'static str {
    MONTH_NAMES
        .get(month.saturating_sub(1) as usize)
        .copied()
        .unwrap_or("")
}

fn month_days(year: i32, month: u32) -> u32 {
    if !(1..=12).contains(&month) {
        return 0;
    }
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let (Some(start), Some(next)) = (
        NaiveDate::from_ymd_opt(year, month, 1),
        NaiveDate::from_ymd_opt(next_year, next_month, 1),
    ) else {
        return 0;
    };
    (next - start).num_days().max(0) as u32
}

impl ThemePeriod {
    /// True when `date` falls inside the period, including both ends.
    pub fn contains(self, date: NaiveDate) -> bool {
        match self {
            Self::Month { month } => date.month() == month,
            Self::Day { month, day } => date.month() == month && date.day() == day,
            Self::Range { start, end } => {
                let current = (date.month(), date.day());
                if start <= end {
                    current >= start && current <= end
                } else {
                    current >= start || current <= end
                }
            }
            Self::EasterWeekend => {
                let Some(sunday) = easter_sunday(date.year()) else {
                    return false;
                };
                let Some(first) = sunday.checked_sub_days(chrono::Days::new(2)) else {
                    return false;
                };
                let Some(last) = sunday.checked_add_days(chrono::Days::new(1)) else {
                    return false;
                };
                date >= first && date <= last
            }
        }
    }

    /// Number of calendar days in the period for specificity: a single day is
    /// narrower than a month, and a month is narrower than a longer range.
    pub fn days(self, year: i32) -> u32 {
        match self {
            Self::Day { .. } => 1,
            Self::EasterWeekend => 4,
            Self::Month { month } => month_days(year, month),
            Self::Range { start, end } => {
                let start_year = year;
                let end_year = if end < start { year + 1 } else { year };
                let (Some(first), Some(last)) = (
                    NaiveDate::from_ymd_opt(start_year, start.0, start.1),
                    NaiveDate::from_ymd_opt(end_year, end.0, end.1),
                ) else {
                    return 0;
                };
                if last < first {
                    0
                } else {
                    (last - first).num_days() as u32 + 1
                }
            }
        }
    }

    /// English phrase that fits after "is active": "in June", "on 31 October"
    /// or "from 24 December to 5 January".
    pub fn phrase(self) -> String {
        match self {
            Self::Month { month } => format!("in {}", month_name(month)),
            Self::Day { month, day } => format!("on {day} {}", month_name(month)),
            Self::Range { start, end } => format!(
                "from {} {} to {} {}",
                start.1,
                month_name(start.0),
                end.1,
                month_name(end.0)
            ),
            Self::EasterWeekend => "from Good Friday to Easter Monday".to_string(),
        }
    }

    pub fn schedule_text(self) -> String {
        match self {
            Self::Month { month } => month_name(month).to_string(),
            Self::Day { month, day } => format!("{} {}", day, month_name(month)),
            Self::EasterWeekend => "Easter weekend".to_string(),
            Self::Range { start, end } => format!(
                "{} {} to {} {}",
                start.1,
                month_name(start.0),
                end.1,
                month_name(end.0)
            ),
        }
    }
}

/// One scheduled theme in the automatic theme table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemeSpec {
    pub scheme: ColorScheme,
    pub period: ThemePeriod,
    /// A forced theme wins over everything and cannot be turned off.
    pub forced: bool,
}

impl ThemeSpec {
    pub fn label(self) -> &'static str {
        self.scheme.label()
    }

    pub fn active_sentence(self) -> String {
        format!("{} is active {}.", self.label(), self.period.phrase())
    }

    pub fn schedule_text(self) -> String {
        format!(
            "{} ({}{})",
            self.label(),
            self.period.schedule_text(),
            if self.forced { ", fixed" } else { "" }
        )
    }
}

/// The automatic theme table. Add a new theme here with its palette and period;
/// the selection logic, settings UI and web panel read this one table.
pub const THEMES: &[ThemeSpec] = &[
    ThemeSpec {
        scheme: ColorScheme::Winter,
        period: ThemePeriod::Range {
            start: (12, 24),
            end: (1, 5),
        },
        forced: true,
    },
    ThemeSpec {
        scheme: ColorScheme::Pride,
        period: ThemePeriod::Month { month: 6 },
        forced: false,
    },
    ThemeSpec {
        scheme: ColorScheme::Halloween,
        period: ThemePeriod::Day { month: 10, day: 31 },
        forced: false,
    },
    ThemeSpec {
        scheme: ColorScheme::Easter,
        period: ThemePeriod::EasterWeekend,
        forced: false,
    },
    ThemeSpec {
        scheme: ColorScheme::Valentine,
        period: ThemePeriod::Day { month: 2, day: 14 },
        forced: false,
    },
    ThemeSpec {
        scheme: ColorScheme::AprilFools,
        period: ThemePeriod::Day { month: 4, day: 1 },
        forced: false,
    },
];

/// Every optional automatic theme the user can switch off one by one.
pub fn optional_themes() -> Vec<ThemeSpec> {
    THEMES.iter().filter(|spec| !spec.forced).copied().collect()
}

/// One active scheduled theme, copied out of the table for views and tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemeMatch {
    pub scheme: ColorScheme,
    pub period: ThemePeriod,
    pub forced: bool,
}

impl From<&ThemeSpec> for ThemeMatch {
    fn from(spec: &ThemeSpec) -> Self {
        Self {
            scheme: spec.scheme,
            period: spec.period,
            forced: spec.forced,
        }
    }
}

impl ThemeMatch {
    pub fn label(self) -> &'static str {
        self.scheme.label()
    }

    pub fn active_sentence(self) -> String {
        format!("{} is active {}.", self.label(), self.period.phrase())
    }
}

/// Result of resolving the stored theme choice against the current date.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemeResolution {
    /// User's saved normal theme (Amber or Classic).
    pub configured: ColorScheme,
    /// Theme the surfaces must paint now.
    pub effective: ColorScheme,
    /// Scheduled theme that wins by date, including a forced theme.
    pub active: Option<ThemeMatch>,
    /// Active optional theme the user turned off for now.
    pub disabled: Option<ThemeMatch>,
}

thread_local! {
    static ACTIVE: Cell<ColorScheme> = const { Cell::new(ColorScheme::Amber) };
    static DATE_OVERRIDE: Cell<Option<NaiveDate>> = const { Cell::new(None) };
}

/// Test and preview seam: `Some(date)` uses that local calendar date, `None`
/// uses the real local date. Production never calls this.
pub fn set_theme_date_override(value: Option<NaiveDate>) {
    DATE_OVERRIDE.with(|cell| cell.set(value));
}

pub fn today() -> NaiveDate {
    DATE_OVERRIDE.with(Cell::get).unwrap_or_else(|| {
        // Manual preview seam for seasonal themes, for example when checking
        // the panel on a date outside the real schedule. Unset in normal use.
        if let Ok(value) = std::env::var("CRAFTHOST_THEME_DATE") {
            if let Ok(date) = NaiveDate::parse_from_str(value.trim(), "%Y-%m-%d") {
                return date;
            }
        }
        chrono::Local::now().date_naive()
    })
}

fn base_scheme(configured: ColorScheme) -> ColorScheme {
    if matches!(configured, ColorScheme::Amber | ColorScheme::Classic) {
        configured
    } else {
        ColorScheme::Amber
    }
}

fn narrowest<'a>(specs: &[&'a ThemeSpec], year: i32) -> Option<&'a ThemeSpec> {
    if specs.is_empty() {
        return None;
    }
    let min_days = specs
        .iter()
        .map(|spec| spec.period.days(year))
        .min()
        .unwrap_or(0);
    let mut best = specs
        .iter()
        .copied()
        .filter(|spec| spec.period.days(year) == min_days);
    let first = best.next()?;
    if best.next().is_some() {
        // Two active periods of equal width: the user's own choice decides.
        None
    } else {
        Some(first)
    }
}

/// Pure selection rule with an explicit date and theme table, used by the app
/// and by fixed-date unit tests.
pub fn resolve_theme_with(
    configured: ColorScheme,
    automatic: bool,
    disabled: &[ColorScheme],
    date: NaiveDate,
    specs: &[ThemeSpec],
) -> ThemeResolution {
    let configured = base_scheme(configured);
    let year = date.year();
    let active: Vec<&ThemeSpec> = specs
        .iter()
        .filter(|spec| spec.period.contains(date))
        .collect();
    // Forced themes ignore the automatic switch and the disabled list.
    let forced: Vec<&ThemeSpec> = active.iter().copied().filter(|spec| spec.forced).collect();
    if let Some(winner) = narrowest(&forced, year).or_else(|| forced.first().copied()) {
        return ThemeResolution {
            configured,
            effective: winner.scheme,
            active: Some(winner.into()),
            disabled: None,
        };
    }
    let optional: Vec<&ThemeSpec> = active.iter().copied().filter(|spec| !spec.forced).collect();
    let enabled: Vec<&ThemeSpec> = if automatic {
        optional
            .iter()
            .copied()
            .filter(|spec| !disabled.contains(&spec.scheme))
            .collect()
    } else {
        Vec::new()
    };
    if let Some(winner) = narrowest(&enabled, year) {
        return ThemeResolution {
            configured,
            effective: winner.scheme,
            active: Some(winner.into()),
            disabled: None,
        };
    }
    // A theme turned off by the master switch or by its own switch is reported
    // as off for the period, so the settings explain why it does not show.
    let turned_off: Vec<&ThemeSpec> = optional
        .iter()
        .copied()
        .filter(|spec| !automatic || disabled.contains(&spec.scheme))
        .collect();
    ThemeResolution {
        configured,
        effective: configured,
        active: None,
        disabled: narrowest(&turned_off, year)
            .or_else(|| turned_off.first().copied())
            .map(Into::into),
    }
}

/// Resolves the saved choice and disabled list for the real local date.
pub fn resolve_theme(
    configured: ColorScheme,
    automatic: bool,
    disabled: &[ColorScheme],
) -> ThemeResolution {
    resolve_theme_with(configured, automatic, disabled, today(), THEMES)
}

/// Effective scheme for one explicit date. A stored seasonal value outside its
/// period falls back to Amber so the app never keeps a seasonal look by accident.
pub fn effective_theme_for(
    configured: ColorScheme,
    automatic: bool,
    disabled: &[ColorScheme],
    date: NaiveDate,
) -> ColorScheme {
    resolve_theme_with(configured, automatic, disabled, date, THEMES).effective
}

pub fn effective_theme(
    configured: ColorScheme,
    automatic: bool,
    disabled: &[ColorScheme],
) -> ColorScheme {
    resolve_theme(configured, automatic, disabled).effective
}

/// Compatibility helper for callers with no disabled list.
pub fn effective_scheme(configured: ColorScheme) -> ColorScheme {
    effective_theme(configured, true, &[])
}

/// Optional themes active on `date`, regardless of the user's choice. Used when
/// the settings UI turns an active automatic theme off or back on.
pub fn active_optional_themes(date: NaiveDate) -> Vec<ThemeMatch> {
    THEMES
        .iter()
        .filter(|spec| !spec.forced && spec.period.contains(date))
        .map(ThemeMatch::from)
        .collect()
}

/// The forced theme on `date`, if one is scheduled. Forced themes cannot be
/// turned off by the user.
pub fn forced_theme_on(date: NaiveDate) -> Option<ThemeMatch> {
    let forced: Vec<&ThemeSpec> = THEMES
        .iter()
        .filter(|spec| spec.forced && spec.period.contains(date))
        .collect();
    narrowest(&forced, date.year())
        .or_else(|| forced.first().copied())
        .map(ThemeMatch::from)
}

/// Schedule summary for the settings help text, built from [`THEMES`].
pub fn automatic_schedule_text() -> String {
    THEMES
        .iter()
        .map(|spec| spec.schedule_text())
        .collect::<Vec<_>>()
        .join(", ")
}

/// True on a calendar date inside the forced winter period.
pub fn winter_active_on(date: NaiveDate) -> bool {
    forced_theme_on(date).is_some_and(|theme| theme.scheme == ColorScheme::Winter)
}

/// True inside the forced winter period, local time.
pub fn winter_active() -> bool {
    winter_active_on(today())
}

/// True when the system asks for reduced motion or the device is low on
/// resources. The start-area snow stays off then; the theme itself stays.
pub fn reduced_motion() -> bool {
    if let Ok(value) = std::env::var("CRAFTHOST_REDUCE_MOTION") {
        let value = value.trim().to_ascii_lowercase();
        if matches!(value.as_str(), "1" | "true" | "yes" | "on") {
            return true;
        }
    }
    platform_reduced_motion()
}

#[cfg(windows)]
fn platform_reduced_motion() -> bool {
    // SPI_GETCLIENTAREAANIMATION: the Windows "Show animations" setting.
    const SPI_GETCLIENTAREAANIMATION: u32 = 0x1042;
    let mut animations_enabled: i32 = 1;
    let ok = unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            &mut animations_enabled as *mut i32 as *mut std::ffi::c_void,
            0,
        )
    };
    ok != 0 && animations_enabled == 0
}

#[cfg(target_os = "android")]
fn platform_reduced_motion() -> bool {
    crate::android::prefers_reduced_motion().unwrap_or(false)
}

#[cfg(not(any(windows, target_os = "android")))]
fn platform_reduced_motion() -> bool {
    false
}

/// The start-area snow runs only inside the winter window and only when the
/// system does not ask for reduced motion.
pub fn winter_snow_enabled() -> bool {
    winter_active() && !reduced_motion()
}

pub fn set_scheme(scheme: ColorScheme) {
    ACTIVE.with(|active| active.set(scheme));
}

pub fn scheme() -> ColorScheme {
    ACTIVE.with(Cell::get)
}

pub fn palette() -> &'static Palette {
    scheme().palette()
}

pub fn sidebar() -> Color32 {
    palette().sidebar
}
pub fn bg() -> Color32 {
    palette().bg
}
pub fn panel() -> Color32 {
    palette().panel
}
pub fn card_color() -> Color32 {
    palette().card
}
pub fn card_hover() -> Color32 {
    palette().card_hover
}
pub fn card_selected() -> Color32 {
    palette().card_selected
}
pub fn input() -> Color32 {
    palette().input
}
pub fn line() -> Color32 {
    palette().line
}
pub fn line_strong() -> Color32 {
    palette().line_strong
}
pub fn text() -> Color32 {
    palette().text
}
pub fn text_strong() -> Color32 {
    palette().text_strong
}
pub fn muted() -> Color32 {
    palette().muted
}
pub fn label_muted() -> Color32 {
    palette().label_muted
}
pub fn accent() -> Color32 {
    palette().accent
}
pub fn accent_hover() -> Color32 {
    palette().accent_hover
}
pub fn accent_dim() -> Color32 {
    palette().accent_dim
}
pub fn on_accent() -> Color32 {
    palette().on_accent
}
pub fn red() -> Color32 {
    palette().red
}
pub fn red_dim() -> Color32 {
    palette().red_dim
}
pub fn blue() -> Color32 {
    palette().blue
}
pub fn scroll_track() -> Color32 {
    palette().scroll_track
}
pub fn scroll_handle() -> Color32 {
    palette().scroll_handle
}
pub fn scroll_handle_hover() -> Color32 {
    palette().scroll_handle_hover
}

/// ANSI colours for the terminal UI, selected from the same scheme table.
#[derive(Clone, Copy)]
pub struct TuiPalette {
    pub accent: &'static str,
    pub accent_dim: &'static str,
    pub text: &'static str,
    pub strong: &'static str,
    pub muted: &'static str,
    pub red: &'static str,
    pub selected: &'static str,
}

const TUI_AMBER: TuiPalette = TuiPalette {
    accent: "\x1b[38;2;217;164;65m",
    accent_dim: "\x1b[38;2;160;125;55m",
    text: "\x1b[38;2;231;225;214m",
    strong: "\x1b[38;2;245;239;228m",
    muted: "\x1b[38;2;160;151;136m",
    red: "\x1b[38;2;207;123;104m",
    selected: "\x1b[48;2;55;47;33m",
};

const TUI_WINTER: TuiPalette = TuiPalette {
    accent: "\x1b[38;2;159;199;232m",
    accent_dim: "\x1b[38;2;47;69;90m",
    text: "\x1b[38;2;226;232;238m",
    strong: "\x1b[38;2;232;242;251m",
    muted: "\x1b[38;2;154;164;174m",
    red: "\x1b[38;2;217;139;122m",
    selected: "\x1b[48;2;42;55;72m",
};

const TUI_PRIDE: TuiPalette = TuiPalette {
    accent: "\x1b[38;2;244;143;198m",
    accent_dim: "\x1b[38;2;78;40;68m",
    text: "\x1b[38;2;234;226;240m",
    strong: "\x1b[38;2;248;240;252m",
    muted: "\x1b[38;2;172;158;184m",
    red: "\x1b[38;2;230;130;140m",
    selected: "\x1b[48;2;60;42;74m",
};

const TUI_HALLOWEEN: TuiPalette = TuiPalette {
    accent: "\x1b[38;2;255;158;66m",
    accent_dim: "\x1b[38;2;76;48;24m",
    text: "\x1b[38;2;238;228;220m",
    strong: "\x1b[38;2;252;242;232m",
    muted: "\x1b[38;2;176;160;150m",
    red: "\x1b[38;2;226;118;102m",
    selected: "\x1b[48;2;64;42;26m",
};

const TUI_EASTER: TuiPalette = TuiPalette {
    accent: "\x1b[38;2;151;214;141m",
    accent_dim: "\x1b[38;2;48;74;48m",
    text: "\x1b[38;2;226;236;224m",
    strong: "\x1b[38;2;240;248;238m",
    muted: "\x1b[38;2;154;170;150m",
    red: "\x1b[38;2;214;128;112m",
    selected: "\x1b[48;2;42;62;44m",
};

const TUI_VALENTINE: TuiPalette = TuiPalette {
    accent: "\x1b[38;2;244;130;156m",
    accent_dim: "\x1b[38;2;78;36;50m",
    text: "\x1b[38;2;240;228;232m",
    strong: "\x1b[38;2;252;240;244m",
    muted: "\x1b[38;2;180;160;168m",
    red: "\x1b[38;2;232;120;120m",
    selected: "\x1b[48;2;66;38;46m",
};

const TUI_APRIL_FOOLS: TuiPalette = TuiPalette {
    accent: "\x1b[38;2;110;214;210m",
    accent_dim: "\x1b[38;2;38;74;76m",
    text: "\x1b[38;2;226;235;241m",
    strong: "\x1b[38;2;241;248;252m",
    muted: "\x1b[38;2;154;168;180m",
    red: "\x1b[38;2;220;128;112m",
    selected: "\x1b[48;2;34;62;69m",
};

const TUI_CLASSIC: TuiPalette = TuiPalette {
    accent: "\x1b[38;2;104;196;92m",
    accent_dim: "\x1b[38;2;45;74;44m",
    text: "\x1b[38;2;216;222;228m",
    strong: "\x1b[38;2;242;245;247m",
    muted: "\x1b[38;2;127;138;147m",
    red: "\x1b[38;2;207;123;104m",
    selected: "\x1b[48;2;45;74;44m",
};

pub fn tui() -> TuiPalette {
    match scheme() {
        ColorScheme::Amber => TUI_AMBER,
        ColorScheme::Classic => TUI_CLASSIC,
        ColorScheme::Winter => TUI_WINTER,
        ColorScheme::Pride => TUI_PRIDE,
        ColorScheme::Halloween => TUI_HALLOWEEN,
        ColorScheme::Easter => TUI_EASTER,
        ColorScheme::Valentine => TUI_VALENTINE,
        ColorScheme::AprilFools => TUI_APRIL_FOOLS,
    }
}

/// The few sizes the dense layout uses. Keep new screens on this scale.
pub const CARD_MARGIN: i8 = SECTION_MARGIN;
pub const PAGE_MARGIN_X: i8 = 18;
pub const PAGE_MARGIN_Y: i8 = 14;
pub const SECTION_MARGIN: i8 = 12;
pub const ROW_HEIGHT: f32 = 30.0;
pub const COMPACT_ROW_HEIGHT: f32 = 26.0;
pub const BUTTON_HEIGHT: f32 = 26.0;
/// No mouse target may be smaller than this in either direction.
pub const MIN_HIT_SIZE: f32 = 24.0;
pub const TAB_HEIGHT: f32 = 30.0;
pub const TITLE_HEIGHT: f32 = 40.0;
pub const SIDEBAR_WIDTH: f32 = 238.0;
pub const ITEM_GAP: f32 = 6.0;
pub const GROUP_GAP: f32 = 12.0;

/// Narrow phone layout. The desktop window minimum is 1020 points; Android
/// phones report roughly 360 to 430 points.
pub fn is_mobile(ctx: &egui::Context) -> bool {
    ctx.screen_rect().width() < 760.0
}

/// Dialog width that never exceeds the visible screen.
pub fn dialog_width(ctx: &egui::Context, desired: f32) -> f32 {
    desired.min((ctx.screen_rect().width() - 24.0).max(240.0))
}

/// Content width inside a dialog, leaving room for the window frame.
pub fn dialog_content_width(ui: &egui::Ui, desired: f32) -> f32 {
    desired.min((ui.ctx().screen_rect().width() - 56.0).max(200.0))
}

pub fn install(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    let colors = palette();

    style.text_styles = [
        (
            TextStyle::Heading,
            FontId::new(20.0, FontFamily::Proportional),
        ),
        (TextStyle::Body, FontId::new(13.0, FontFamily::Proportional)),
        (
            TextStyle::Small,
            FontId::new(10.5, FontFamily::Proportional),
        ),
        (
            TextStyle::Button,
            FontId::new(12.0, FontFamily::Proportional),
        ),
        (
            TextStyle::Monospace,
            FontId::new(11.5, FontFamily::Monospace),
        ),
    ]
    .into();

    let mut v = egui::Visuals::dark();
    v.panel_fill = colors.bg;
    v.window_fill = colors.panel;
    v.window_stroke = Stroke::new(1.0_f32, colors.line_strong);
    v.window_corner_radius = egui::CornerRadius::ZERO;
    v.menu_corner_radius = egui::CornerRadius::ZERO;
    v.window_shadow = egui::epaint::Shadow::NONE;
    v.popup_shadow = egui::epaint::Shadow::NONE;
    v.extreme_bg_color = colors.input;
    v.faint_bg_color = colors.sidebar;
    v.override_text_color = Some(colors.text);
    v.selection.bg_fill = colors.accent_dim;
    v.selection.stroke = Stroke::new(1.0_f32, colors.accent);
    v.hyperlink_color = colors.accent;
    v.warn_fg_color = colors.accent;
    v.error_fg_color = colors.red;
    v.text_cursor.stroke = Stroke::new(1.0_f32, colors.accent);
    v.handle_shape = egui::style::HandleShape::Rect { aspect_ratio: 1.0 };
    v.striped = false;

    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.corner_radius = egui::CornerRadius::ZERO;
        w.expansion = 0.0;
    }
    v.widgets.noninteractive.bg_fill = colors.panel;
    v.widgets.noninteractive.weak_bg_fill = colors.panel;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, colors.line);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, colors.text);
    v.widgets.inactive.bg_fill = colors.card;
    v.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, colors.line);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, colors.text);
    v.widgets.hovered.bg_fill = colors.card_hover;
    v.widgets.hovered.weak_bg_fill = colors.card_hover;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, colors.line_strong);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, colors.text_strong);
    v.widgets.active.bg_fill = colors.accent_dim;
    v.widgets.active.weak_bg_fill = colors.accent_dim;
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, colors.accent);
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, colors.text_strong);
    v.widgets.open.bg_fill = colors.panel;
    v.widgets.open.weak_bg_fill = colors.panel;
    v.widgets.open.bg_stroke = Stroke::new(1.0_f32, colors.line_strong);

    style.visuals = v;
    style.spacing.item_spacing = egui::vec2(6.0, 5.0);
    style.spacing.button_padding = egui::vec2(9.0, 4.0);
    style.spacing.interact_size.y = COMPACT_ROW_HEIGHT;
    style.spacing.window_margin = egui::Margin::same(SECTION_MARGIN);
    style.spacing.menu_margin = egui::Margin::same(8);
    style.spacing.indent = 12.0;
    style.spacing.slider_width = 150.0;
    style.spacing.scroll = scroll_style();

    ctx.set_style(style);
}

fn scroll_style() -> egui::style::ScrollStyle {
    let mut scroll = egui::style::ScrollStyle::solid();
    scroll.bar_width = SCROLL_WIDTH;
    scroll.bar_inner_margin = 0.0;
    scroll.bar_outer_margin = 0.0;
    scroll.handle_min_length = 24.0;
    scroll.foreground_color = false;
    scroll
}

fn apply_scroll_visuals(style: &mut egui::Style) {
    let colors = palette();
    style.spacing.scroll = scroll_style();
    style.visuals.extreme_bg_color = colors.scroll_track;
    for widgets in [
        &mut style.visuals.widgets.noninteractive,
        &mut style.visuals.widgets.inactive,
        &mut style.visuals.widgets.hovered,
        &mut style.visuals.widgets.active,
        &mut style.visuals.widgets.open,
    ] {
        widgets.corner_radius = egui::CornerRadius::ZERO;
    }
    style.visuals.widgets.inactive.bg_fill = colors.scroll_handle;
    style.visuals.widgets.hovered.bg_fill = colors.scroll_handle_hover;
    style.visuals.widgets.active.bg_fill = colors.scroll_handle_hover;
}

pub const SCROLL_WIDTH: f32 = 8.0;

pub fn scroll_area<R>(
    ui: &mut egui::Ui,
    area: egui::ScrollArea,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::scroll_area::ScrollAreaOutput<R> {
    let normal = (**ui.style()).clone();
    apply_scroll_visuals(ui.style_mut());
    let output = area.show(ui, |content| {
        *content.style_mut() = normal.clone();
        add_contents(content)
    });
    *ui.style_mut() = normal;
    output
}

/// Virtualized scroll area for long uniform rows such as console lines. Only
/// the rows inside the viewport are added to the layout.
pub fn scroll_area_rows<R>(
    ui: &mut egui::Ui,
    area: egui::ScrollArea,
    row_height: f32,
    total_rows: usize,
    add_contents: impl FnOnce(&mut egui::Ui, std::ops::Range<usize>) -> R,
) -> egui::scroll_area::ScrollAreaOutput<R> {
    let normal = (**ui.style()).clone();
    apply_scroll_visuals(ui.style_mut());
    let output = area.show_rows(ui, row_height, total_rows, |content, row_range| {
        *content.style_mut() = normal.clone();
        add_contents(content, row_range)
    });
    *ui.style_mut() = normal;
    output
}

/// Virtualized scroll area with variable-height content. Only the part of the
/// content that intersects the viewport is drawn; the content closure receives
/// the visible viewport in scroll coordinates and reserves the full height.
pub fn scroll_area_viewport<R>(
    ui: &mut egui::Ui,
    area: egui::ScrollArea,
    add_contents: impl FnOnce(&mut egui::Ui, egui::Rect) -> R,
) -> egui::scroll_area::ScrollAreaOutput<R> {
    let normal = (**ui.style()).clone();
    apply_scroll_visuals(ui.style_mut());
    let output = area.show_viewport(ui, |content, viewport| {
        *content.style_mut() = normal.clone();
        add_contents(content, viewport)
    });
    *ui.style_mut() = normal;
    output
}

pub fn combo_box<R>(
    ui: &mut egui::Ui,
    combo: egui::ComboBox,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<Option<R>> {
    let ctx = ui.ctx().clone();
    let normal = ctx.style();
    let mut scroll = (*normal).clone();
    apply_scroll_visuals(&mut scroll);
    ctx.set_style(scroll);
    let response = combo.show_ui(ui, add_contents);
    ctx.set_style(normal);
    response
}

/// A flat section surface. A hairline border is the only separation.
pub fn card() -> egui::Frame {
    egui::Frame::new()
        .fill(panel())
        .stroke(Stroke::new(1.0_f32, line()))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::same(SECTION_MARGIN))
}

/// A recessed control well, used for tables, editors and stats.
pub fn inset() -> egui::Frame {
    egui::Frame::new()
        .fill(input())
        .stroke(Stroke::new(1.0_f32, line()))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::same(10))
}

pub fn field(ui: &mut egui::Ui, label: &str, hint: &str, value: &mut String) -> egui::Response {
    let label = ui.label(egui::RichText::new(label).size(10.5).color(muted()));
    ui.add(
        egui::TextEdit::singleline(value)
            .hint_text(hint)
            .desired_width(f32::INFINITY)
            .margin(egui::Margin::symmetric(7, 5)),
    )
    .labelled_by(label.id)
}

/// A small rectangular state label. No pills.
pub fn chip(ui: &mut egui::Ui, text: &str, color: Color32) -> egui::Response {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.12))
        .stroke(Stroke::new(1.0_f32, color.gamma_multiply(0.38)))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            // Keep a chip on one line. In a wrapped row egui must move a chip
            // that does not fit to the next line instead of squeezing its text
            // letter by letter into the last few pixels (seen on narrow phones).
            ui.add(
                egui::Label::new(egui::RichText::new(text).size(10.0).color(color).strong())
                    .wrap_mode(egui::TextWrapMode::Extend),
            );
        })
        .response
}

pub fn primary_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    primary_button_enabled(ui, text, true)
}

pub fn primary_button_enabled(ui: &mut egui::Ui, text: &str, enabled: bool) -> egui::Response {
    let response = ui.add_enabled(
        enabled,
        egui::Button::new(egui::RichText::new(text).color(on_accent()).strong())
            .fill(accent())
            .stroke(Stroke::new(1.0_f32, accent()))
            .corner_radius(egui::CornerRadius::ZERO)
            .min_size(egui::vec2(0.0, BUTTON_HEIGHT)),
    );
    button_feedback(ui, &response);
    response
}

pub fn danger_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let response = ui.add(
        egui::Button::new(egui::RichText::new(text).color(red()))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0_f32, red().gamma_multiply(0.55)))
            .corner_radius(egui::CornerRadius::ZERO)
            .min_size(egui::vec2(0.0, BUTTON_HEIGHT)),
    );
    button_feedback(ui, &response);
    response
}

pub fn ghost_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ghost_button_enabled(ui, text, true)
}

pub fn ghost_button_enabled(ui: &mut egui::Ui, text: &str, enabled: bool) -> egui::Response {
    let color = if enabled { palette().text } else { muted() };
    let response = ui.add_enabled(
        enabled,
        egui::Button::new(egui::RichText::new(text).color(color))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0_f32, line()))
            .corner_radius(egui::CornerRadius::ZERO)
            .min_size(egui::vec2(0.0, BUTTON_HEIGHT)),
    );
    button_feedback(ui, &response);
    response
}

/// A quiet text action with no box, for dense toolbars.
pub fn text_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let response = ui.add(
        egui::Button::new(egui::RichText::new(text).size(11.0).color(palette().text))
            .frame(false)
            .min_size(egui::vec2(0.0, COMPACT_ROW_HEIGHT)),
    );
    button_feedback(ui, &response);
    response
}

pub fn chip_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let response = ui.add(
        egui::Button::new(egui::RichText::new(text).size(10.0).color(muted()))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0_f32, line()))
            .corner_radius(egui::CornerRadius::ZERO)
            .min_size(egui::vec2(0.0, MIN_HIT_SIZE)),
    );
    button_feedback(ui, &response);
    response
}

/// Explicit fill/stroke values bypass egui's hover, focus and active widget
/// colours. Paint a translucent state layer over the finished button instead,
/// so the whole visible rectangle gives the same hover, focus and pressed
/// feedback.
fn button_feedback(ui: &egui::Ui, response: &egui::Response) {
    let pressed = response.is_pointer_button_down_on();
    let hovered = response.hovered();
    let focused = response.has_focus();
    let (color, alpha) = if pressed {
        (accent(), 70)
    } else if hovered {
        (text_strong(), 18)
    } else if focused {
        (accent(), 28)
    } else {
        (Color32::TRANSPARENT, 0)
    };
    let (stroke_color, width) = if pressed || focused {
        (accent(), 2.0_f32)
    } else if hovered {
        (accent(), 1.0)
    } else {
        (Color32::TRANSPARENT, 0.0_f32)
    };
    if alpha == 0 && width == 0.0 {
        return;
    }
    let painter = ui.painter();
    if alpha > 0 {
        let overlay = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha);
        painter.rect_filled(response.rect, egui::CornerRadius::ZERO, overlay);
    }
    if width > 0.0 {
        painter.rect_stroke(
            response.rect,
            egui::CornerRadius::ZERO,
            Stroke::new(width, stroke_color),
            egui::StrokeKind::Inside,
        );
    }
}

/// Slider rail and handle in the active accent. The generic egui style uses
/// the same colour for both, which makes a lone square read as a checkbox.
pub fn slider_scope<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.scope(|ui| {
        let visuals = &mut ui.style_mut().visuals;
        visuals.slider_trailing_fill = true;
        visuals.widgets.inactive.bg_fill = accent_dim();
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, accent());
        visuals.widgets.hovered.bg_fill = accent_dim();
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, accent_hover());
        visuals.widgets.active.bg_fill = accent_dim();
        visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, accent_hover());
        add(ui)
    })
    .inner
}

pub fn section_title(ui: &mut egui::Ui, text: &str, note: &str) {
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(text)
                .size(10.0)
                .strong()
                .color(label_muted()),
        );
        if !note.is_empty() {
            ui.label(egui::RichText::new(note).size(10.0).color(muted()));
        }
    });
    ui.add_space(2.0);
}

pub fn heading(ui: &mut egui::Ui, text: &str) {
    ui.label(
        egui::RichText::new(text)
            .size(20.0)
            .strong()
            .color(text_strong()),
    );
}

pub fn separator(ui: &mut egui::Ui) {
    let rect = ui.available_rect_before_wrap();
    let y = rect.top() + ui.spacing().item_spacing.y * 0.5;
    ui.painter()
        .hline(rect.x_range(), y, Stroke::new(1.0_f32, line()));
    ui.add_space(ui.spacing().item_spacing.y);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    #[test]
    fn palette_is_flat_sharp_and_has_two_real_schemes() {
        assert_eq!(AMBER.sidebar, Color32::from_rgb(28, 27, 25));
        assert_eq!(AMBER.bg, Color32::from_rgb(35, 33, 32));
        assert_eq!(AMBER.accent, Color32::from_rgb(217, 164, 65));
        assert_eq!(CLASSIC.accent, Color32::from_rgb(104, 196, 92));
        assert_eq!(CLASSIC.bg, Color32::from_rgb(16, 18, 21));
        assert_ne!(AMBER.accent, CLASSIC.accent);
        assert_eq!(card().corner_radius, egui::CornerRadius::ZERO);
        assert_eq!(inset().corner_radius, egui::CornerRadius::ZERO);
    }

    #[test]
    fn switching_scheme_changes_colours_but_not_sizes() {
        set_scheme(ColorScheme::Amber);
        let amber = accent();
        let row = ROW_HEIGHT;
        set_scheme(ColorScheme::Classic);
        assert_eq!(scheme(), ColorScheme::Classic);
        assert_eq!(accent(), CLASSIC.accent);
        assert_ne!(accent(), amber);
        assert_eq!(ROW_HEIGHT, row);
        assert_eq!(tui().accent, TUI_CLASSIC.accent);
        set_scheme(ColorScheme::Amber);
        assert_eq!(accent(), AMBER.accent);
    }

    #[test]
    fn installed_style_has_no_round_widgets_or_shadows() {
        let ctx = egui::Context::default();
        install(&ctx);
        let style = ctx.style();
        assert_eq!(style.visuals.window_corner_radius, egui::CornerRadius::ZERO);
        assert_eq!(style.visuals.menu_corner_radius, egui::CornerRadius::ZERO);
        assert_eq!(style.visuals.window_shadow, egui::epaint::Shadow::NONE);
        assert_eq!(style.visuals.popup_shadow, egui::epaint::Shadow::NONE);
        for widgets in [
            &style.visuals.widgets.noninteractive,
            &style.visuals.widgets.inactive,
            &style.visuals.widgets.hovered,
            &style.visuals.widgets.active,
        ] {
            assert_eq!(widgets.corner_radius, egui::CornerRadius::ZERO);
        }
    }

    #[test]
    fn every_source_character_has_a_bundled_glyph() {
        fn source_files(dir: &Path, out: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).expect("src is readable") {
                let path = entry.expect("source entry").path();
                if path.is_dir() {
                    source_files(&path, out);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    out.push(path);
                }
            }
        }

        let ctx = egui::Context::default();
        install(&ctx);
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.label("glyph probe");
            });
        });

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        source_files(&root, &mut files);
        let mut found = BTreeSet::new();
        for path in files {
            let text = std::fs::read_to_string(&path).expect("source is UTF-8");
            for ch in text.chars().filter(|ch| !ch.is_ascii()) {
                found.insert((path.clone(), ch));
            }
        }
        let font = FontId::proportional(13.0);
        for (path, ch) in found {
            assert!(
                ctx.fonts(|fonts| fonts.has_glyph(&font, ch)),
                "{} contains {ch:?}, which the bundled font cannot draw",
                path.display()
            );
        }
    }

    #[test]
    fn scroll_style_is_square_and_quiet() {
        let scroll = scroll_style();
        assert!(!scroll.floating);
        assert!(!scroll.foreground_color);
        assert_eq!(scroll.bar_width, SCROLL_WIDTH);
        assert_eq!(scroll.bar_inner_margin, 0.0);
        assert_eq!(scroll.bar_outer_margin, 0.0);
        assert_eq!(scroll.handle_min_length, 24.0);

        let mut style = egui::Style::default();
        apply_scroll_visuals(&mut style);
        let colors = palette();
        assert_eq!(style.visuals.extreme_bg_color, colors.scroll_track);
        assert_eq!(style.visuals.widgets.inactive.bg_fill, colors.scroll_handle);
        assert_eq!(
            style.visuals.widgets.hovered.bg_fill,
            colors.scroll_handle_hover
        );
        assert_eq!(
            style.visuals.widgets.active.bg_fill,
            colors.scroll_handle_hover
        );
        for widgets in [
            &style.visuals.widgets.noninteractive,
            &style.visuals.widgets.inactive,
            &style.visuals.widgets.hovered,
            &style.visuals.widgets.active,
        ] {
            assert_eq!(widgets.corner_radius, egui::CornerRadius::ZERO);
        }
    }

    #[test]
    fn both_axes_paint_the_shared_scroll_style() {
        fn collect_fill_rects(shape: &egui::Shape, fill: egui::Color32, out: &mut Vec<egui::Rect>) {
            match shape {
                egui::Shape::Rect(rect) if rect.fill == fill => out.push(rect.rect),
                egui::Shape::Vec(shapes) => {
                    for shape in shapes {
                        collect_fill_rects(shape, fill, out);
                    }
                }
                _ => {}
            }
        }

        let ctx = egui::Context::default();
        install(&ctx);
        let mut last = None;
        for _ in 0..4 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(160.0, 160.0),
                )),
                ..Default::default()
            };
            last = Some(ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    scroll_area(ui, egui::ScrollArea::both(), |ui| {
                        ui.allocate_space(egui::vec2(500.0, 500.0));
                    });
                });
            }));
        }
        let output = last.expect("rendered frame");
        let mut handles = Vec::new();
        let mut tracks = Vec::new();
        let colors = palette();
        for clipped in &output.shapes {
            collect_fill_rects(&clipped.shape, colors.scroll_handle, &mut handles);
            collect_fill_rects(&clipped.shape, colors.scroll_track, &mut tracks);
        }
        assert!(handles.len() >= 2);
        assert!(tracks.len() >= 2);
        assert!(handles
            .iter()
            .any(|rect| (rect.width() - SCROLL_WIDTH).abs() < 0.1));
        assert!(handles
            .iter()
            .any(|rect| (rect.height() - SCROLL_WIDTH).abs() < 0.1));
    }
    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn winter_period_covers_24_december_through_5_january_only() {
        assert!(!winter_active_on(day(2026, 12, 23)));
        assert!(winter_active_on(day(2026, 12, 24)));
        assert!(winter_active_on(day(2026, 12, 31)));
        assert!(winter_active_on(day(2027, 1, 1)));
        assert!(winter_active_on(day(2027, 1, 5)));
        assert!(!winter_active_on(day(2027, 1, 6)));
        assert!(winter_active_on(day(2027, 12, 24)));
    }

    #[test]
    fn scheduled_periods_cover_pride_june_and_halloween_day() {
        let pride = THEMES
            .iter()
            .find(|spec| spec.scheme == ColorScheme::Pride)
            .unwrap();
        assert!(pride.period.contains(day(2026, 6, 1)));
        assert!(pride.period.contains(day(2026, 6, 30)));
        assert!(!pride.period.contains(day(2026, 5, 31)));
        assert!(!pride.period.contains(day(2026, 7, 1)));
        assert_eq!(pride.period.days(2026), 30);
        let halloween = THEMES
            .iter()
            .find(|spec| spec.scheme == ColorScheme::Halloween)
            .unwrap();
        assert!(halloween.period.contains(day(2026, 10, 31)));
        assert!(!halloween.period.contains(day(2026, 10, 30)));
        assert!(!halloween.period.contains(day(2026, 11, 1)));
        assert_eq!(halloween.period.days(2026), 1);
    }

    #[test]
    fn automatic_themes_activate_inside_their_period_and_return_to_saved_choice() {
        let resolved =
            resolve_theme_with(ColorScheme::Classic, true, &[], day(2026, 6, 15), THEMES);
        assert_eq!(resolved.configured, ColorScheme::Classic);
        assert_eq!(resolved.effective, ColorScheme::Pride);
        assert_eq!(resolved.active.unwrap().scheme, ColorScheme::Pride);
        assert!(!resolved.active.unwrap().forced);
        let before = resolve_theme_with(ColorScheme::Classic, true, &[], day(2026, 5, 31), THEMES);
        assert_eq!(before.effective, ColorScheme::Classic);
        assert!(before.active.is_none());
        let after = resolve_theme_with(ColorScheme::Classic, true, &[], day(2026, 7, 1), THEMES);
        assert_eq!(after.effective, ColorScheme::Classic);
        assert!(after.active.is_none());
        let halloween =
            resolve_theme_with(ColorScheme::Amber, true, &[], day(2026, 10, 31), THEMES);
        assert_eq!(halloween.effective, ColorScheme::Halloween);
        let next_day = resolve_theme_with(ColorScheme::Amber, true, &[], day(2026, 11, 1), THEMES);
        assert_eq!(next_day.effective, ColorScheme::Amber);
    }

    #[test]
    fn optional_theme_can_be_turned_off_and_re_enabled() {
        let off = resolve_theme_with(
            ColorScheme::Classic,
            true,
            &[ColorScheme::Pride],
            day(2026, 6, 15),
            THEMES,
        );
        assert_eq!(off.effective, ColorScheme::Classic);
        assert!(off.active.is_none());
        assert_eq!(off.disabled.unwrap().scheme, ColorScheme::Pride);
        let on = resolve_theme_with(ColorScheme::Classic, true, &[], day(2026, 6, 15), THEMES);
        assert_eq!(on.effective, ColorScheme::Pride);
        assert!(on.disabled.is_none());
    }

    #[test]
    fn narrower_period_wins_overlapping_optional_theme_and_forced_wins_over_all() {
        let overlap = [
            ThemeSpec {
                scheme: ColorScheme::Pride,
                period: ThemePeriod::Month { month: 6 },
                forced: false,
            },
            ThemeSpec {
                scheme: ColorScheme::Halloween,
                period: ThemePeriod::Day { month: 6, day: 15 },
                forced: false,
            },
        ];
        let day_theme =
            resolve_theme_with(ColorScheme::Classic, true, &[], day(2026, 6, 15), &overlap);
        assert_eq!(day_theme.effective, ColorScheme::Halloween);
        assert_eq!(day_theme.active.unwrap().scheme, ColorScheme::Halloween);
        let month_only =
            resolve_theme_with(ColorScheme::Classic, true, &[], day(2026, 6, 16), &overlap);
        assert_eq!(month_only.effective, ColorScheme::Pride);
        let forced = resolve_theme_with(ColorScheme::Classic, true, &[], day(2026, 6, 15), THEMES);
        assert_eq!(forced.effective, ColorScheme::Pride);
    }

    #[test]
    fn forced_theme_beats_a_narrower_optional_theme_and_equal_width_keeps_user_choice() {
        let forced_wins = [
            ThemeSpec {
                scheme: ColorScheme::Winter,
                period: ThemePeriod::Month { month: 6 },
                forced: true,
            },
            ThemeSpec {
                scheme: ColorScheme::Halloween,
                period: ThemePeriod::Day { month: 6, day: 15 },
                forced: false,
            },
        ];
        let resolved = resolve_theme_with(
            ColorScheme::Classic,
            true,
            &[],
            day(2026, 6, 15),
            &forced_wins,
        );
        assert_eq!(resolved.effective, ColorScheme::Winter);
        assert!(resolved.active.unwrap().forced);

        let equal = [
            ThemeSpec {
                scheme: ColorScheme::Pride,
                period: ThemePeriod::Month { month: 6 },
                forced: false,
            },
            ThemeSpec {
                scheme: ColorScheme::Halloween,
                period: ThemePeriod::Month { month: 6 },
                forced: false,
            },
        ];
        let classic = resolve_theme_with(ColorScheme::Classic, true, &[], day(2026, 6, 15), &equal);
        assert_eq!(classic.effective, ColorScheme::Classic);
        let amber = resolve_theme_with(ColorScheme::Amber, true, &[], day(2026, 6, 15), &equal);
        assert_eq!(amber.effective, ColorScheme::Amber);
    }

    #[test]
    fn forced_winter_theme_cannot_be_turned_off() {
        for configured in [ColorScheme::Amber, ColorScheme::Classic] {
            let shown = resolve_theme_with(
                configured,
                true,
                &[ColorScheme::Winter],
                day(2026, 12, 24),
                THEMES,
            );
            assert_eq!(shown.effective, ColorScheme::Winter);
            assert!(shown.active.unwrap().forced);
            assert!(shown.disabled.is_none());
            let last_day = resolve_theme_with(
                configured,
                true,
                &[ColorScheme::Winter],
                day(2027, 1, 5),
                THEMES,
            );
            assert_eq!(last_day.effective, ColorScheme::Winter);
            let after = resolve_theme_with(
                configured,
                true,
                &[ColorScheme::Winter],
                day(2027, 1, 6),
                THEMES,
            );
            assert_eq!(after.effective, configured);
        }
    }

    #[test]
    fn spring_date_has_no_automatic_theme() {
        set_theme_date_override(Some(day(2026, 3, 15)));
        assert_eq!(
            effective_theme(ColorScheme::Amber, true, &[]),
            ColorScheme::Amber
        );
        set_theme_date_override(Some(day(2026, 6, 10)));
        assert_eq!(
            effective_theme(ColorScheme::Classic, true, &[]),
            ColorScheme::Pride
        );
        set_theme_date_override(Some(day(2026, 12, 24)));
        assert_eq!(
            effective_theme(ColorScheme::Classic, true, &[ColorScheme::Winter]),
            ColorScheme::Winter
        );
        set_theme_date_override(None);
    }

    #[test]
    fn winter_palette_is_frost_blue_without_amber() {
        assert_eq!(WINTER.accent, Color32::from_rgb(159, 199, 232));
        assert_eq!(WINTER.text_strong, Color32::from_rgb(232, 242, 251));
        let amber = AMBER.accent;
        for colour in [
            WINTER.sidebar,
            WINTER.bg,
            WINTER.panel,
            WINTER.card,
            WINTER.card_hover,
            WINTER.card_selected,
            WINTER.input,
            WINTER.line,
            WINTER.line_strong,
            WINTER.text,
            WINTER.text_strong,
            WINTER.muted,
            WINTER.label_muted,
            WINTER.accent,
            WINTER.accent_hover,
            WINTER.accent_dim,
            WINTER.on_accent,
            WINTER.red,
            WINTER.red_dim,
            WINTER.blue,
            WINTER.scroll_track,
            WINTER.scroll_handle,
            WINTER.scroll_handle_hover,
        ] {
            assert_ne!(colour, amber);
            assert_ne!(colour, AMBER.accent_hover);
            assert_ne!(colour, AMBER.scroll_handle_hover);
            assert_ne!(colour, AMBER.accent_dim);
        }
    }

    #[test]
    fn stored_seasonal_value_outside_its_period_falls_back_to_amber() {
        assert_eq!(
            effective_theme_for(ColorScheme::Winter, true, &[], day(2026, 7, 1)),
            ColorScheme::Amber
        );
        assert_eq!(
            effective_theme_for(ColorScheme::Pride, true, &[], day(2026, 7, 1)),
            ColorScheme::Amber
        );
        assert_eq!(
            effective_theme_for(ColorScheme::Classic, true, &[], day(2026, 7, 1)),
            ColorScheme::Classic
        );
    }

    #[test]
    fn winter_palette_meets_text_contrast() {
        fn luminance(colour: Color32) -> f64 {
            let channel = |value: u8| {
                let value = value as f64 / 255.0;
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(colour.r())
                + 0.7152 * channel(colour.g())
                + 0.0722 * channel(colour.b())
        }
        fn contrast(a: Color32, b: Color32) -> f64 {
            let (la, lb) = (luminance(a), luminance(b));
            (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
        }
        for surface in [WINTER.bg, WINTER.panel, WINTER.card] {
            for text in [
                WINTER.text,
                WINTER.text_strong,
                WINTER.muted,
                WINTER.label_muted,
                WINTER.accent,
            ] {
                assert!(
                    contrast(text, surface) >= 4.5,
                    "contrast {text:?} on {surface:?}"
                );
            }
        }
        assert!(contrast(WINTER.on_accent, WINTER.accent) >= 4.5);
        assert!(contrast(WINTER.text, WINTER.accent_dim) >= 4.5);
        assert!(contrast(WINTER.text, WINTER.card_selected) >= 4.5);
        for palette in [PRIDE, HALLOWEEN, EASTER, VALENTINE, APRIL_FOOLS] {
            for surface in [palette.bg, palette.panel, palette.card] {
                for text in [
                    palette.text,
                    palette.text_strong,
                    palette.muted,
                    palette.label_muted,
                    palette.accent,
                ] {
                    assert!(
                        contrast(text, surface) >= 4.5,
                        "contrast {text:?} on {surface:?}"
                    );
                }
            }
            assert!(contrast(palette.on_accent, palette.accent) >= 4.5);
            assert!(contrast(palette.text, palette.accent_dim) >= 4.5);
            assert!(contrast(palette.text, palette.card_selected) >= 4.5);
        }
    }

    #[test]
    fn easter_sunday_matches_fixed_dates_including_leap_years() {
        let expected = [
            (2000, 4, 23),
            (2019, 4, 21),
            (2020, 4, 12),
            (2024, 3, 31),
            (2025, 4, 20),
            (2026, 4, 5),
            (2027, 3, 28),
            (2028, 4, 16),
            (2038, 4, 25),
        ];
        for (year, month, day_of_month) in expected {
            assert_eq!(
                easter_sunday(year),
                Some(day(year, month, day_of_month)),
                "Easter {year}"
            );
        }
    }

    #[test]
    fn easter_theme_covers_good_friday_through_easter_monday() {
        // 2026: Easter Sunday is 5 April.
        let period = ThemePeriod::EasterWeekend;
        assert!(!period.contains(day(2026, 4, 2)));
        assert!(period.contains(day(2026, 4, 3)));
        assert!(period.contains(day(2026, 4, 4)));
        assert!(period.contains(day(2026, 4, 5)));
        assert!(period.contains(day(2026, 4, 6)));
        assert!(!period.contains(day(2026, 4, 7)));
        assert_eq!(period.days(2026), 4);
        // Leap year 2024: Easter Sunday is 31 March.
        assert!(period.contains(day(2024, 3, 29)));
        assert!(period.contains(day(2024, 4, 1)));
        assert!(!period.contains(day(2024, 3, 28)));
        assert!(!period.contains(day(2024, 4, 2)));
        let easter = THEMES
            .iter()
            .find(|spec| spec.scheme == ColorScheme::Easter)
            .unwrap();
        assert!(!easter.forced);
        let resolved = resolve_theme_with(ColorScheme::Classic, true, &[], day(2026, 4, 5), THEMES);
        assert_eq!(resolved.effective, ColorScheme::Easter);
        let next = resolve_theme_with(ColorScheme::Classic, true, &[], day(2026, 4, 7), THEMES);
        assert_eq!(next.effective, ColorScheme::Classic);
    }

    #[test]
    fn valentine_theme_is_active_only_on_14_february() {
        let valentine = THEMES
            .iter()
            .find(|spec| spec.scheme == ColorScheme::Valentine)
            .unwrap();
        assert!(!valentine.forced);
        assert!(!valentine.period.contains(day(2026, 2, 13)));
        assert!(valentine.period.contains(day(2026, 2, 14)));
        assert!(!valentine.period.contains(day(2026, 2, 15)));
        // Also works in leap year 2028.
        assert!(valentine.period.contains(day(2028, 2, 14)));
        let resolved = resolve_theme_with(ColorScheme::Amber, true, &[], day(2028, 2, 14), THEMES);
        assert_eq!(resolved.effective, ColorScheme::Valentine);
    }

    #[test]
    fn april_fools_theme_is_active_only_on_1_april() {
        let april = THEMES
            .iter()
            .find(|spec| spec.scheme == ColorScheme::AprilFools)
            .unwrap();
        assert!(!april.forced);
        assert!(!april.period.contains(day(2026, 3, 31)));
        assert!(april.period.contains(day(2026, 4, 1)));
        assert!(!april.period.contains(day(2026, 4, 2)));
        let before = resolve_theme_with(ColorScheme::Classic, true, &[], day(2026, 3, 31), THEMES);
        assert_eq!(before.effective, ColorScheme::Classic);
        let on = resolve_theme_with(ColorScheme::Classic, true, &[], day(2026, 4, 1), THEMES);
        assert_eq!(on.effective, ColorScheme::AprilFools);
        assert_eq!(on.active.unwrap().scheme, ColorScheme::AprilFools);
        let after = resolve_theme_with(ColorScheme::Classic, true, &[], day(2026, 4, 2), THEMES);
        assert_eq!(after.effective, ColorScheme::Classic);
        let off = resolve_theme_with(
            ColorScheme::Classic,
            true,
            &[ColorScheme::AprilFools],
            day(2026, 4, 1),
            THEMES,
        );
        assert_eq!(off.effective, ColorScheme::Classic);
        assert_eq!(off.disabled.unwrap().scheme, ColorScheme::AprilFools);
    }

    #[test]
    fn month_length_and_range_days_handle_leap_years_and_year_change() {
        assert_eq!(ThemePeriod::Month { month: 2 }.days(2024), 29);
        assert_eq!(ThemePeriod::Month { month: 2 }.days(2025), 28);
        assert_eq!(ThemePeriod::Month { month: 2 }.days(2028), 29);
        assert_eq!(ThemePeriod::Month { month: 2 }.days(2000), 29);
        assert_eq!(ThemePeriod::Month { month: 12 }.days(2026), 31);
        let leap_range = ThemePeriod::Range {
            start: (2, 28),
            end: (3, 1),
        };
        assert_eq!(leap_range.days(2024), 3);
        assert!(leap_range.contains(day(2024, 2, 29)));
        assert_eq!(leap_range.days(2025), 2);
        assert!(NaiveDate::from_ymd_opt(2025, 2, 29).is_none());
        let winter = ThemePeriod::Range {
            start: (12, 24),
            end: (1, 5),
        };
        // 2027 ends on a Friday, 2028 is a leap year.
        assert_eq!(winter.days(2027), 13);
        assert!(winter.contains(day(2027, 12, 31)));
        assert!(winter.contains(day(2028, 1, 1)));
        assert!(winter.contains(day(2028, 1, 5)));
        assert!(!winter.contains(day(2028, 1, 6)));
        // Leap day 29 February is not inside any built-in period.
        let leap = resolve_theme_with(ColorScheme::Amber, true, &[], day(2028, 2, 29), THEMES);
        assert_eq!(leap.effective, ColorScheme::Amber);
    }

    #[test]
    fn master_switch_turns_optional_themes_off_but_keeps_forced_winter() {
        for (date, scheme) in [
            (day(2026, 6, 15), ColorScheme::Pride),
            (day(2026, 10, 31), ColorScheme::Halloween),
            (day(2026, 4, 5), ColorScheme::Easter),
            (day(2026, 2, 14), ColorScheme::Valentine),
            (day(2026, 4, 1), ColorScheme::AprilFools),
        ] {
            let on = resolve_theme_with(ColorScheme::Classic, true, &[], date, THEMES);
            assert_eq!(on.effective, scheme);
            let off = resolve_theme_with(ColorScheme::Classic, false, &[], date, THEMES);
            assert_eq!(off.effective, ColorScheme::Classic);
            assert!(off.active.is_none());
            assert_eq!(off.disabled.unwrap().scheme, scheme);
        }
        let winter_off =
            resolve_theme_with(ColorScheme::Classic, false, &[], day(2026, 12, 24), THEMES);
        assert_eq!(winter_off.effective, ColorScheme::Winter);
        assert!(winter_off.active.unwrap().forced);
        let after_winter =
            resolve_theme_with(ColorScheme::Classic, false, &[], day(2027, 1, 6), THEMES);
        assert_eq!(after_winter.effective, ColorScheme::Classic);
    }

    #[test]
    fn every_optional_theme_can_be_switched_off_individually() {
        let optional = optional_themes();
        assert!(optional.len() >= 4);
        for spec in &optional {
            let sample = match spec.period {
                ThemePeriod::Month { month } => day(2026, month, 15),
                ThemePeriod::Day { month, day: d } => day(2026, month, d),
                ThemePeriod::Range { start, .. } => day(2026, start.0, start.1),
                ThemePeriod::EasterWeekend => easter_sunday(2026).unwrap(),
            };
            let off = resolve_theme_with(ColorScheme::Amber, true, &[spec.scheme], sample, THEMES);
            assert_eq!(off.effective, ColorScheme::Amber, "{}", spec.label());
            assert!(off.active.is_none());
            let on = resolve_theme_with(ColorScheme::Amber, true, &[], sample, THEMES);
            assert_eq!(on.active, Some(ThemeMatch::from(spec)), "{}", spec.label());
        }
        // Forced winter stays out of the optional list.
        assert!(optional.iter().all(|spec| !spec.forced));
        assert!(optional
            .iter()
            .all(|spec| spec.scheme != ColorScheme::Winter));
    }

    #[test]
    fn every_scheme_has_a_distinct_palette_and_tui_accents() {
        let schemes = [
            ColorScheme::Amber,
            ColorScheme::Classic,
            ColorScheme::Winter,
            ColorScheme::Pride,
            ColorScheme::Halloween,
            ColorScheme::Easter,
            ColorScheme::Valentine,
            ColorScheme::AprilFools,
        ];
        for (index, current) in schemes.iter().enumerate() {
            for other in &schemes[index + 1..] {
                assert_ne!(
                    current.palette().accent,
                    other.palette().accent,
                    "{} and {} share an accent",
                    current.label(),
                    other.label()
                );
            }
            let previous = scheme();
            set_scheme(*current);
            assert_eq!(palette().accent, current.palette().accent);
            assert!(!tui().accent.is_empty());
            set_scheme(previous);
        }
    }
}
