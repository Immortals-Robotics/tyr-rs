use std::collections::HashSet;
use std::path::PathBuf;

use base::Timestamp;
use record::reader::{Reader, State as SessionState};

use super::browser::{Row, rows};
use super::*;
use crate::index::{Ingest, TickStream};
use crate::sites::SiteFilter;
use crate::transport::Transport;
use crate::widgets::search::Query;

/// A demo session, opened, and the index of all of it.
fn demo(name: &str, seconds: f64) -> (Reader, Index, PathBuf) {
    let dir = std::env::temp_dir().join(format!("tyr-gui-plots-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    crate::demo::write(&dir, Timestamp::from_nanos(1_000_000_000_000), seconds).unwrap();
    let reader = Reader::open(&dir).unwrap();
    let (mut ingest, mut index) = (Ingest::default(), Index::default());
    while !index.complete {
        index.apply(ingest.run(&reader, u64::MAX, true));
    }
    (reader, index, dir)
}

/// Runs frames of the pane without a window, and tessellates what they paint.
fn show(state: &mut State, sites: &mut SiteFilter, reader: &Reader, index: &Index, dir: &std::path::Path) {
    let ctx = egui::Context::default();
    let range = reader.time_range();
    let session = Session { serial: 1, reader, index, name: "test", dir, state: SessionState::Closed, range };
    let mut transport = Transport { cursor: range.1, ..Default::default() };
    for _ in 0..3 {
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let mut cx = Cx {
                session: Some(session),
                transport: &mut transport,
                step_by: &mut None,
                sites,
                actions: &mut Vec::new(),
                gl: None,
                root: dir,
            };
            super::ui(ui, &mut cx, state);
        });
        // Nothing is on a screen here that would need the font texture.
        output.textures_delta.clear();
        ctx.tessellate(output.shapes, output.pixels_per_point);
    }
}

fn members(model: &Model, stream: &str, name: &str) -> Picked {
    let group = model.groups.iter().find(|group| group.stream == stream).unwrap();
    let plot = group.plots.iter().find(|plot| plot.name == name).unwrap();
    let series = plot.members.iter().map(|m| (m.series, m.id, m.label.clone())).collect();
    Picked { series, new_plot: false }
}

#[test]
fn the_browser_lists_streams_plots_and_families() {
    let (reader, index, dir) = demo("browser", 1.0);
    let mut sites = SiteFilter::default();
    let model = Model::build(&index, reader.sites(), &sites);
    assert!(!model.unnamed);
    assert_eq!(model.total, index.series.len());
    let streams: Vec<_> = model.groups.iter().map(|group| group.stream.as_str()).collect();
    assert_eq!(streams, ["referee", "soccer blue", "soccer yellow", "vision"]);
    let blue: Vec<_> =
        model.groups[1].plots.iter().map(|plot| (plot.name.as_str(), plot.members.len())).collect();
    assert_eq!(blue, [("ball velocity", 1), ("distance to target", 6), ("robot speed", 6)]);
    let speed = &model.groups[1].plots[2];
    assert!(speed.family && speed.members[3].label == "robot speed[3]");
    assert!(speed.source.starts_with("tyr-gui/demo.rs:"), "{}", speed.source);

    // Families are folded, and unfold to their members.
    let (mut closed, mut open) = (HashSet::new(), HashSet::new());
    let (all, passing) = rows(&model, &Query::default(), &closed, &open);
    assert_eq!(passing, model.total);
    let plots: usize = model.groups.iter().map(|group| group.plots.len()).sum();
    assert_eq!(all.len(), 4 + plots);
    open.insert(speed.key);
    assert_eq!(rows(&model, &Query::default(), &closed, &open).0.len(), all.len() + 6);

    // The search goes over name with index, stream and file, also in a closed group.
    closed.insert("soccer blue".to_string());
    assert!(!rows(&model, &Query::default(), &closed, &open).0.contains(&Row::Plot(1, 2)));
    open.clear();
    let (found, passing) = rows(&model, &Query::parse("speed[3] blue"), &closed, &open);
    assert_eq!((found, passing), (vec![Row::Group(1), Row::Plot(1, 2), Row::Member(1, 2, 3)], 1));
    assert_eq!(rows(&model, &Query::parse("demo.rs"), &closed, &open).1, model.total);
    assert_eq!(rows(&model, &Query::parse("nothing"), &closed, &open), (vec![], 0));

    // A call site hidden in the filter is not offered.
    sites.set_visible(speed.key.1, false);
    assert_eq!(Model::build(&index, reader.sites(), &sites).total, model.total - 12);
    drop(reader);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Everything that identifies and styles the open plots.
fn outline(state: &State) -> String {
    let mut table = Table::new();
    save(state, &mut table);
    table.to_string()
}

#[test]
fn open_plots_survive_a_restart_and_find_their_series_again() {
    let (reader, index, dir) = demo("restart", 1.0);
    let mut sites = SiteFilter::default();
    let mut state = State::default();
    show(&mut state, &mut sites, &reader, &index, &dir);
    let picked =
        [("soccer blue", "robot speed"), ("soccer yellow", "robot speed"), ("vision", "ball position")];
    for (stream, name) in picked {
        let picked = members(&state.browser.model, stream, name);
        pick(&mut state, Picked { new_plot: name == "ball position", ..picked });
    }
    assert_eq!(state.plots.iter().map(|plot| plot.series.len()).collect::<Vec<_>>(), [12, 1]);
    state.plots[1].series[0].hidden[2] = true;
    state.plots[1].values = Some((-2.5, 1e4));
    state.window = Window::new(3.5, false);
    state.browser.search = "\"odd\" name".to_string();
    state.browser.closed.insert("referee".to_string());
    let text = outline(&state);

    let mut loaded = load(&text.parse::<toml_edit::DocumentMut>().unwrap());
    assert_eq!(outline(&loaded), text);
    assert_eq!((loaded.selected, loaded.window.follow, loaded.window.width), (1, false, 3.5));

    // Before the session has any series all of them wait, also when drawn.
    let empty = Index::default();
    show(&mut loaded, &mut sites, &reader, &empty, &dir);
    assert!(loaded.plots.iter().flat_map(|plot| &plot.series).all(|series| series.at.is_none()));
    // Then each is attached to the series it was.
    show(&mut loaded, &mut sites, &reader, &index, &dir);
    for series in loaded.plots.iter().flat_map(|plot| &plot.series) {
        let at = series.at.expect("the session has them all");
        assert_eq!(series_id(&index, &index.series[at as usize]), series.id);
    }
    assert!(!loaded.plots[1].series[0].lines[0].points.at.is_empty());
    assert_eq!(outline(&loaded).lines().last(), text.lines().last(), "and drawing changes nothing");

    // A shorter index of the same session (reopened) must not be read out of bounds.
    show(&mut loaded, &mut sites, &reader, &empty, &dir);
    drop(reader);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_click_adds_and_a_second_one_removes() {
    let id = |index| SeriesId {
        module: 4,
        team: Some(TeamColor::Blue),
        site: 9,
        index: Some(index),
        kind: PlotKind::Number,
    };
    let picked = |indexes: &[u16]| Picked {
        series: indexes.iter().map(|i| (0, id(*i), String::new())).collect(),
        new_plot: false,
    };
    let mut state = State::default();
    pick(&mut state, picked(&[1]));
    pick(&mut state, picked(&[0, 1, 2]));
    let slots =
        |state: &State| state.plots[0].series.iter().map(|s| (s.id.index, s.slots[0])).collect::<Vec<_>>();
    assert_eq!(slots(&state), [(Some(1), TEAM_SLOT), (Some(0), 0), (Some(2), 1)]);
    pick(&mut state, picked(&[0]));
    assert_eq!(slots(&state), [(Some(1), TEAM_SLOT), (Some(2), 1)], "the others keep their colours");
    pick(&mut state, picked(&[3]));
    assert_eq!(slots(&state)[2], (Some(3), 0));
    pick(&mut state, picked(&[1, 2, 3]));
    assert!(state.plots[0].series.is_empty());
}

#[test]
fn broken_settings_give_defaults() {
    let text = r#"
window = nan
browser_width = inf
selected = -4
plots = [1, {}, { range = [5, 1], series = [{}, { site = -1 }, { module = 4, site = 3, kind = "vec2", index = 70000 },
  { module = 4, site = 3, kind = "vec2", team = "red" }, { module = 4, site = 3, kind = "vec2", hidden = [9, "x", 1], colors = [300, 7] }] }]
"#;
    let state = load(&text.replace("},\n ", "}, ").parse::<toml_edit::DocumentMut>().unwrap());
    assert_eq!((state.window.width, state.browser_width, state.plots.len()), (10.0, 250.0, 2));
    assert_eq!(state.plots[1].values, None);
    assert_eq!(state.plots[1].series.len(), 1);
    assert_eq!(state.plots[1].series[0].hidden, [false, true, false, false]);
}

/// Whatever is plotted, the pane must come out of it alive.
#[test]
fn hostile_values_and_times_are_drawn_without_a_panic() {
    let (reader, _, dir) = demo("hostile", 0.5);
    let start = reader.time_range().0;
    let values = [
        vec![f64::NAN; 50],
        vec![f64::MAX, f64::MIN, f64::INFINITY, 0.0, f64::NEG_INFINITY],
        vec![1e30, -1e30, 1e-300, 5.0],
        vec![1.0; 3],
        (0..20_000).map(|i| if i % 3 == 0 { f64::NAN } else { f64::from(i) }).collect(),
        vec![],
    ];
    for starts in [
        (0..20_000).map(|i| start + base::Duration::from_micros(i * 25)).collect::<Vec<_>>(),
        vec![Timestamp::MAX; 20_000],
        vec![Timestamp::from_nanos(i64::MIN); 20_000],
    ] {
        let mut index = Index {
            streams: vec![TickStream { module: 77, team: None, starts, lost: 0, cut: 0 }],
            ..Default::default()
        };
        for (site, values) in values.iter().enumerate() {
            index.series.push(Series {
                stream: 0,
                site: site as u32,
                index: None,
                ticks: (0..values.len() as u32).collect(),
                samples: Samples::Number(values.clone()),
            });
        }
        let mut state = State::default();
        for (at, series) in index.series.iter().enumerate() {
            let series = vec![(at as u32, series_id(&index, series), "x".to_string())];
            pick(&mut state, Picked { series, new_plot: true });
        }
        for values in [None, Some((-1e-9, 1e-9))] {
            for plot in &mut state.plots {
                plot.values = values;
            }
            show(&mut state, &mut SiteFilter::default(), &reader, &index, &dir);
        }
    }
    drop(reader);
    std::fs::remove_dir_all(dir).unwrap();
}
