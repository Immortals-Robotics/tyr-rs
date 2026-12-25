//! The configuration a session recorded, read back from its TOML records.
//!
//! The stack writes three kinds of config record (see `tyr::session`): the schema, the
//! values at the start, and every change.

use toml_edit::DocumentMut;

/// What a config change record says, in one line for a timeline marker:
/// `goalie.box_notch = 900.0`, with a count when several values changed together.
pub fn change_label(text: &str) -> Option<String> {
    let doc: DocumentMut = text.parse().ok()?;
    let changes = doc.get("changes")?.as_array()?;
    let first = changes.get(0)?.as_inline_table()?;
    let path = first.get("path")?.as_str()?;
    let new = first.get("new")?.to_string();
    let more = match changes.len() {
        1 => String::new(),
        n => format!(" and {} more", n - 1),
    };
    Some(format!("{path} = {}{more}", new.trim()))
}
