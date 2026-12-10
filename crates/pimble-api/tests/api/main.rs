//! The API over a real server (`RpcBackend` against an in-process
//! `PimbleServer`): naming, held documents kept current by the
//! subscription, the one write, links followed where nodes went, creation
//! under mounts, refusals before anything is sent, and a subscription made
//! again after it ends; the tree view and moves over held documents,
//! metanodes, what points at a node, and splitting a note. One module per
//! topic, with the stack and the counting backend in `common`.

mod basics;
mod common;
mod held;
mod metanodes;
mod pointing;
mod split;
mod tree;
