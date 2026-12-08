//! Helpers the vault tests share.

use std::collections::HashMap;

use pimble_core::{NodeId, StoreId};
use pimble_crypto::{KeyId, SymmetricKey};

pub(super) fn scope_with(id: KeyId) -> (HashMap<KeyId, SymmetricKey>, SymmetricKey) {
    let key = SymmetricKey::generate();
    (HashMap::from([(id, key.clone())]), key)
}

pub(super) fn parts_fixture(len: usize) -> (StoreId, NodeId, KeyId, HashMap<KeyId, SymmetricKey>, SymmetricKey, Vec<u8>) {
    let store_id = StoreId::new();
    let node_id = NodeId::new();
    let key_id = KeyId::new_v4();
    let (scope, key) = scope_with(key_id);
    let plain: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
    (store_id, node_id, key_id, scope, key, plain)
}
