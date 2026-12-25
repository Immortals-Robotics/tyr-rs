//! The playbook that is being edited, with undo.
//!
//! Whoever edits it just changes it. Once per frame [`History::settle`] compares it with what it was
//! and remembers that, so that no edit can forget to. While a drag or a text is going on it waits, and
//! the whole of it becomes one step.

use playbook::Playbook;

/// A playbook takes about 20 KB.
const MOST: usize = 200;

#[derive(Default)]
pub struct History {
    pub book: Box<Playbook>,
    /// The book after the last step.
    settled: Box<Playbook>,
    undo: Vec<Box<Playbook>>,
    redo: Vec<Box<Playbook>>,
}

impl History {
    /// Takes over another book, which cannot be undone.
    pub fn restart(&mut self, book: Playbook) {
        *self = Self { book: Box::new(book), settled: Box::new(book), undo: vec![], redo: vec![] };
    }

    /// Takes note of what was changed since the last call, unless an edit is still going on.
    pub fn settle(&mut self, is_editing: bool) {
        if is_editing || self.book == self.settled {
            return;
        }
        let before = std::mem::replace(&mut self.settled, self.book.clone());
        if self.undo.len() == MOST {
            self.undo.remove(0);
        }
        self.undo.push(before);
        self.redo.clear();
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty() || self.book != self.settled
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) {
        self.settle(false);
        if let Some(before) = self.undo.pop() {
            self.redo.push(std::mem::replace(&mut self.settled, before));
            self.book.clone_from(&self.settled);
        }
    }

    pub fn redo(&mut self) {
        self.settle(false);
        if let Some(after) = self.redo.pop() {
            self.undo.push(std::mem::replace(&mut self.settled, after));
            self.book.clone_from(&self.settled);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use playbook::Play;

    fn weights(history: &History) -> Vec<f32> {
        history.book.list.iter().map(|play| play.weight).collect()
    }

    #[test]
    fn a_drag_is_one_step() {
        let mut history = History::default();
        history.restart(Playbook { list: [Play::default()].into_iter().collect(), ..Playbook::default() });
        assert!(!history.can_undo());
        for weight in [11.0, 12.0, 13.0] {
            history.book.list[0].weight = weight;
            history.settle(true);
        }
        history.settle(false);
        history.book.list[0].weight = 20.0;
        history.settle(false);
        history.settle(false);
        let mut seen = vec![weights(&history)];
        while history.can_undo() {
            history.undo();
            seen.push(weights(&history));
        }
        assert_eq!(seen, [[20.0], [13.0], [10.0]]);
        history.redo();
        assert_eq!(weights(&history), [13.0]);
        // Another edit ends what could be done again.
        history.book.list[0].weight = 1.0;
        history.settle(false);
        assert!(!history.can_redo());
        history.undo();
        assert_eq!(weights(&history), [13.0]);
    }

    #[test]
    fn an_undo_in_the_middle_of_an_edit_takes_that_back() {
        let mut history = History::default();
        history.restart(Playbook { list: [Play::default()].into_iter().collect(), ..Playbook::default() });
        history.book.list[0].weight = 5.0;
        history.settle(true);
        assert!(history.can_undo());
        history.undo();
        assert_eq!(weights(&history), [10.0]);
    }
}
