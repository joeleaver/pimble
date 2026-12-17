//! What an import could not write, and the sentence that says so.

use pimble_import::Imported;

/// How many titles the sentence names before it counts the rest.
const NAMED: usize = 3;

/// What an import left out (docs/IMPORT_CONTRACT.md "What cannot be
/// written"). Titles are for the person's screen alone, never a log line.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LeftOut {
    /// Titles of the notes that were not made, in the import's order: each
    /// one that failed and everything under it.
    pub notes: Vec<String>,
    /// Titles of the notes made with their title alone.
    pub texts: Vec<String>,
    /// Pictures that could not be stored.
    pub pictures: usize,
    /// Notes made that no file holds yet.
    pub unsaved: usize,
    /// What went wrong first.
    pub reason: Option<String>,
}

impl LeftOut {
    /// `item` was not made, so nothing under it was.
    pub(super) fn note(&mut self, item: &Imported) {
        self.notes.push(item.title.clone());
        for child in &item.children {
            self.note(child);
        }
    }

    /// The first reason is the one told.
    pub(super) fn because(&mut self, reason: String) {
        self.reason.get_or_insert(reason);
    }

    pub fn is_empty(&self) -> bool {
        self.notes.is_empty() && self.texts.is_empty() && self.pictures == 0 && self.unsaved == 0
    }

    /// What was left out, for the person; empty when nothing was.
    pub fn sentences(&self) -> String {
        let mut said: Vec<String> = Vec::new();
        match self.notes.len() {
            0 => {}
            1 => said.push(format!("1 note was left out: {}.", named(&self.notes))),
            n => said.push(format!("{n} notes were left out: {}.", named(&self.notes))),
        }
        match self.texts.len() {
            0 => {}
            1 => said.push(format!("1 note has its title but not its text: {}.", named(&self.texts))),
            n => said.push(format!("{n} notes have their titles but not their text: {}.", named(&self.texts))),
        }
        match self.pictures {
            0 => {}
            1 => said.push("1 picture was left out.".to_string()),
            n => said.push(format!("{n} pictures were left out.")),
        }
        match self.unsaved {
            0 => {}
            1 => said.push("1 note is not saved to disk yet; Pimble keeps trying while it is open.".to_string()),
            n => said.push(format!("{n} notes are not saved to disk yet; Pimble keeps trying while it is open.")),
        }
        if let (false, Some(reason)) = (said.is_empty(), &self.reason) {
            said.push(format!("The reason: {}.", reason.trim_end_matches('.')));
        }
        said.join(" ")
    }
}

/// `"A", "B", "C" and 2 more`.
fn named(titles: &[String]) -> String {
    let quoted: Vec<String> = titles.iter().take(NAMED).map(|t| format!("\"{}\"", if t.trim().is_empty() { "Untitled" } else { t })).collect();
    match (titles.len().saturating_sub(NAMED), quoted.split_last()) {
        (0, Some((last, rest))) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        (0, _) => quoted.join(", "),
        (more, _) => format!("{} and {more} more", quoted.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_says_what_was_left_out_in_plain_sentences() {
        assert_eq!(LeftOut::default().sentences(), "");
        let mut out = LeftOut::default();
        let mut part = Imported::document("Part", vec![]);
        part.children = vec![Imported::document("One", vec![]), Imported::document("", vec![])];
        out.note(&part);
        out.because("Access is denied. (os error 5)".into());
        out.because("something later".into());
        assert_eq!(out.sentences(), "3 notes were left out: \"Part\", \"One\" and \"Untitled\". The reason: Access is denied. (os error 5).");
        out.note(&Imported::document("Two", vec![]));
        out.pictures = 1;
        out.unsaved = 2;
        out.texts = vec!["Three".into()];
        assert_eq!(
            out.sentences(),
            "4 notes were left out: \"Part\", \"One\", \"Untitled\" and 1 more. 1 note has its title but not its text: \"Three\". 1 picture was left out. \
             2 notes are not saved to disk yet; Pimble keeps trying while it is open. The reason: Access is denied. (os error 5)."
        );
    }
}
