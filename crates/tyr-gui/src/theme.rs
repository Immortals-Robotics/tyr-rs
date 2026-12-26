//! How the window looks: one palette, the fonts, and egui's style made from them. The palette is
//! Tailwind's zinc with a sky blue, as in the TyrSharp GUI. No other file names a colour by its
//! numbers, except `panes::field::scene`, whose colours are those of recorded drawings.

use std::sync::Arc;

use egui::epaint::text::{FontTweak, VariationCoords};
use egui::style::{HandleShape, ScrollStyle, Selection, WidgetVisuals, Widgets};
use egui::{
    Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Shadow, Stroke, TextStyle,
    vec2,
};

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

// The greys, from the text down to what is behind the panes.
pub const TEXT_STRONG: Color32 = rgb(0xfafafa);
pub const TEXT: Color32 = rgb(0xe4e4e7);
pub const TEXT_WEAK: Color32 = rgb(0xa1a1aa);
pub const TEXT_FAINT: Color32 = rgb(0x71717a);
const LIFTED: Color32 = rgb(0x52525b);
const RAISED: Color32 = rgb(0x3f3f46);
/// Buttons, and lines between things.
pub const SURFACE: Color32 = rgb(0x27272a);
/// Every other row of a table.
pub const STRIPE: Color32 = rgb(0x1f1f23);
pub const PANE: Color32 = rgb(0x18181b);
/// Behind the panes: the bars of the window and the tabs. Also inside text fields.
pub const BACK: Color32 = rgb(0x0c0c0e);

/// What is chosen, switched on or pointed at.
pub const ACCENT: Color32 = rgb(0x0ea5e9);
const ACCENT_DEEP: Color32 = rgb(0x075985);
const ACCENT_PALE: Color32 = rgb(0xe0f2fe);

// What a colour says is the same in every pane.
pub const GOOD: Color32 = rgb(0x4ade80);
pub const WARN: Color32 = rgb(0xfbbf24);
pub const BAD: Color32 = rgb(0xf87171);
pub const STOP: Color32 = rgb(0xdc2626);
/// Behind the state of the robots while an emergency stop is set.
pub const STOPPED: Color32 = rgb(0x5c1414);
/// Edited here, and not yet as others have it.
pub const EDITED: Color32 = rgb(0xf472b6);
/// By hand, and not by the AI.
pub const HAND: Color32 = rgb(0xe879f9);
pub const BENCH: Color32 = rgb(0xfb923c);
pub const INFO: Color32 = rgb(0x60a5fa);
pub const CONFIG: Color32 = rgb(0xc084fc);
pub const MODULE: Color32 = rgb(0x64748b);
pub const DRAWING: Color32 = rgb(0x5eead4);
pub const PLOT: Color32 = rgb(0xc4b5fd);
pub const YELLOW: Color32 = rgb(0xfde047);
pub const BLUE: Color32 = rgb(0x3b82f6);

/// The states of a game, as wide bands under a white text.
pub const STATE_UNKNOWN: Color32 = RAISED;
pub const STATE_HALT: Color32 = rgb(0x991b1b);
pub const STATE_STOP: Color32 = rgb(0x92400e);
pub const STATE_RUNNING: Color32 = rgb(0x166534);
pub const STATE_OTHER: Color32 = rgb(0x475569);

/// Behind the lines of a chart.
pub const GRID: Color32 = RAISED;
/// Lines of a chart. Blue and yellow are missing: they stand for the teams.
pub const SERIES: [Color32; 6] =
    [rgb(0x00a888), rgb(0xe76624), rgb(0x9887ef), rgb(0x0aac23), rgb(0xe24d8b), rgb(0xeb6263)];

pub const BALL: Color32 = rgb(0xff7a1a);
/// The runners of a play, on the carpet.
pub const RUNNERS: [Color32; 9] = [
    rgb(0x4fc3f7),
    rgb(0xffd54f),
    rgb(0xce93d8),
    rgb(0xa5d6a7),
    rgb(0xf48fb1),
    rgb(0x4dd0c1),
    rgb(0xffab91),
    rgb(0x9fa8da),
    rgb(0xdce775),
];

/// A box over the field.
pub const OVER_FIELD: Color32 = Color32::from_rgba_premultiplied(18, 18, 20, 215);

const BODY: f32 = 13.0;
const SMALL: f32 = 11.0;
const MONO: f32 = 12.5;

const SEMIBOLD: &str = "semibold";

pub fn small() -> FontId {
    FontId::proportional(SMALL)
}

/// For the few words that must be found at a glance.
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}

pub fn apply(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(style);
}

fn fonts() -> FontDefinitions {
    let weight =
        |weight: f32| FontTweak { coords: VariationCoords::new([(b"wght", weight)]), ..Default::default() };
    const INTER: &[u8] = include_bytes!("../fonts/Inter.ttf");
    const JETBRAINS: &[u8] = include_bytes!("../fonts/JetBrainsMono.ttf");
    const AWESOME: &[u8] = include_bytes!("../fonts/FontAwesomeSolid.ttf");
    let icons = FontTweak { scale: 0.92, ..Default::default() };
    let own = [
        ("inter", INTER, weight(430.0)),
        ("inter semibold", INTER, weight(620.0)),
        ("jetbrains mono", JETBRAINS, weight(430.0)),
        ("font awesome", AWESOME, icons),
    ];
    // What egui brings stays behind them, for the signs they lack.
    let mut fonts = FontDefinitions::default();
    for (name, bytes, tweak) in own {
        fonts.font_data.insert(name.into(), Arc::new(FontData::from_static(bytes).tweak(tweak)));
    }
    let fallback = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    fonts.families.insert(FontFamily::Name(SEMIBOLD.into()), fallback);
    for (family, first) in [
        (FontFamily::Proportional, "inter"),
        (FontFamily::Name(SEMIBOLD.into()), "inter semibold"),
        (FontFamily::Monospace, "jetbrains mono"),
    ] {
        let names = fonts.families.entry(family).or_default();
        names.splice(0..0, [first.into(), "font awesome".into()]);
    }
    fonts
}

fn style(style: &mut egui::Style) {
    style.text_styles = [
        (TextStyle::Small, FontId::proportional(SMALL)),
        (TextStyle::Body, FontId::proportional(BODY)),
        (TextStyle::Button, FontId::proportional(BODY)),
        (TextStyle::Heading, semibold(15.0)),
        (TextStyle::Monospace, FontId::monospace(MONO)),
    ]
    .into();
    style.animation_time = 0.06;

    let spacing = &mut style.spacing;
    spacing.item_spacing = vec2(6.0, 4.0);
    spacing.button_padding = vec2(7.0, 3.0);
    spacing.interact_size = vec2(24.0, 22.0);
    spacing.indent = 16.0;
    spacing.window_margin = Margin::same(8);
    spacing.menu_margin = Margin::same(8);
    spacing.slider_rail_height = 4.0;
    spacing.scroll = ScrollStyle {
        bar_width: 9.0,
        floating_width: 4.0,
        foreground_color: false,
        dormant_handle_opacity: 0.6,
        ..ScrollStyle::floating()
    };

    let visuals = &mut style.visuals;
    visuals.widgets = widgets();
    visuals.selection = Selection { bg_fill: ACCENT_DEEP, stroke: Stroke::new(1.0, ACCENT_PALE) };
    visuals.weak_text_color = Some(TEXT_WEAK);
    visuals.hyperlink_color = ACCENT;
    visuals.faint_bg_color = STRIPE;
    visuals.extreme_bg_color = BACK;
    visuals.warn_fg_color = WARN;
    visuals.error_fg_color = BAD;
    visuals.panel_fill = PANE;
    visuals.window_fill = rgb(0x1f1f23);
    visuals.window_stroke = Stroke::new(1.0, RAISED);
    visuals.window_corner_radius = CornerRadius::same(6);
    visuals.menu_corner_radius = CornerRadius::same(5);
    let shadow = Shadow { offset: [0, 6], blur: 16, spread: 0, color: Color32::from_black_alpha(120) };
    (visuals.window_shadow, visuals.popup_shadow) = (shadow, shadow);
    visuals.indent_has_left_vline = false;
    visuals.slider_trailing_fill = true;
    visuals.handle_shape = HandleShape::Circle;
}

fn widgets() -> Widgets {
    let radius = CornerRadius::same(4);
    let look = |fill: Color32, border: Option<Color32>, text: Color32| WidgetVisuals {
        bg_fill: fill,
        weak_bg_fill: fill,
        bg_stroke: border.map_or(Stroke::NONE, |border| Stroke::new(1.0, border)),
        corner_radius: radius,
        fg_stroke: Stroke::new(1.0, text),
        expansion: 0.0,
    };
    Widgets {
        noninteractive: look(PANE, Some(SURFACE), TEXT),
        // The filled part is what a checkbox and the rail of a slider have, on any ground.
        inactive: WidgetVisuals { bg_fill: RAISED, ..look(SURFACE, None, TEXT) },
        hovered: WidgetVisuals { bg_fill: LIFTED, ..look(RAISED, Some(LIFTED), TEXT_STRONG) },
        active: look(LIFTED, Some(TEXT_FAINT), TEXT_STRONG),
        open: look(RAISED, Some(LIFTED), TEXT_STRONG),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Prevents: a sign that shows as an empty box, or as one of the private signs that the text
    /// fonts have at the same place.
    #[test]
    fn every_sign_comes_from_the_icon_font() {
        let ctx = egui::Context::default();
        apply(&ctx);
        let mut output = ctx.run_ui(Default::default(), |ui| {
            ui.fonts_mut(|fonts| {
                for icon in crate::widgets::icons::ALL {
                    let sign = icon.chars().next().unwrap();
                    let families = [FontId::proportional(13.0), FontId::monospace(13.0), semibold(13.0)];
                    assert!(families.iter().all(|font| fonts.has_glyph(font, sign)), "{:x}", sign as u32);
                    // The text fonts differ in all their widths, and the one behind them is the same.
                    let widths = families.map(|font| fonts.glyph_width(&font, sign));
                    assert_eq!(widths, [widths[0]; 3], "{:x} is not of the icon font", sign as u32);
                }
            });
        });
        output.textures_delta.clear();
    }
}
