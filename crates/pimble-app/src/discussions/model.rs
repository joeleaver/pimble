//! What a discussion view shows and is typing: plain values the view draws
//! ([`MessageView`]) and the signals of one view ([`DiscussionUi`]).

use super::*;

/// One message of the thread, as the view draws it.
#[derive(Debug, Clone, PartialEq)]
pub struct MessageView {
    pub id: String,
    /// Indentation, at most [`MAX_INDENT`].
    pub indent: usize,
    /// "replying to <name>": shown when the reply is deeper than the indent
    /// shows, or waits for a message not here yet.
    pub replying_to: Option<String>,
    /// Who wrote it; empty when the discussion has no authors to tell apart.
    pub author: String,
    pub agent: bool,
    /// Yours (or unauthored): Edit and Delete are offered (decision 3a).
    pub own: bool,
    /// When, as a person reads it ("5 min ago").
    pub when: String,
    /// The full time, for the tooltip.
    pub at: String,
    pub spans: Vec<Span>,
    pub deleted: bool,
    pub edited: bool,
    /// Not read when this view opened, or arrived since (contract section 8).
    pub fresh: bool,
}

/// Which message box is being typed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Composer {
    /// The one at the bottom of the thread (a new message, or a reply).
    New,
    /// The one over a message being edited.
    Edit,
    /// The topic line.
    Topic,
}

/// What a pane's discussion view shows and is typing.
#[derive(Clone, Copy)]
pub struct DiscussionUi {
    pub messages: Signal<Vec<MessageView>>,
    /// "Resolved by Alice, 5 min ago", when it is.
    pub resolved: Signal<Option<String>>,
    /// The deleted messages, newest first: (id, a preview).
    pub deleted: Signal<Vec<(String, String)>>,
    pub show_deleted: Signal<bool>,
    /// The message being typed, as Markdown.
    pub draft: Signal<String>,
    /// The people picked for an `@` in the message being typed, `(name,
    /// account)`: linked as the message is sent
    /// (docs/NOTIFICATIONS_CONTRACT.md section 1).
    pub mentioned: Signal<Vec<(String, String)>>,
    /// The message replied to: (id, its author or a preview).
    pub replying_to: Signal<Option<(String, String)>>,
    /// The message being edited, and its text.
    pub editing: Signal<Option<String>>,
    pub edit_text: Signal<String>,
    /// A refusal, in a sentence.
    pub message: Signal<Option<String>>,
    /// The emoji picker, open over one of the message boxes.
    pub emoji: Signal<Option<Composer>>,
    /// The topic as typed, before Enter commits it.
    pub topic: Signal<String>,
    /// A resolved discussion shows its first message only, until this
    /// (contract section 4): how many it holds, and whether all are shown.
    pub hidden: Signal<usize>,
    pub show_all: Signal<bool>,
}

impl DiscussionUi {
    pub fn new() -> Self {
        Self {
            messages: Signal::new(Vec::new()),
            resolved: Signal::new(None),
            deleted: Signal::new(Vec::new()),
            show_deleted: Signal::new(false),
            draft: Signal::new(String::new()),
            mentioned: Signal::new(Vec::new()),
            replying_to: Signal::new(None),
            editing: Signal::new(None),
            edit_text: Signal::new(String::new()),
            message: Signal::new(None),
            emoji: Signal::new(None),
            topic: Signal::new(String::new()),
            hidden: Signal::new(0),
            show_all: Signal::new(false),
        }
    }
}

impl Default for DiscussionUi {
    fn default() -> Self {
        Self::new()
    }
}
