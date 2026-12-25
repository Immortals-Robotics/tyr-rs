//! The search box and what its text means.

use egui::{Response, TextEdit, Ui};

use super::icons;

/// What a search text asks for: every word must occur, and no word written with a leading
/// `-` may. Case is ignored for ASCII letters.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Query {
    include: Vec<String>,
    exclude: Vec<String>,
}

impl Query {
    pub fn parse(text: &str) -> Self {
        let mut query = Self::default();
        for word in text.split_whitespace() {
            match word.strip_prefix('-') {
                // A lone dash is still being typed.
                Some("") => {}
                Some(word) => query.exclude.push(word.to_ascii_lowercase()),
                None => query.include.push(word.to_ascii_lowercase()),
            }
        }
        query
    }

    pub fn is_empty(&self) -> bool {
        self.include.is_empty() && self.exclude.is_empty()
    }

    /// Whether a row with these texts passes. A word may occur in any of them.
    pub fn matches(&self, texts: &[&str]) -> bool {
        let occurs = |word: &String| texts.iter().any(|text| contains(text, word));
        self.include.iter().all(occurs) && !self.exclude.iter().any(occurs)
    }
}

/// Whether `text` contains `word`, which is in lower case, ignoring the case of ASCII letters.
fn contains(text: &str, word: &str) -> bool {
    let (text, word) = (text.as_bytes(), word.as_bytes());
    word.is_empty() || text.windows(word.len()).any(|window| window.eq_ignore_ascii_case(word))
}

/// A search box with a button that clears it and, when `shown` is given, how many of how
/// many rows pass. Returns the response of the text field, whose `changed` says that the
/// query is another one.
pub fn bar(ui: &mut Ui, text: &mut String, hint: &str, shown: Option<(usize, usize)>) -> Response {
    ui.horizontal(|ui| {
        let width = (ui.available_width() - 110.0).clamp(80.0, 320.0);
        let mut response = ui.add(TextEdit::singleline(text).hint_text(hint).desired_width(width));
        if !text.is_empty() && icons::cross_button(ui, "Clear the search").clicked() {
            text.clear();
            response.mark_changed();
        }
        if let Some((passing, total)) = shown {
            ui.weak(format!("{passing} of {total}"));
        }
        response
    })
    .inner
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_must_all_occur() {
        let query = Query::parse("Goalie  box");
        assert!(query.matches(&["the goalie left its BOX"]));
        assert!(query.matches(&["goalie", "box_notch"]), "in any of the texts");
        assert!(!query.matches(&["goalie"]));
    }

    #[test]
    fn a_dash_excludes() {
        let query = Query::parse("role -supporter -");
        assert!(query.matches(&["role changed to Attacker"]));
        assert!(!query.matches(&["role changed to Supporter"]));
        assert!(Query::parse("-x").matches(&[""]));
        assert!(!Query::parse("-x").is_empty());
    }

    #[test]
    fn an_empty_query_passes_everything() {
        assert!(Query::parse("  ").is_empty());
        assert!(Query::parse("").matches(&[]));
    }
}
