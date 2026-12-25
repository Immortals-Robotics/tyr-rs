//! What a cell shows while its value is being edited, and what is sent of it when.
//!
//! An edit comes back through the recording a moment after it is sent. In between, a cell
//! that showed the recorded value would jump back and forth under the pointer, so it shows
//! the value of the person: while a widget is held, and after that until the recording has
//! caught up. An edit that the stack refused never comes back, and the recorded value shows
//! again after [`WAIT`].

use crate::cfg::{Toml, same_value};

/// The least time between two values sent of one drag, in seconds.
const PERIOD: f64 = 0.05;
/// How long the recording has to show an edit, in seconds.
const WAIT: f64 = 0.5;

#[derive(Debug)]
struct Echo {
    path: String,
    value: Toml,
    /// The text that was last sent. Empty before the first.
    sent: String,
    sent_at: f64,
    /// A drag is going on.
    held: bool,
    /// Held in the frame that is being drawn.
    seen: bool,
    /// When the last change or the drag ended.
    ended: f64,
}

impl Echo {
    /// The text that is to be sent now, if any: what ended always, and what is still moving
    /// at most every [`PERIOD`].
    fn due(&mut self, now: f64) -> Option<String> {
        if self.value.text == self.sent || (self.held && now - self.sent_at < PERIOD) {
            return None;
        }
        self.sent.clone_from(&self.value.text);
        self.sent_at = now;
        Some(self.sent.clone())
    }
}

/// The entries that are being edited, by path. Times are in seconds of any one clock.
#[derive(Debug, Default)]
pub(in crate::panes) struct Echoes(Vec<Echo>);

/// The TOML text to send for a path.
pub(in crate::panes) type Send = (String, String);

impl Echoes {
    /// The value to show in place of the recorded one.
    pub(in crate::panes) fn value(&self, path: &str) -> Option<&Toml> {
        self.0.iter().find(|echo| echo.path == path).map(|echo| &echo.value)
    }

    pub(in crate::panes) fn len(&self) -> usize {
        self.0.len()
    }

    pub(in crate::panes) fn clear(&mut self) {
        self.0.clear();
    }

    /// Takes in what a widget did in this frame: the value it changed to, and whether it is
    /// held. Not to be called for a widget that is neither.
    pub(in crate::panes) fn edit(&mut self, path: &str, changed: Option<Toml>, held: bool, now: f64) {
        let at = self.0.iter().position(|echo| echo.path == path);
        let echo = match (at, changed) {
            (Some(at), None) => &mut self.0[at],
            (Some(at), Some(value)) => {
                self.0[at].value = value;
                &mut self.0[at]
            }
            // A widget that is held and has not moved yet.
            (None, None) => return,
            (None, Some(value)) => {
                self.0.push(Echo {
                    path: path.to_string(),
                    value,
                    sent: String::new(),
                    sent_at: f64::NEG_INFINITY,
                    held,
                    seen: false,
                    ended: now,
                });
                self.0.last_mut().expect("one was pushed")
            }
        };
        echo.held = held;
        echo.seen = held;
        echo.ended = now;
    }

    /// Ends the frame, after every widget had its say. A drag whose widget said nothing is
    /// over. Returns what is to be sent.
    pub(in crate::panes) fn end_frame<'a>(
        &mut self,
        now: f64,
        recorded: impl Fn(&str) -> Option<&'a Toml>,
    ) -> Vec<Send> {
        let mut sends = Vec::new();
        for echo in &mut self.0 {
            if echo.held && !echo.seen {
                echo.held = false;
                echo.ended = now;
            }
            echo.seen = false;
            sends.extend(echo.due(now).map(|text| (echo.path.clone(), text)));
        }
        self.0.retain(|echo| {
            let arrived = || recorded(&echo.path).is_some_and(|value| same_value(value, &echo.value));
            echo.held || !(now - echo.ended >= WAIT || arrived())
        });
        sends
    }

    /// In how many seconds the next frame is needed though nothing else happens.
    pub(in crate::panes) fn next_frame(&self, now: f64) -> Option<f64> {
        let wait = |echo: &Echo| if echo.held { PERIOD } else { (echo.ended + WAIT - now).max(0.0) };
        self.0.iter().map(wait).reduce(f64::min)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toml(value: f64) -> Toml {
        Toml::new(&value.into())
    }

    /// One frame at `now`: what a widget did, and what the recording says. Returns the text
    /// sent and the text the cell shows after it.
    fn frame(
        echoes: &mut Echoes,
        now: f64,
        did: Option<(Option<f64>, bool)>,
        recorded: f64,
    ) -> (Option<String>, String) {
        let recorded = toml(recorded);
        if let Some((changed, held)) = did {
            echoes.edit("a", changed.map(toml), held, now);
        }
        let sends = echoes.end_frame(now, |_| Some(&recorded));
        assert!(sends.len() <= 1);
        let shown = echoes.value("a").unwrap_or(&recorded).text.clone();
        (sends.into_iter().next().map(|(_, text)| text), shown)
    }

    #[test]
    fn a_drag_shows_its_own_value_however_late_the_recording_is() {
        let mut echoes = Echoes::default();
        assert_eq!(frame(&mut echoes, 0.0, Some((None, true)), 1.0), (None, "1.0".into()), "not moved yet");
        for step in 1..=100 {
            let (now, value) = (f64::from(step) * 0.01, 1.0 + f64::from(step));
            // The recording is 80 ms behind.
            let recorded = (value - 8.0).max(1.0);
            assert_eq!(frame(&mut echoes, now, Some((Some(value), true)), recorded).1, toml(value).text);
        }
        // Let go: also what the recording still has on the way does not show.
        for late in 0..8 {
            let now = 1.01 + f64::from(late) * 0.01;
            assert_eq!(frame(&mut echoes, now, None, 94.0 + f64::from(late)).1, "101.0");
        }
        assert_eq!(frame(&mut echoes, 1.2, None, 101.0).1, "101.0");
        assert_eq!(echoes.next_frame(1.2), None, "settled");
        assert_eq!(frame(&mut echoes, 1.3, None, 7.0).1, "7.0", "somebody else's edit shows at once");
    }

    #[test]
    fn a_drag_sends_at_most_twenty_times_a_second_and_always_its_end() {
        let mut echoes = Echoes::default();
        let mut sent = vec![];
        for step in 0..100 {
            let value = f64::from(step);
            sent.extend(frame(&mut echoes, value * 0.01, Some((Some(value), true)), -1.0).0);
        }
        assert!((17..=21).contains(&sent.len()), "{} in a second", sent.len());
        let end = frame(&mut echoes, 1.0, None, -1.0).0;
        assert_eq!(end.or(sent.last().cloned()).as_deref(), Some("99.0"));
        assert_eq!(frame(&mut echoes, 1.01, None, -1.0).0, None, "and that once");
    }

    #[test]
    fn a_drag_that_pauses_sends_where_it_is() {
        let mut echoes = Echoes::default();
        assert_eq!(frame(&mut echoes, 0.0, Some((Some(1.0), true)), 0.0).0.as_deref(), Some("1.0"));
        assert_eq!(frame(&mut echoes, 0.01, Some((Some(2.0), true)), 0.0).0, None);
        assert_eq!(frame(&mut echoes, 0.06, Some((None, true)), 0.0).0.as_deref(), Some("2.0"));
        assert_eq!(frame(&mut echoes, 0.2, Some((None, true)), 2.0).0, None);
        assert_eq!(frame(&mut echoes, 9.0, Some((None, true)), 3.0).1, "2.0", "held, however long");
    }

    #[test]
    fn a_refused_edit_falls_back_to_the_recorded_value() {
        let mut echoes = Echoes::default();
        let (sent, shown) = frame(&mut echoes, 0.0, Some((Some(-5.0), false)), 600.0);
        assert_eq!((sent.as_deref(), shown.as_str()), (Some("-5.0"), "-5.0"));
        assert_eq!(frame(&mut echoes, 0.4, None, 600.0).1, "-5.0");
        assert!((echoes.next_frame(0.4).unwrap() - 0.1).abs() < 1e-9);
        assert_eq!(frame(&mut echoes, 0.5, None, 600.0), (None, "600.0".into()));
    }

    #[test]
    fn a_second_click_builds_on_the_first() {
        let mut echoes = Echoes::default();
        frame(&mut echoes, 0.0, Some((Some(1.0), false)), 0.0);
        let (sent, shown) = frame(&mut echoes, 0.01, Some((Some(2.0), false)), 0.0);
        assert_eq!((sent.as_deref(), shown.as_str()), (Some("2.0"), "2.0"), "sent without a wait");
        assert_eq!(frame(&mut echoes, 0.05, None, 1.0).1, "2.0");
        assert_eq!(frame(&mut echoes, 0.1, None, 2.0).1, "2.0");
        assert!(echoes.value("a").is_none());
    }
}
