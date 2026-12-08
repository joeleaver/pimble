//! Pimble Cloud account operations of the local server.

use pimble_core::{NodeId, StoreId};
use serde::{Deserialize, Serialize};

// ============================================================================
// Cloud (Pimble Cloud account) Operations, docs/CRYPTO_CONTRACT.md
// "Desktop (E, after B): sign-in and the encrypting link"
// ============================================================================
//
// Service-only: a desktop app's local server calls these on its own behalf
// (there is one signed-in account per running server, held in
// `pimble_server::keystore::Keystore`), never a user principal over a
// hosted, JWT-verified connection.

/// Sign in to a Pimble Cloud account: derive `auth_key`/`kek` from
/// `password` against the account's KDF parameters, log in, fetch and
/// unwrap the account's keys with `kek`, and persist all of it (email,
/// cloud url, session token, unwrapped keys) in the local keystore.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudSignInRequest {
    /// The accounts service's base URL, e.g. `https://pimble.app`.
    pub url: String,
    pub email: String,
    pub password: String,
}

/// Whether this server currently holds a signed-in Pimble Cloud account.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudStatusResponse {
    pub signed_in: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// The account's id (its `sub`): who a board element is stamped as
    /// (docs/IMAGE_MARKUP_CONTRACT.md section 6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// How this computer's connections to Pimble Cloud are doing, while an
    /// account is signed in (`cloudConnectionChanged` says when it changes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<CloudConnection>,
}

/// How this computer's connections to Pimble Cloud are doing, all of them
/// together: the tunnel that lets people reach what is shared from here
/// (docs/RELAY_CONTRACT.md) and the encrypted links of hosted and shared
/// stores (docs/CRYPTO_CONTRACT.md). The status bar shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudConnection {
    pub reach: CloudReach,
    /// What it means, in a sentence or two: what is connected, or what
    /// cannot be reached and what that stops.
    pub sentence: String,
    /// Pimble Cloud refused the account's session (it expired, or was
    /// signed out elsewhere): the app says "sign-in expired" and offers to
    /// sign in again. Nothing that needs the session is tried until then.
    #[serde(default)]
    pub session_expired: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloudReach {
    /// Signed in, and nothing here needs a connection right now.
    Idle,
    Connecting,
    Connected,
    /// Something here cannot reach Pimble Cloud (or, for what is shared from
    /// here, cannot be served by it).
    Offline,
}

/// Host a local store's encrypted twin on Pimble Cloud: create a hosted
/// store of kind `vault` under the local store's own id, generate a store
/// key, wrap it to the signed-in account, upload the envelope, and link the
/// local store to the hosted twin in vault mode.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudHostStoreRequest {
    pub store_id: StoreId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudHostStoreResponse {
    pub store_id: StoreId,
}

/// One store the signed-in account has a grant on, as the accounts service
/// reports it (`GET /api/v1/stores`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudHostedStoreInfo {
    pub store_id: String,
    pub name: String,
    pub role: String,
    /// `"plain"` or `"vault"`.
    pub kind: String,
    pub created_at: String,
    /// The shared node, when the grant is a share of one subtree of the store
    /// rather than the whole store (docs/NODE_DOCUMENT_CONTRACT.md section 5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<NodeId>,
    /// An owner's email, when the signed-in account is not an owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_by: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudListHostedStoresResponse {
    pub stores: Vec<CloudHostedStoreInfo>,
    /// The `store_id`s among `stores` whose tier is `relay`
    /// (docs/RELAY_CONTRACT.md): served from their owner's computer through
    /// Pimble Cloud's relay, not hosted. Every other row is `hosted`. Beside
    /// the rows rather than a field of each, so a row stays what callers
    /// already build and match.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relayed: Vec<String>,
}

impl CloudListHostedStoresResponse {
    /// `"relay"` or `"hosted"`, as the accounts service names a row's tier.
    pub fn tier_of(&self, store_id: &str) -> &'static str {
        if self.relayed.iter().any(|id| id == store_id) {
            "relay"
        } else {
            "hosted"
        }
    }
}

/// Share a local store from this computer (docs/RELAY_CONTRACT.md): nothing
/// of it is uploaded. Its encrypted twin is kept on this machine, on this
/// server's own relay face, and the people it is shared with reach it
/// through Pimble Cloud's relay while this computer is on and online.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudRelayStoreRequest {
    pub store_id: StoreId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudRelayStoreResponse {
    pub store_id: StoreId,
}

/// The way back from `cloudRelayStore`. Refused while the store has shares.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudStopRelayingRequest {
    pub store_id: StoreId,
}

/// Add an already-hosted store as a local replica: fetch the caller's key
/// envelopes for it, unwrap them, create an empty local `Plain` store under
/// the same id, and link it to the hosted twin in vault mode.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudAddHostedStoreRequest {
    pub store_id: StoreId,
}
