//! The widgets that more than one pane uses, each written once as a plain function over
//! plain state.

use base::TeamColor;
use egui::Color32;
use record::item::Level;

pub mod search;
pub mod table;

/// The colour of a log level, the same in the logs, on the timeline and in the filter.
pub fn level_color(level: Level) -> Color32 {
    match level {
        Level::Error => Color32::from_rgb(0xef, 0x44, 0x44),
        Level::Warn => Color32::from_rgb(0xf5, 0x9e, 0x0b),
        Level::Info => Color32::from_rgb(0xd1, 0xd5, 0xdb),
        Level::Debug => Color32::from_rgb(0x9c, 0xa3, 0xaf),
        Level::Trace => Color32::from_rgb(0x6b, 0x72, 0x80),
    }
}

pub fn level_name(level: Level) -> &'static str {
    match level {
        Level::Error => "error",
        Level::Warn => "warn",
        Level::Info => "info",
        Level::Debug => "debug",
        Level::Trace => "trace",
    }
}

pub const LEVELS: [Level; 5] = [Level::Error, Level::Warn, Level::Info, Level::Debug, Level::Trace];

/// The colour a team is shown in everywhere outside the recorded drawings, which bring
/// their own.
pub fn team_color(team: TeamColor) -> Color32 {
    match team {
        TeamColor::Yellow => Color32::from_rgb(0xfd, 0xe0, 0x47),
        TeamColor::Blue => Color32::from_rgb(0x3b, 0x82, 0xf6),
    }
}
