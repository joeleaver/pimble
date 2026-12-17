//! End-to-end tests for the owner's half of sharing
//! (docs/NODE_DOCUMENT_CONTRACT.md section 5; `pimble_server::share`): the
//! `cloudShare*` RPCs and the share upkeep an owner's device runs (scope
//! sets, data-key wraps, the key sweep).
//!
//! The environment is `tests/common` (grown from `tests/vault_link/`'s):
//! `H`, a real `PimbleServer` in JWT mode holding the hosted `Vault` twins;
//! an axum stub standing in for the accounts service with the scoped
//! members, invitations and keys endpoints (`pimble-cloud`'s README,
//! "Sharing"); and real "desktop" `PimbleServer`s, one per device, each
//! with its own temp keystore and replicas directory. Three accounts to
//! start with (the owner, two to share with), and a fourth that appears
//! later, for an invitation sent before its address had an account.
//!
//! What the tests hold the owner's side to, above all: it hands over keys,
//! publishes scopes and hosts, and is never in the path of anyone's edit.
//! Two members edit the same shared folder's tree with the owner's server
//! stopped and see each other.

#[path = "../common/mod.rs"]
mod common;

mod access;
mod editing;
mod ended;
mod entries;
mod judgement;
mod unsent;
use pimble_host::disk::testfs as tfs;
use common::*;

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use pimble_client::PimbleClient;
use pimble_core::{NodeId, Place, StoreAccess, StoreKind, SyncState};
use pimble_crdt::NodeDoc;
use pimble_rpc::{EditOperation, MemberRole, ShareMemberStatus, StoreChangeKind, VaultDocId};
use pimble_server::{PimbleServer, ServerConfig};
use uuid::Uuid;


// ── Helpers the tests of several topics use ──────────────────────────────

/// Post `text` in discussion `node` as `client` sees it, through `applyEdit`.
async fn post(client: &PimbleClient, store_id: pimble_core::StoreId, node: NodeId, text: &str, who: &str) -> Result<(), pimble_client::ClientError> {
    use pimble_discussion::{Body, Discussion, Stamp};
    let doc = NodeDoc::load(&client.get_node(store_id, node).await.unwrap().content).unwrap();
    let (_, update) = Discussion::of_node(&doc).edit(|t| t.post(Stamp::new(None, "2026-10-21T00:00:00Z"), None, &Body::plain(text))).into_result().unwrap();
    let changes = base64::engine::general_purpose::STANDARD.encode(update.expect("a post changes the document"));
    client.apply_edit(store_id, node, who, EditOperation::IncrementalChanges { changes }).await
}

/// The texts of discussion `node`'s messages as `client` holds them.
async fn messages(client: &PimbleClient, store_id: pimble_core::StoreId, node: NodeId) -> Vec<String> {
    match client.get_node(store_id, node).await {
        Ok(node) => pimble_discussion::Discussion::of_node(&NodeDoc::load(&node.content).unwrap()).read().messages.iter().map(|m| m.body.text()).collect(),
        Err(_) => Vec::new(),
    }
}

fn sorted_uuids(mut ids: Vec<Uuid>) -> Vec<Uuid> {
    ids.sort();
    ids
}

/// An AI agent on `server` that reads the whole of `store_id`.
async fn agent_of(server: &PimbleServer, operator: &PimbleClient, store_id: pimble_core::StoreId) -> PimbleClient {
    let grant = pimble_rpc::AgentGrant { store: store_id, node: None, role: pimble_rpc::AgentRole::Reader };
    let created = operator.create_agent("Claude", vec![grant]).await.unwrap();
    PimbleClient::connect_with_auth(format!("http://{}", server.addr()), &pimble_core::AuthMethod::Bearer { token: created.key }).await.unwrap()
}

/// The names `whoCanOpen` gives for a node, sorted, and whether it says
/// there may be others.
async fn openers(client: &PimbleClient, store_id: pimble_core::StoreId, node: NodeId) -> (Vec<String>, bool) {
    let answer = client.who_can_open(store_id, node).await.expect("asking who can open");
    let mut names: Vec<String> = answer.people.into_iter().map(|person| person.name).collect();
    names.sort();
    (names, answer.incomplete)
}
