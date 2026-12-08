//! Sealing and opening one blob, and why one does not open.

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD};
use pimble_core::{NodeId, StoreId};
use pimble_crypto::{Blob, CryptoError, KeyId, SymmetricKey, blob_aad};

use crate::VaultDocId;

// ── Blobs ───────────────────────────────────────────────────────────────────

/// base64url without padding is what the contract specifies; the padded and
/// standard alphabets are accepted too, so a server that encodes either way
/// still reads.
pub fn decode_blob(encoded: &str) -> Result<Vec<u8>, String> {
    URL_SAFE_NO_PAD
        .decode(encoded)
        .or_else(|_| URL_SAFE.decode(encoded))
        .or_else(|_| STANDARD.decode(encoded))
        .map_err(|e| format!("the blob would not decode: {e}"))
}

/// Encrypt one update (or a whole document, for a snapshot) of `node_id`
/// under `key`, as the wire carries it.
pub fn seal(store_id: StoreId, node_id: NodeId, key_id: KeyId, key: &SymmetricKey, plaintext: &[u8]) -> String {
    let aad = blob_aad(&store_id.to_string(), &VaultDocId::Node(node_id).as_str());
    URL_SAFE_NO_PAD.encode(Blob::encrypt(key, key_id, &aad, plaintext))
}

/// Why a blob did not open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unopened {
    /// Not base64, or no blob header.
    Malformed(String),
    /// No key this client holds or can unwrap is the one the header names.
    NoKey(KeyId),
    /// The named key is held and the blob does not decrypt under it.
    Failed(String),
    /// Written in a format newer than this client reads (a blob version it
    /// does not know): made by a newer Pimble.
    Newer,
    /// Parts of a group that is not all here.
    Incomplete,
}

impl Unopened {
    /// Why the document waits, as the sentence the app and the MCP show
    /// (docs/SYNC_LIMITS_CONTRACT.md, "Saying what waits").
    pub fn reason(&self) -> String {
        match self {
            Unopened::NoKey(_) => WAITING_FOR_KEY.to_string(),
            Unopened::Newer => MADE_BY_NEWER.to_string(),
            Unopened::Incomplete => "Part of a large change to it has not arrived yet.".to_string(),
            Unopened::Malformed(message) | Unopened::Failed(message) => format!("A change to it would not open here ({message})."),
        }
    }
}

/// A document waiting for a key this device does not hold.
pub const WAITING_FOR_KEY: &str = "Waiting for its key: no key on this device opens it yet.";
/// A document written in a format this client does not read.
pub const MADE_BY_NEWER: &str = "Made by a newer Pimble: update Pimble on this device to read it.";
/// An update the remote would not take for its size, from a remote that
/// takes nothing in parts.
pub const TOO_LARGE_FOR_REMOTE: &str = "Too large for the server it syncs with, which needs a newer Pimble to take it in parts.";

/// A blob's header, as an error that tells a newer format from damage.
pub(super) fn header_key_id(blob: &[u8]) -> Result<KeyId, Unopened> {
    Blob::key_id(blob).map_err(|e| match e {
        CryptoError::UnsupportedVersion(_) => Unopened::Newer,
        other => Unopened::Malformed(other.to_string()),
    })
}

impl std::fmt::Display for Unopened {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unopened::Malformed(message) => write!(f, "malformed blob: {message}"),
            Unopened::NoKey(key_id) => write!(f, "no key {key_id} held here"),
            Unopened::Failed(message) => write!(f, "decryption failed: {message}"),
            Unopened::Newer => f.write_str("made by a newer Pimble"),
            Unopened::Incomplete => f.write_str("parts of it have not all arrived"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::test_support::parts_fixture;
    use crate::vault::DocKeys;

    #[test]
    fn a_blob_of_a_newer_format_says_so() {
        let (store_id, node_id, key_id, scope, key, _) = parts_fixture(1);
        let mut raw = decode_blob(&seal(store_id, node_id, key_id, &key, b"x")).unwrap();
        raw[2] = 2;
        let encoded = URL_SAFE_NO_PAD.encode(raw);
        let mut keys = DocKeys::default();
        assert_eq!(keys.open(store_id, node_id, &encoded, &scope), Err(Unopened::Newer));
        assert_eq!(Unopened::Newer.reason(), MADE_BY_NEWER);
    }
}
