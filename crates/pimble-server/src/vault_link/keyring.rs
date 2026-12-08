
use super::*;

/// What the link knows of the remote's documents and their data keys
/// (docs/NODE_DOCUMENT_CONTRACT.md section 5, "Keys"). In memory only: a
/// data key is unwrapped on demand from the document's wraps with a scope
/// key the keystore holds, and is gone with the process.
#[derive(Default)]
pub(super) struct Keyring {
    /// The documents' data keys and wraps (`pimble_rpc::vault`).
    pub(super) docs: DocKeys,
    /// The documents the remote is known to hold: listed, pulled, or
    /// appended to by anyone. One that is not here is this device's to
    /// create, data key and all.
    pub(super) remote_docs: HashSet<String>,
    /// The documents read from their cursor in this connection. Anything
    /// heard of another (it entered the scope since) is fetched whole.
    pub(super) pulled: HashSet<String>,
    /// Blob key ids a refetch of the document's wraps did not resolve, so a
    /// document this device cannot read is asked about once a connection,
    /// not once an append.
    pub(super) unresolved: HashSet<(String, Uuid)>,
    /// Documents whose last pull left a blob unread for want of its key,
    /// with the retries they have left in this connection. A share's
    /// recipient that creates a document can only set its keys after its
    /// first append, so a peer that fetches in between finds a blob and no
    /// wraps; asking again a moment later finds both. A document whose key
    /// this device will never hold runs out of retries and waits for the
    /// next connect.
    pub(super) unread: HashMap<String, u32>,
}

/// How often a document left unread for want of a key is asked for again
/// within one connection.
pub(super) const UNREAD_RETRIES: u32 = 5;

impl Keyring {
    /// Everything about the remote's documents (the documents' data keys
    /// included: a twin built again gives each a new one). The scope keys are
    /// the keystore's and stay.
    pub(super) fn forget_remote(&mut self) {
        self.docs.forget_all();
        self.remote_docs.clear();
        self.pulled.clear();
        self.unresolved.clear();
        self.unread.clear();
    }

    pub(super) fn note_wraps(&mut self, doc_id: &VaultDocId, keys: Option<VaultDocKeys>) {
        if let VaultDocId::Node(node_id) = doc_id {
            self.docs.note_wraps(*node_id, keys);
        }
    }

    pub(super) fn note_listed(&mut self, doc_id: &VaultDocId, dek_id: Uuid) {
        if let VaultDocId::Node(node_id) = doc_id {
            self.docs.note_listed(*node_id, dek_id);
        }
    }
}
