//! A failure's message as a person reads it. The server's errors are written
//! for a log too and name a note or a store by its id, which says nothing to
//! anybody: the log keeps the message, the window shows these words.

/// What was asked for is not there, as the server says it, and as the window
/// does.
const NOT_FOUND: [(&str, &str); 2] = [
    ("Node not found: ", "That note could not be found."),
    ("Store not found: ", "That store is not open here."),
];

/// `message` without the ids in it.
pub(crate) fn plain_words(message: &str) -> String {
    let mut text = message.trim().to_string();
    for (said, words) in NOT_FOUND {
        while let Some(at) = text.find(said) {
            let id = at + said.len();
            let Some(end) = id_at(&text, id) else { break };
            // The sentence brings its own full stop.
            let end = if text[end..].starts_with('.') { end + 1 } else { end };
            text.replace_range(at..end, words);
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while at < text.len() {
        let Some(end) = id_at(&text, at) else {
            let c = text[at..].chars().next().expect("at is inside the text");
            out.push(c);
            at += c.len_utf8();
            continue;
        };
        at = end;
        // What only introduced or wrapped the id goes with it, and the
        // space before it, so the words around it close up.
        for (open, close) in [("(", ")"), ("\"", "\""), ("'", "'"), ("`", "`")] {
            if out.ends_with(open) && text[at..].starts_with(close) {
                out.truncate(out.len() - open.len());
                at += close.len();
                break;
            }
        }
        out.truncate(out.trim_end().len());
        if out.ends_with(':') {
            out.pop();
        }
    }
    out.trim().to_string()
}

/// The end of the id (a UUID, as every node and store is named) that starts
/// at `start`, if one does.
fn id_at(text: &str, start: usize) -> Option<usize> {
    const LEN: usize = uuid::fmt::Hyphenated::LENGTH;
    let id = text.get(start..start + LEN)?;
    (id.bytes().filter(|b| *b == b'-').count() == 4 && uuid::Uuid::try_parse(id).is_ok()).then_some(start + LEN)
}

#[cfg(test)]
mod tests {
    use super::plain_words;

    #[test]
    fn no_id_reaches_the_person() {
        let id = pimble_core::NodeId::new();
        let store = pimble_core::StoreId::new();
        for (message, words) in [
            (format!("Node not found: {id}"), "That note could not be found."),
            (format!("Mounting failed: Node not found: {id}. Try again."), "Mounting failed: That note could not be found. Try again."),
            (format!("Store not found: {store}"), "That store is not open here."),
            (format!("Store {store} is busy"), "Store is busy"),
            (format!("The document of node ({id}), too large"), "The document of node, too large"),
            (format!("No grant for: {id}"), "No grant for"),
            ("Pimble's server is not connected; try again.".to_string(), "Pimble's server is not connected; try again."),
            ("Dé\u{301}jà vu — \"déjà\" (vu)".to_string(), "Dé\u{301}jà vu — \"déjà\" (vu)"),
        ] {
            assert_eq!(plain_words(&message), words, "{message}");
        }
    }
}
