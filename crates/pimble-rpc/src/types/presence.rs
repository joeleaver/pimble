//! Presence (docs/PRESENCE_CONTRACT.md).

use pimble_core::{NodeId, StoreId};
use serde::{Deserialize, Serialize};

// ============================================================================
// Presence, docs/PRESENCE_CONTRACT.md
// ============================================================================

/// One session's whole presence in one document (docs/PRESENCE_CONTRACT.md
/// section 1): sent when it changes and every [`PRESENCE_HEARTBEAT_MS`],
/// never stored, gone when its session leaves or goes quiet. A session is
/// one pane holding one document (`{client_id}:{pane}`), or an agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresenceFrame {
    pub store_id: StoreId,
    pub doc_id: NodeId,
    pub session: String,
    /// Increases per session; a frame not newer than the one held is dropped
    /// (what stops a frame going round a chain of links).
    pub seq: u64,
    /// Who it is from, stamped by the first server that authenticated the
    /// sender (section 3); `None` from someone signed out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub who: Option<PresenceWho>,
    /// A goodbye: drop the session now.
    #[serde(default)]
    pub left: bool,
    /// [`PresenceBody`] as base64url JSON, or, on an encrypted store, sealed
    /// under the document's data key (`sealed`).
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub sealed: bool,
    /// How long the frame holds without another.
    pub ttl_ms: u64,
}

/// How often a session says it is still there.
pub const PRESENCE_HEARTBEAT_MS: u64 = 10_000;
/// How long a frame holds: three heartbeats.
pub const PRESENCE_TTL_MS: u64 = 30_000;

impl PresenceFrame {
    /// The client a session belongs to: everything before its last `:`.
    pub fn client(&self) -> &str {
        self.session.rsplit_once(':').map(|(client, _)| client).unwrap_or(&self.session)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresenceWho {
    /// The account's id.
    pub sub: String,
    /// An agent's name, for an agent working for that account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

/// What a frame says, sealed on an encrypted store (section 9).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PresenceBody {
    /// The device's label: its hostname, or "Web".
    #[serde(default)]
    pub device: String,
    /// The pane has the focus in its window.
    #[serde(default)]
    pub focused: bool,
    /// Where the session is in a note's text (section 4); none from a board,
    /// a sheet, or a read-only pane with nothing selected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<TextPresence>,
    /// Where the session is on a board (section 5); none from a note's text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board: Option<BoardPresence>,
}

/// Where someone is on a board, in board units (the document's own terms,
/// so it means the same at every zoom and window size).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BoardPresence {
    /// The pointer; none when it is not over the board.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pointer: Option<BoardPoint>,
    /// The ids of the elements selected.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selection: Vec<String>,
    /// What the pane shows of the board, for following (section 7).
    #[serde(default)]
    pub viewport: BoardRect,
    /// The board is a picture's markup in the note's text: its board id
    /// (`data["board:<id>"]`); none for a board node's own board.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markup: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct BoardPoint {
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct BoardRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Where someone is in a note's text: yrs sticky indexes into its `content`
/// (rinch `collab_sticky_index_with`, its v1 bytes and checked trailer), each
/// base64url, so a position survives edits that cross it in flight.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextPresence {
    /// The caret: the selection's head.
    pub caret: String,
    /// The selection's other end, when something is selected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<String>,
    /// The first position in view, for following (section 7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewport_top: Option<String>,
}

impl TextPresence {
    /// A caret at `caret`, with a selection when `anchor` is given and differs.
    pub fn new(caret: &[u8], anchor: Option<&[u8]>) -> Self {
        use base64::Engine;
        let enc = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
        TextPresence { caret: enc(caret), anchor: anchor.filter(|a| *a != caret).map(enc), viewport_top: None }
    }

    pub fn caret_bytes(&self) -> Option<Vec<u8>> {
        use base64::Engine;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(&self.caret).ok()
    }

    pub fn anchor_bytes(&self) -> Option<Vec<u8>> {
        use base64::Engine;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(self.anchor.as_ref()?).ok()
    }

    /// The same, saying `top` is the first position in view.
    pub fn with_viewport_top(mut self, top: Option<&[u8]>) -> Self {
        use base64::Engine;
        self.viewport_top = top.map(|b| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b));
        self
    }

    pub fn viewport_top_bytes(&self) -> Option<Vec<u8>> {
        use base64::Engine;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(self.viewport_top.as_ref()?).ok()
    }

    /// Whether it says where a caret is: a pane that may only read and has
    /// nothing selected says only what it shows (`caret` empty).
    pub fn has_caret(&self) -> bool {
        !self.caret.is_empty()
    }
}

impl PresenceBody {
    pub fn encode(&self) -> String {
        use base64::Engine;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(self).unwrap_or_default())
    }

    pub fn decode(body: &str) -> Option<Self> {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(body).ok()?;
        serde_json::from_slice(&bytes).ok()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishPresenceRequest {
    pub frame: PresenceFrame,
    /// The publishing client (the app's per-connection id, a link's id):
    /// its sessions end when its presence subscription closes.
    pub client_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetPresenceResponse {
    pub frames: Vec<PresenceFrame>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A body with a caret and a selection comes back as it went, a body from
    /// before text (wave 1) still parses, and a selection of nothing is a caret.
    #[test]
    fn presence_body_round_trips_with_text() {
        let body = PresenceBody { device: "laptop".into(), focused: true, text: Some(TextPresence::new(&[1, 2, 3, 0xff], Some(&[9, 8]))), board: None };
        let back = PresenceBody::decode(&body.encode()).unwrap();
        assert_eq!(back, body);
        let text = back.text.unwrap();
        assert_eq!(text.caret_bytes().unwrap(), vec![1, 2, 3, 0xff]);
        assert_eq!(text.anchor_bytes().unwrap(), vec![9, 8]);

        let older = PresenceBody { device: "web".into(), focused: false, text: None, board: None };
        let wire = older.encode();
        use base64::Engine;
        let json = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(&wire).unwrap();
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&json).unwrap(), serde_json::json!({ "device": "web", "focused": false }));
        let from_wave_1 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"device":"web","focused":true}"#);
        assert_eq!(PresenceBody::decode(&from_wave_1).unwrap().text, None);

        let caret_only = TextPresence::new(&[4, 5], Some(&[4, 5]));
        assert_eq!(caret_only.anchor, None);
        assert_eq!(caret_only.anchor_bytes(), None);

        // The first position in view travels too, and a reader with nothing
        // selected says only that.
        let top = TextPresence::new(&[1], None).with_viewport_top(Some(&[7, 7]));
        let back = PresenceBody::decode(&PresenceBody { device: "d".into(), focused: true, text: Some(top), board: None }.encode()).unwrap().text.unwrap();
        assert_eq!(back.viewport_top_bytes(), Some(vec![7, 7]));
        assert!(back.has_caret());
        let reader = TextPresence::new(&[], None).with_viewport_top(Some(&[3]));
        assert!(!reader.has_caret());
        assert_eq!(reader.viewport_top_bytes(), Some(vec![3]));
    }

    /// A body with a board part comes back as it went; a pointer off the
    /// board and an empty selection are left out on the wire; a body from
    /// before boards (wave 2) still parses.
    #[test]
    fn presence_body_round_trips_with_a_board() {
        let board = BoardPresence {
            pointer: Some(BoardPoint { x: 12.5, y: -3.25 }),
            selection: vec!["e1".into(), "e2".into()],
            viewport: BoardRect { x: -100.0, y: 0.0, w: 640.0, h: 480.0 },
            markup: Some("b1".into()),
        };
        let body = PresenceBody { device: "laptop".into(), focused: true, text: None, board: Some(board) };
        assert_eq!(PresenceBody::decode(&body.encode()).unwrap(), body);

        let away = PresenceBody { board: Some(BoardPresence { pointer: None, selection: Vec::new(), viewport: BoardRect { x: 1.0, y: 2.0, w: 3.0, h: 4.0 }, markup: None }), ..body.clone() };
        use base64::Engine;
        let json: serde_json::Value = serde_json::from_slice(&base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(away.encode()).unwrap()).unwrap();
        assert_eq!(json["board"], serde_json::json!({ "viewport": { "x": 1.0, "y": 2.0, "w": 3.0, "h": 4.0 } }));
        assert_eq!(PresenceBody::decode(&away.encode()).unwrap(), away);

        let from_wave_2 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"device":"web","focused":true,"text":{"caret":"AQ"}}"#);
        let older = PresenceBody::decode(&from_wave_2).unwrap();
        assert_eq!((older.text.is_some(), older.board), (true, None));
    }
}
