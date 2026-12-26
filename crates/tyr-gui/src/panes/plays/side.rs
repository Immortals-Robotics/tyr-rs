//! The list of plays, and the properties of the one that is chosen.

use base::field::FieldGeometry;
use base::{Duration, Vec2};
use egui::{Button, Color32, ComboBox, DragValue, Grid, RichText, ScrollArea, Slider, TextEdit, Ui, vec2};
use playbook::{
    After, Fault, Lift, MAX_BALL_SPEED, MAX_PLAYS, MAX_RUNNERS, Play, Playbook, Point, Timing, faults, letter,
};

use super::canvas::runner_color;
use super::edit;
use crate::theme;
use crate::widgets::icons;

const FULL: &str = "There is no room for another play";
const FAULT: Color32 = theme::BAD;

/// What the side works on in one frame.
pub struct Side<'a> {
    pub book: &'a mut Playbook,
    pub chosen: &'a mut usize,
    pub selected: &'a mut Option<Point>,
    /// Where the free kick is, in the frame of the play.
    pub ball: Vec2,
    pub field: &'a FieldGeometry,
    pub timing: Option<&'a Timing>,
}

impl Side<'_> {
    fn choose(&mut self, index: usize) {
        *self.chosen = index;
        *self.selected = None;
    }
}

/// How often each play is chosen for a ball at `ball` by a full team, or `None` when it does not fit.
fn chances(book: &Playbook, field: &FieldGeometry, ball: Vec2) -> Vec<Option<f32>> {
    let fits = |play: &Play| play.weight > 0.0 && play.covers(ball) && faults(play, field).is_empty();
    let weights: Vec<_> = book.list.iter().map(|play| fits(play).then_some(play.weight)).collect();
    let total: f32 = weights.iter().flatten().sum();
    weights.iter().map(|weight| weight.map(|weight| weight / total)).collect()
}

pub fn list(ui: &mut Ui, side: &mut Side<'_>) {
    ui.horizontal(|ui| {
        ui.strong("Plays");
        ui.checkbox(&mut side.book.enabled, "in use")
            .on_hover_text("Off: the AI takes every free kick without a play");
    });
    buttons(ui, side);
    let chances = chances(side.book, side.field, side.ball);
    if side.book.list.is_empty() {
        ui.weak("No plays yet. New makes one.");
    }
    let width = ui.available_width();
    ScrollArea::vertical().id_salt("list").max_height(0.42 * ui.available_height()).show(ui, |ui| {
        ui.set_width(width);
        for (index, chance) in chances.iter().enumerate() {
            // The menu of a row before may have deleted a play.
            if index < side.book.list.len() {
                row(ui, side, index, *chance);
            }
        }
    });
}

fn row(ui: &mut Ui, side: &mut Side<'_>, index: usize, chance: Option<f32>) {
    let play = &mut side.book.list[index];
    let is_faulty = !faults(play, side.field).is_empty();
    let mut name = RichText::new(play.name.as_str());
    if is_faulty {
        name = name.color(FAULT);
    } else if play.weight <= 0.0 && *side.chosen != index {
        name = name.weak();
    }
    let row = ui.horizontal(|ui| {
        let right = 88.0;
        let size = vec2((ui.available_width() - right).max(40.0), ui.spacing().interact_size.y);
        // The empty text on the right keeps the name on the left.
        let button = Button::selectable(*side.chosen == index, name).right_text("").truncate().min_size(size);
        let response = ui.add_sized(size, button);
        let hint = match (is_faulty, play.weight > 0.0) {
            (true, _) => "It has a mistake, so the AI never chooses it",
            (_, false) => "Its weight is 0, so the AI never chooses it",
            _ => "",
        };
        let response = if hint.is_empty() { response } else { response.on_hover_text(hint) };
        ui.add_sized(
            [40.0, 22.0],
            DragValue::new(&mut play.weight).range(0.0..=100.0).speed(0.2).max_decimals(1),
        )
        .on_hover_text("The weight: how often it is chosen, against the others that fit");
        if let Some(chance) = chance {
            ui.weak(format!("{:.0}%", 100.0 * chance))
                .on_hover_text("How often the AI chooses it for a free kick where the ball is now");
        }
        response
    });
    let response = row.inner;
    if response.clicked() || response.secondary_clicked() {
        side.choose(index);
    }
    response.context_menu(|ui| {
        move_buttons(ui, side, index);
        ui.separator();
        copy_buttons(ui, side);
    });
}

fn buttons(ui: &mut Ui, side: &mut Side<'_>) {
    ui.horizontal_wrapped(|ui| {
        let has_room = side.book.list.len() < MAX_PLAYS;
        if ui
            .add_enabled(has_room, Button::new(icons::with(icons::ADD, "New")))
            .on_disabled_hover_text(FULL)
            .clicked()
        {
            new(side);
        }
        copy_buttons(ui, side);
    });
}

fn copy_buttons(ui: &mut Ui, side: &mut Side<'_>) {
    let count = side.book.list.len();
    let is_chosen = *side.chosen < count;
    let copy =
        ui.add_enabled(is_chosen && count < MAX_PLAYS, Button::new(icons::with(icons::COPY, "Duplicate")));
    if copy.on_hover_text("Ctrl+D").on_disabled_hover_text(FULL).clicked() {
        duplicate(side);
    }
    let delete = ui.add_enabled(is_chosen, Button::new(icons::with(icons::DELETE, "Delete")));
    if delete.on_hover_text("Undo brings it back").clicked() {
        side.book.list.remove(*side.chosen);
        side.choose((*side.chosen).min(count.saturating_sub(2)));
    }
}

/// The order is for people: the AI looks at the weights only.
fn move_buttons(ui: &mut Ui, side: &mut Side<'_>, index: usize) {
    let below = Some(index + 1).filter(|below| *below < side.book.list.len());
    for (name, to) in [("Move up", index.checked_sub(1)), ("Move down", below)] {
        if ui.add_enabled(to.is_some(), Button::new(name)).clicked()
            && let Some(to) = to
        {
            side.book.list.swap(index, to);
            *side.chosen = to;
        }
    }
}

fn new(side: &mut Side<'_>) {
    let name = edit::free_name(side.book, "new play");
    let mut play = Play { name: name.as_str().into(), ..Play::default() };
    edit::add_runner(&mut play, Vec2::new(1000.0, 0.0), side.field);
    let target = play.ball.target;
    edit::append(&mut play, 0, target, side.field);
    insert(side, play);
}

/// Puts a copy of the chosen play below it.
pub fn duplicate(side: &mut Side<'_>) {
    let Some(play) = side.book.list.get(*side.chosen) else { return };
    let name = edit::free_name(side.book, play.name.as_str());
    let copy = Play { name: name.as_str().into(), ..*play };
    insert(side, copy);
}

/// Puts it below the chosen play, where the list shows it, and chooses it.
fn insert(side: &mut Side<'_>, play: Play) {
    let index = (*side.chosen + 1).min(side.book.list.len());
    if side.book.list.insert(index, play) {
        side.choose(index);
    }
}

pub fn properties(ui: &mut Ui, side: &mut Side<'_>) {
    let Some(play) = side.book.list.get(*side.chosen).copied() else { return };
    let mut edited = play;
    let width = ui.available_width();
    ScrollArea::vertical().id_salt("properties").auto_shrink([false, false]).show(ui, |ui| {
        // Or a long line would make the whole side wider.
        ui.set_max_width(width);
        mistakes(ui, &play, side);
        Grid::new("play").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
            ui.label("Name");
            let mut name = edited.name.to_string();
            if ui.add(TextEdit::singleline(&mut name).desired_width(f32::INFINITY).char_limit(32)).changed() {
                edited.name = name.as_str().into();
            }
            ui.end_row();
            ui.label("Stay back").on_hover_text("Defenders that stay beside the goalkeeper");
            ui.horizontal(|ui| {
                for count in 0..=2 {
                    ui.selectable_value(&mut edited.defenders, count, count.to_string());
                }
                ui.weak(format!("needs {} robots", edited.robots()));
            });
            ui.end_row();
            kick(ui, &mut edited);
        });
        ui.add_space(4.0);
        runners(ui, &mut edited, side);
    });
    if edited != play {
        side.book.list[*side.chosen] = edited;
    }
}

fn mistakes(ui: &mut Ui, play: &Play, side: &mut Side<'_>) {
    for fault in faults(play, side.field).iter() {
        let text = RichText::new(fault.to_string()).color(FAULT);
        let at = match *fault {
            Fault::Outside(point) | Fault::InPenaltyArea(point) => Some(point),
            Fault::Collide(runner, _) => Some(Point { runner, index: 0 }),
            _ => None,
        };
        if ui.add(egui::Label::new(text).wrap().sense(egui::Sense::click())).clicked() && at.is_some() {
            *side.selected = at;
        }
    }
}

fn kick(ui: &mut Ui, play: &mut Play) {
    ui.label("Kick");
    ui.horizontal(|ui| {
        ui.selectable_value(&mut play.ball.lift, Lift::Flat, "Flat");
        ui.selectable_value(&mut play.ball.lift, Lift::Chip, "Chip");
    });
    ui.end_row();
    match play.ball.lift {
        Lift::Flat => {
            ui.label("Speed there").on_hover_text("How fast the ball still is at the target");
            let mut speed = play.ball.speed / 1000.0;
            let slider = Slider::new(&mut speed, 0.0..=MAX_BALL_SPEED / 1000.0).suffix(" m/s").step_by(0.1);
            if ui.add(slider).changed() {
                play.ball.speed = speed * 1000.0;
            }
        }
        Lift::Chip => {
            ui.label("Flies").on_hover_text("How much of the way to the target it flies before it bounces");
            let mut percent = play.ball.flight * 100.0;
            if ui.add(Slider::new(&mut percent, 10.0..=100.0).suffix("%").step_by(5.0)).changed() {
                play.ball.flight = percent / 100.0;
            }
        }
    }
    ui.end_row();
}

fn after_name(after: After) -> &'static str {
    match after {
        After::Receive => "waits for the ball",
        After::Stay => "stays in the way",
        After::Free => "is free",
    }
}

fn runners(ui: &mut Ui, play: &mut Play, side: &mut Side<'_>) {
    ui.horizontal(|ui| {
        ui.strong("Runners");
        let has_room = play.runners.len() < MAX_RUNNERS;
        if ui.add_enabled(has_room, Button::new(icons::with(icons::ADD, "Add"))).clicked() {
            let start = edit::free_start(play, side.field);
            *side.selected = edit::add_runner(play, start, side.field);
        }
    });
    let mut removed = None;
    for slot in 0..play.runners.len() {
        let is_selected = side.selected.is_some_and(|point| usize::from(point.runner) == slot);
        let runner = &mut play.runners[slot];
        ui.horizontal(|ui| {
            let name = RichText::new(letter(slot as u8).to_string()).color(runner_color(slot)).strong();
            let text = format!(" {}", after_name(runner.after));
            let mut job = egui::text::LayoutJob::default();
            for part in [name, RichText::new(text)] {
                part.append_to(&mut job, ui.style(), egui::FontSelection::Default, egui::Align::Center);
            }
            if ui.selectable_label(is_selected, job).clicked() {
                *side.selected = (!is_selected).then_some(Point { runner: slot as u8, index: 0 });
            }
            if let Some(timing) = side.timing.filter(|_| !runner.run.is_empty()) {
                let (start, end) = timing.runs[slot];
                ui.weak(format!("{:.1} s", (end - start).as_secs_f32()))
                    .on_hover_text("How long its run takes");
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icons::cross_button(ui, "Delete this runner").clicked() {
                    removed = Some(slot);
                }
            });
        });
        if is_selected {
            ui.indent(("runner", slot), |ui| runner_properties(ui, play, slot, side));
        }
    }
    if let Some(slot) = removed {
        *side.selected = edit::remove(play, Point { runner: slot as u8, index: 0 });
    }
}

fn runner_properties(ui: &mut Ui, play: &mut Play, slot: usize, side: &mut Side<'_>) {
    Grid::new(("runner", slot)).num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
        let runner = &mut play.runners[slot];
        ui.label("At the end");
        ComboBox::from_id_salt("after").selected_text(after_name(runner.after)).show_ui(ui, |ui| {
            for after in [After::Receive, After::Stay, After::Free] {
                ui.selectable_value(&mut runner.after, after, after_name(after));
            }
        });
        ui.end_row();
        ui.label("Early by").on_hover_text("How long before the ball it is there");
        let mut seconds = runner.early.as_secs_f32();
        let drag = DragValue::new(&mut seconds).range(0.0..=3.0).speed(0.01).max_decimals(2).suffix(" s");
        if ui.add(drag).changed() {
            runner.early = Duration::from_millis((seconds * 1000.0).round() as i64);
        }
        ui.end_row();
        ui.label("Optional").on_hover_text(
            "The play does without it when there are too few robots, and the kick does not wait for it",
        );
        ui.checkbox(&mut runner.optional, "");
        ui.end_row();
        if let Some(point) = *side.selected
            && let Some(at) = edit::place(play, point)
        {
            ui.label(if point.index == 0 { "Start".to_string() } else { format!("Point {}", point.index) });
            let mut to = at;
            ui.horizontal(|ui| {
                for value in to.as_mut() {
                    ui.add(DragValue::new(value).speed(10.0).max_decimals(0));
                }
            });
            if to != at {
                *play = edit::moved(play, edit::Part::Point(point), to, side.field);
            }
            ui.end_row();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chances_are_those_of_the_plays_that_fit() {
        let field = FieldGeometry::DIVISION_A;
        let mut book = Playbook::default();
        for weight in [10.0, 0.0, 30.0, 50.0] {
            assert!(book.list.push(Play { weight, ..Play::default() }));
        }
        book.list[3].area.min.x = 3000.0;
        let ball = Vec2::new(1000.0, 1000.0);
        assert_eq!(chances(&book, &field, ball), [Some(0.25), None, Some(0.75), None]);
        // And the AI thinks so too.
        let mut rng = base::rng::Rng::new(1);
        let chosen = (0..2000).filter_map(|_| playbook::choose(&book, &field, ball, 11, &mut rng));
        let first = chosen.filter(|index| *index == 0).count() as f32 / 2000.0;
        assert!((first - 0.25).abs() < 0.05, "{first}");
    }

    #[test]
    fn a_new_play_can_be_used_and_a_copy_stands_below_its_original() {
        let field = FieldGeometry::DIVISION_A;
        let mut book = Playbook::default();
        let (mut chosen, mut selected) = (0, None);
        let mut side = Side {
            book: &mut book,
            chosen: &mut chosen,
            selected: &mut selected,
            ball: Vec2::ZERO,
            field: &field,
            timing: None,
        };
        new(&mut side);
        new(&mut side);
        side.choose(0);
        duplicate(&mut side);
        assert_eq!(chosen, 1);
        let names: Vec<_> = book.list.iter().map(|play| play.name.to_string()).collect();
        assert_eq!(names, ["new play", "new play 3", "new play 2"]);
        for play in book.list.iter() {
            assert!(faults(play, &field).is_empty() && play.runners[0].end() == play.ball.target);
        }
    }
}
