//! The Pimble API across the plugin boundary (docs/PLUGINS_CONTRACT.md section
//! 3.4, wave 2): a plugin's `pimble_api::Pimble` runs over a `Backend` whose
//! every method is one [`ApiCall`] to the host, answered later by one
//! [`Resolution`] naming the call (a subscription by one [`ApiReply::Subscribed`]
//! and then a [`ApiReply::Change`] per change until [`ApiReply::Ended`]).
//!
//! These messages are JSON, not postcard like the rest of the ABI: the types
//! they carry (`Node`, `Store`, `StoreChangeKind`, ...) are the server's own
//! JSON-RPC types, built for JSON (tagged enums, skipped empty fields, JSON
//! values in a node's `custom`), and postcard cannot read those back. Bytes
//! (yrs updates, blobs) travel as base64 text, as the server's own messages
//! carry them.
//!
//! An [`ApiCall`] names no client id: the host attributes every edit to the
//! plugin (`client_id = "plugin:<id>"`), whatever the plugin would have said.

use pimble_api::{Addr, ApiError, Entries, Moved, NodeInit, StoreChange};
use pimble_core::{BlobId, BlobUrl, DeletedNode, EntryVersion, LeftShare, LinkResolution, MountRef, MountState, Node, NodeEntry, NodeId, Place, Store, StoreId};
use pimble_rpc::{MatchNodesRequest, MatchNodesResponse, SearchResultItem, StoreChangeKind, StorePeople};
use serde::{Deserialize, Serialize};

/// The prefix of the client id every edit a plugin makes carries, before the
/// plugin's id: what the server's notifications and logs say made it.
pub const PLUGIN_CLIENT_PREFIX: &str = "plugin:";

/// The client id a plugin's edits carry.
pub fn plugin_client_id(plugin: &str) -> String {
    format!("{PLUGIN_CLIENT_PREFIX}{plugin}")
}

/// Bytes, as base64 text in JSON.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Bytes(pub Vec<u8>);

impl Serialize for Bytes {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use base64::Engine as _;
        s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use base64::Engine as _;
        let text = String::deserialize(d)?;
        base64::engine::general_purpose::STANDARD.decode(text).map(Bytes).map_err(serde::de::Error::custom)
    }
}

impl From<Vec<u8>> for Bytes {
    fn from(bytes: Vec<u8>) -> Self {
        Bytes(bytes)
    }
}

/// One `Backend` method, as a plugin calls it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "call", rename_all = "snake_case")]
pub enum ApiCall {
    ListStores,
    FetchOne { store: StoreId, node: NodeId },
    /// The named nodes as entries (`Backend::entries`).
    Entries { store: StoreId, nodes: Vec<NodeId>, include_deleted: bool },
    /// A node's live children as entries, through a mount to its source
    /// (`Backend::child_entries`).
    ChildEntries { store: StoreId, node: NodeId },
    /// Every entry of a store, tombstones included (`Backend::all_entries`).
    AllEntries { store: StoreId },
    /// A query metanode's match where the stores live
    /// (`Backend::match_nodes`).
    MatchNodes { request: MatchNodesRequest },
    Sync { store: StoreId, have: Vec<(NodeId, Bytes)>, list_unknown: bool },
    Apply { store: StoreId, node: NodeId, update: Bytes },
    CreateNode { store: StoreId, parent: NodeId, init: Init, place: Place },
    CreateAttachment { store: StoreId, host: NodeId, init: Init },
    MoveNode { store: StoreId, node: NodeId, parent: NodeId, place: Place },
    MoveNodes { store: StoreId, nodes: Vec<NodeId>, parent: NodeId, place: Place },
    Transplant { from: StoreId, node: NodeId, to: StoreId, parent: NodeId, place: Place },
    Delete { store: StoreId, node: NodeId },
    Undelete { store: StoreId, node: NodeId },
    ResolveLink { store: StoreId, node: NodeId },
    ListDeleted { store: StoreId },
    ListAttachments { store: StoreId, host: NodeId },
    ListDiscussions { store: StoreId },
    Search { query: String, stores: Vec<StoreId>, semantic: bool, limit: usize },
    PutBlob { store: StoreId, node: NodeId, mime: String, bytes: Bytes },
    GetBlob { store: StoreId, blob: BlobId },
    WhoAmI,
    /// The store's changes from now on, each as a [`ApiReply::Change`] to this
    /// call, until [`ApiReply::Ended`] (or the plugin cancels the call).
    Subscribe { store: StoreId },
    People { store: StoreId },
    CreateMount { store: StoreId, parent: NodeId, source_store: StoreId, source_node: NodeId, title: Option<String> },
    MountState { store: StoreId, node: NodeId },
}

/// Whether a call reads or writes, for the approval to judge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    Read,
    Write,
}

impl ApiCall {
    /// The stores a call touches, each with whether it reads or writes there.
    /// A call naming none (listing stores, who am I, a search across every
    /// store) is judged by what it answers instead.
    pub fn stores(&self) -> Vec<(StoreId, Reach)> {
        use ApiCall::*;
        use Reach::*;
        match self {
            ListStores | WhoAmI => Vec::new(),
            Search { stores, .. } => stores.iter().map(|s| (*s, Read)).collect(),
            MatchNodes { request } => request.stores.iter().map(|p| (p.store_id, Read)).collect(),
            FetchOne { store, .. }
            | Entries { store, .. }
            | ChildEntries { store, .. }
            | AllEntries { store }
            | Sync { store, .. }
            | ResolveLink { store, .. }
            | ListDeleted { store }
            | ListAttachments { store, .. }
            | ListDiscussions { store }
            | GetBlob { store, .. }
            | Subscribe { store }
            | People { store }
            | MountState { store, .. } => vec![(*store, Read)],
            Apply { store, .. }
            | CreateNode { store, .. }
            | CreateAttachment { store, .. }
            | MoveNode { store, .. }
            | MoveNodes { store, .. }
            | Delete { store, .. }
            | Undelete { store, .. }
            | PutBlob { store, .. } => vec![(*store, Write)],
            Transplant { from, to, .. } => vec![(*from, Write), (*to, Write)],
            CreateMount { store, source_store, .. } => vec![(*store, Write), (*source_store, Read)],
        }
    }
}

/// A new node's first state (`pimble_api::NodeInit`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Init {
    pub node_type: String,
    pub title: String,
    pub content: Option<Bytes>,
    pub custom: Vec<(String, serde_json::Value)>,
}

impl From<NodeInit> for Init {
    fn from(i: NodeInit) -> Self {
        Init { node_type: i.node_type, title: i.title, content: i.content.map(Bytes), custom: i.custom }
    }
}

impl From<Init> for NodeInit {
    fn from(i: Init) -> Self {
        NodeInit { node_type: i.node_type, title: i.title, content: i.content.map(|b| b.0), custom: i.custom }
    }
}

/// One document's answer to a reconcile (`pimble_api::SyncedDoc`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Synced {
    pub node: NodeId,
    pub diff: Bytes,
    pub state_vector: Bytes,
}

/// What a move answers (`pimble_api::Moved`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MovedWire {
    pub node: NodeId,
    pub left_shares: Vec<LeftShare>,
}

impl From<Moved> for MovedWire {
    fn from(m: Moved) -> Self {
        MovedWire { node: m.node, left_shares: m.left_shares }
    }
}

impl From<MovedWire> for Moved {
    fn from(m: MovedWire) -> Self {
        Moved { node: m.node, left_shares: m.left_shares }
    }
}

/// One change to a store (`pimble_api::StoreChange`), with the node's entry
/// after it and the point in the store's history it took, which the guest's
/// own `Pimble` keeps its entries current by
/// (docs/STRUCTURE_INDEX_CONTRACT.md section 6.2).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangeWire {
    pub store: StoreId,
    pub kind: StoreChangeKind,
    pub source: Option<String>,
    pub update: Option<Bytes>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<NodeEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<EntryVersion>,
}

impl From<StoreChange> for ChangeWire {
    fn from(c: StoreChange) -> Self {
        ChangeWire { store: c.store, kind: c.kind, source: c.source, update: c.update.map(Bytes), entry: c.entry, at: c.at }
    }
}

impl From<ChangeWire> for StoreChange {
    fn from(c: ChangeWire) -> Self {
        StoreChange { store: c.store, kind: c.kind, source: c.source, update: c.update.map(|b| b.0), entry: c.entry, at: c.at }
    }
}

/// A listing of entries (`pimble_api::Entries`): the store they live in,
/// its epoch, the counter the answer was read at, and the entries, judged.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntriesWire {
    pub store: StoreId,
    pub epoch: u64,
    pub as_of: EntryVersion,
    pub entries: Vec<NodeEntry>,
}

impl From<Entries> for EntriesWire {
    fn from(e: Entries) -> Self {
        EntriesWire { store: e.store, epoch: e.epoch, as_of: e.as_of, entries: e.entries }
    }
}

impl From<EntriesWire> for Entries {
    fn from(e: EntriesWire) -> Self {
        Entries { store: e.store, epoch: e.epoch, as_of: e.as_of, entries: e.entries }
    }
}

/// A node by its store and id (`pimble_api::Addr`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddrWire {
    pub store: StoreId,
    pub node: NodeId,
}

/// What went wrong (`pimble_api::ApiError`), variant for variant, so the
/// plugin reads the same error the app would have. Externally tagged, as
/// [`ApiReply`] is, from ABI 9.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorWire {
    ReadOnly,
    CommentOnly,
    NoGrant { sentence: String },
    NotFound { sentence: String },
    Ambiguous { sentence: String, candidates: Vec<AddrWire> },
    Deleted { addr: AddrWire },
    Locked { sentence: String },
    Refused { sentence: String },
    EncryptedStore { sentence: String },
    NotAvailable { sentence: String },
    Offline { sentence: String },
    OwnerOffline { sentence: String },
    Server { code: i32, message: String },
    Failed { sentence: String },
}

impl From<ApiError> for ErrorWire {
    fn from(e: ApiError) -> Self {
        let addr = |a: Addr| AddrWire { store: a.store, node: a.node };
        match e {
            ApiError::ReadOnly => ErrorWire::ReadOnly,
            ApiError::CommentOnly => ErrorWire::CommentOnly,
            ApiError::NoGrant { sentence } => ErrorWire::NoGrant { sentence },
            ApiError::NotFound { sentence } => ErrorWire::NotFound { sentence },
            ApiError::Ambiguous { sentence, candidates } => {
                ErrorWire::Ambiguous { sentence, candidates: candidates.into_iter().map(addr).collect() }
            }
            ApiError::Deleted { addr: a } => ErrorWire::Deleted { addr: addr(a) },
            ApiError::Locked { sentence } => ErrorWire::Locked { sentence },
            ApiError::Refused { sentence } => ErrorWire::Refused { sentence },
            ApiError::EncryptedStore { sentence } => ErrorWire::EncryptedStore { sentence },
            ApiError::NotAvailable { sentence } => ErrorWire::NotAvailable { sentence },
            ApiError::Offline { sentence } => ErrorWire::Offline { sentence },
            ApiError::OwnerOffline { sentence } => ErrorWire::OwnerOffline { sentence },
            // Said as the server said it, so a plugin built before format
            // refusals had a name reads it too (docs/FORMAT_GATE_CONTRACT.md).
            ApiError::UpdateRequired { .. } => ErrorWire::Server { code: pimble_rpc::UPDATE_REQUIRED_CODE, message: pimble_rpc::UPDATE_REQUIRED_MESSAGE.to_string() },
            ApiError::NotSaved { sentence, .. } => ErrorWire::Server { code: pimble_rpc::NOT_SAVED_CODE, message: sentence },
            ApiError::Server { code, message } => ErrorWire::Server { code, message },
            ApiError::Failed { sentence } => ErrorWire::Failed { sentence },
        }
    }
}

impl From<ErrorWire> for ApiError {
    fn from(e: ErrorWire) -> Self {
        let addr = |a: AddrWire| Addr::new(a.store, a.node);
        match e {
            ErrorWire::ReadOnly => ApiError::ReadOnly,
            ErrorWire::CommentOnly => ApiError::CommentOnly,
            ErrorWire::NoGrant { sentence } => ApiError::NoGrant { sentence },
            ErrorWire::NotFound { sentence } => ApiError::NotFound { sentence },
            ErrorWire::Ambiguous { sentence, candidates } => {
                ApiError::Ambiguous { sentence, candidates: candidates.into_iter().map(addr).collect() }
            }
            ErrorWire::Deleted { addr: a } => ApiError::Deleted { addr: addr(a) },
            ErrorWire::Locked { sentence } => ApiError::Locked { sentence },
            ErrorWire::Refused { sentence } => ApiError::Refused { sentence },
            ErrorWire::EncryptedStore { sentence } => ApiError::EncryptedStore { sentence },
            ErrorWire::NotAvailable { sentence } => ApiError::NotAvailable { sentence },
            ErrorWire::Offline { sentence } => ApiError::Offline { sentence },
            ErrorWire::OwnerOffline { sentence } => ApiError::OwnerOffline { sentence },
            ErrorWire::Server { code: pimble_rpc::UPDATE_REQUIRED_CODE, .. } => ApiError::UpdateRequired { store: None },
            ErrorWire::Server { code, message } => ApiError::Server { code, message },
            ErrorWire::Failed { sentence } => ApiError::Failed { sentence },
        }
    }
}

/// What one store can do where the host reaches it
/// (`pimble_api::StoreCapabilities`): the guest's own `Pimble` holds its own
/// entries and documents and keeps them current from the change stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub store: StoreId,
    pub encrypted: bool,
    pub mounts: bool,
    pub pictures: bool,
    pub sync_links: bool,
    pub semantic_search: bool,
    pub index_rebuild: bool,
}

impl Capabilities {
    /// What the host's backend says of `store`, for a guest.
    pub fn of(store: StoreId, c: pimble_api::StoreCapabilities) -> Self {
        Capabilities {
            store,
            encrypted: c.encrypted,
            mounts: c.mounts,
            pictures: c.pictures,
            sync_links: c.sync_links,
            semantic_search: c.semantic_search,
            index_rebuild: c.index_rebuild,
        }
    }

    /// As the guest's backend answers them.
    pub fn for_guest(&self) -> pimble_api::StoreCapabilities {
        pimble_api::StoreCapabilities {
            encrypted: self.encrypted,
            mounts: self.mounts,
            pictures: self.pictures,
            sync_links: self.sync_links,
            semantic_search: self.semantic_search,
            index_rebuild: self.index_rebuild,
        }
    }
}

/// The host's answer to an [`ApiCall`], by the shape the `Backend` method
/// answers.
///
/// Externally tagged (`{"node": {"node": ...}}`, `"done"`) from ABI 9: every
/// plugin decodes these, and serde reads an internally tagged enum by
/// buffering the whole message into its own `Content` tree first and reading
/// each variant out of that, which cost each viewer about 530 functions
/// (docs/EFFICIENCY_STUDY.md, "Plugin ABI 9, measured"). An external tag is
/// read first and the variant straight from the bytes after it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiReply {
    Done,
    /// The stores, and what each can do where the host reaches it (wave 3):
    /// a plugin's `Backend::capabilities` answers from them, so an encrypted
    /// store in the browser reads as one. Absent from a host before wave 3,
    /// which a guest reads as "every store a server's".
    Stores {
        stores: Vec<Store>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        capabilities: Vec<Capabilities>,
    },
    Node { node: Node },
    Nodes { nodes: Vec<Node> },
    Entries { entries: EntriesWire },
    Matched { matched: MatchNodesResponse },
    Synced { docs: Vec<Synced>, unknown: Vec<NodeId> },
    Id { node: NodeId },
    Moved { moved: MovedWire },
    MovedMany { moved: Vec<MovedWire> },
    Link { resolution: LinkResolution },
    Deleted { nodes: Vec<DeletedNode> },
    Results { items: Vec<SearchResultItem> },
    BlobUrl { url: BlobUrl },
    Blob { mime: String, bytes: Bytes },
    Me { sub: Option<String>, name: String },
    People { people: StorePeople },
    Mounted { node: NodeId, mount: MountRef },
    MountState { state: MountState, mount: MountRef },
    /// A subscription was made; its changes follow under the same call.
    Subscribed,
    Change { change: ChangeWire },
    /// The subscription ended (the connection did, or the plugin's approval
    /// no longer covers the store); the plugin's API makes it again.
    Ended,
    Error { error: ErrorWire },
}

impl ApiReply {
    pub fn error(e: ApiError) -> Self {
        ApiReply::Error { error: e.into() }
    }
}

/// What `pimble_resolve` is handed: an answer to one of the plugin's calls.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Resolution {
    pub call: u64,
    pub reply: ApiReply,
}

/// An API message as bytes.
pub fn encode_json<T: Serialize>(value: &T) -> Vec<u8> {
    serde_json::to_vec(value).expect("every API message encodes as JSON")
}

/// An API message from bytes, or why they are not one.
pub fn decode_json<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, String> {
    serde_json::from_slice(bytes).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pimble_core::StoreAccess;

    fn ids() -> (StoreId, NodeId) {
        (StoreId::new(), NodeId::new())
    }

    fn match_request(store: StoreId, node: NodeId) -> MatchNodesRequest {
        MatchNodesRequest {
            stores: vec![pimble_rpc::MatchPlace { store_id: store, under: Some(node) }],
            source: pimble_core::metanode::Source::default(),
            skip: vec![(store, node)],
            today: chrono::NaiveDate::from_ymd_opt(2026, 12, 9).unwrap(),
        }
    }

    /// A match names every store it looks in, each read; a listing its one.
    #[test]
    fn entry_calls_read_their_stores() {
        let (store, node) = ids();
        let other = StoreId::new();
        let mut request = match_request(store, node);
        request.stores.push(pimble_rpc::MatchPlace { store_id: other, under: None });
        assert_eq!(ApiCall::MatchNodes { request }.stores(), vec![(store, Reach::Read), (other, Reach::Read)]);
        assert_eq!(ApiCall::ChildEntries { store, node }.stores(), vec![(store, Reach::Read)]);
        assert_eq!(ApiCall::AllEntries { store }.stores(), vec![(store, Reach::Read)]);
        assert_eq!(ApiCall::Entries { store, nodes: vec![node], include_deleted: false }.stores(), vec![(store, Reach::Read)]);
    }

    #[test]
    fn calls_round_trip_with_their_bytes() {
        let (store, node) = ids();
        let calls = vec![
            ApiCall::ListStores,
            ApiCall::Sync { store, have: vec![(node, Bytes(vec![0, 1, 255]))], list_unknown: true },
            ApiCall::Apply { store, node, update: Bytes(vec![1, 2, 3, 4, 5]) },
            ApiCall::CreateNode {
                store,
                parent: node,
                init: Init { node_type: "document".into(), title: "A".into(), content: None, custom: vec![("icon".into(), serde_json::json!("star"))] },
                place: Place::After(node),
            },
            ApiCall::MoveNodes { store, nodes: vec![node], parent: node, place: Place::First },
            ApiCall::Subscribe { store },
            ApiCall::Entries { store, nodes: vec![node], include_deleted: true },
            ApiCall::ChildEntries { store, node },
            ApiCall::AllEntries { store },
            ApiCall::MatchNodes { request: match_request(store, node) },
        ];
        for call in calls {
            assert_eq!(decode_json::<ApiCall>(&encode_json(&call)).unwrap(), call);
        }
        // Bytes are base64 text, not a list of numbers.
        let text = String::from_utf8(encode_json(&ApiCall::Apply { store, node, update: Bytes(vec![1, 2, 3]) })).unwrap();
        assert!(text.contains("\"AQID\""), "{text}");
    }

    /// ABI 9's replies carry their variant as the outer key (or as the bare
    /// name of one with no fields), and an error's kind the same way.
    #[test]
    fn replies_are_externally_tagged() {
        let text = |reply: &ApiReply| String::from_utf8(encode_json(reply)).unwrap();
        assert_eq!(text(&ApiReply::Done), r#""done""#);
        assert_eq!(text(&ApiReply::error(ApiError::ReadOnly)), r#"{"error":{"error":"read_only"}}"#);
        assert_eq!(
            text(&ApiReply::error(ApiError::refused("No."))),
            r#"{"error":{"error":{"refused":{"sentence":"No."}}}}"#
        );
        let (store, node) = ids();
        assert_eq!(text(&ApiReply::Id { node }), format!(r#"{{"id":{{"node":"{node}"}}}}"#));
        assert!(matches!(decode_json::<ApiReply>(br#""subscribed""#), Ok(ApiReply::Subscribed)));
        // ABI 8's internal tag is not read as a reply.
        assert!(decode_json::<ApiReply>(br#"{"reply":"done"}"#).is_err());
        let _ = store;
    }

    #[test]
    fn replies_round_trip_with_nodes_changes_and_errors() {
        let (store, id) = ids();
        let mut node = Node::new("document");
        node.id = id;
        node.metadata.set_icon(Some("star".into()));
        node.content = vec![9, 8, 7];
        node.access = StoreAccess::Read;
        let reply = ApiReply::Nodes { nodes: vec![node.clone()] };
        let ApiReply::Nodes { nodes } = decode_json::<ApiReply>(&encode_json(&reply)).unwrap() else { panic!() };
        assert_eq!(nodes[0].content, node.content);
        assert_eq!(nodes[0].access, StoreAccess::Read);
        assert_eq!(nodes[0].metadata.icon(), Some("star"));

        // Entries keep their judgement, version and what their data keeps.
        let mut entry = node.entry();
        entry.version = EntryVersion { epoch: 4, seq: 17 };
        entry.first_line = "First line".into();
        let listing = Entries { store, epoch: 4, as_of: EntryVersion { epoch: 4, seq: 20 }, entries: vec![entry.clone()] };
        let reply = ApiReply::Entries { entries: listing.into() };
        let ApiReply::Entries { entries } = decode_json::<ApiReply>(&encode_json(&reply)).unwrap() else { panic!() };
        let back: Entries = entries.into();
        assert_eq!((back.store, back.epoch, back.as_of.seq), (store, 4, 20));
        let json = |e: &NodeEntry| serde_json::to_value(e).unwrap();
        assert_eq!(back.entries.iter().map(json).collect::<Vec<_>>(), vec![json(&entry)]);
        assert_eq!(back.entries[0].judged.map(|j| j.access), Some(StoreAccess::Read));

        let matched = MatchNodesResponse {
            hits: vec![pimble_rpc::MatchHit { store_id: store, entry: entry.clone(), key: pimble_crdt::matching::Key::Time(5) }],
            scanned: vec![pimble_rpc::ScannedStore { store_id: store, epoch: 4, as_of: EntryVersion { epoch: 4, seq: 20 } }],
        };
        let ApiReply::Matched { matched: back } = decode_json::<ApiReply>(&encode_json(&ApiReply::Matched { matched })).unwrap() else { panic!() };
        assert_eq!(json(&back.hits[0].entry), json(&entry));
        assert_eq!(back.hits[0].store_id, store);
        assert_eq!(back.scanned[0].as_of.seq, 20);

        let change = ChangeWire {
            store,
            kind: StoreChangeKind::NodeMoved { node_id: id, old_parent_id: id, new_parent_id: id },
            source: Some(plugin_client_id("hello-viewer")),
            update: Some(Bytes(vec![4, 5])),
            entry: Some(entry.clone()),
            at: Some(EntryVersion { epoch: 4, seq: 21 }),
        };
        let ApiReply::Change { change: back } = decode_json::<ApiReply>(&encode_json(&ApiReply::Change { change })).unwrap() else { panic!() };
        let back: StoreChange = back.into();
        assert_eq!(back.update, Some(vec![4, 5]));
        assert_eq!(back.source.as_deref(), Some("plugin:hello-viewer"));
        assert_eq!((back.entry.as_ref().map(json), back.at.map(|a| a.seq)), (Some(json(&entry)), Some(21)));

        for e in [
            ApiError::ReadOnly,
            ApiError::refused("This can't move into itself."),
            ApiError::Deleted { addr: Addr::new(store, id) },
            ApiError::Server { code: -32000, message: "Node not found".into() },
        ] {
            let wire = encode_json(&Resolution { call: 7, reply: ApiReply::error(e.clone()) });
            let Resolution { call, reply: ApiReply::Error { error } } = decode_json(&wire).unwrap() else { panic!() };
            assert_eq!(call, 7);
            assert_eq!(ApiError::from(error), e);
        }
    }
}
