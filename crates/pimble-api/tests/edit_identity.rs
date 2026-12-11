//! The content edits made through one `Pimble` are one yrs client's per node
//! (`crate::editors`): `Pimble::edit` edits a fresh copy of the document each
//! time and hands the node's parked identity from one copy to the next, so an
//! agent's edits squash in the document instead of adding a client each.

use std::time::Duration;

use pimble_api::rpc::RpcBackend;
use pimble_api::{recipes, Addr, ApiError, Change, Pimble};
use pimble_client::PimbleClient;
use pimble_core::{NodeId, Place};
use pimble_server::{PimbleServer, ServerConfig};
use yrs::updates::decoder::Decode;

/// How many yrs clients wrote the server's copy of `addr`.
async fn clients(service: &PimbleClient, addr: Addr) -> usize {
    let node = service.get_node(addr.store, addr.node).await.unwrap();
    yrs::Update::decode_v1(&node.content).unwrap().state_vector().len()
}

/// Wait for `api` to hear a change of `node`.
async fn heard(api: &Pimble, node: NodeId) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match api.next_change().await {
                Some(Change::Store(c)) if pimble_api::backend::document_of(&c.kind) == Some(node) => return,
                Some(_) => continue,
                None => panic!("nothing is subscribed"),
            }
        }
    })
    .await
    .expect("the change arrives");
}

#[tokio::test]
async fn an_agents_edits_of_a_node_are_one_client() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = PimbleServer::with_config(ServerConfig::in_dir(dir.path()));
    server.start().await.expect("server starts");
    let url = format!("http://{}", server.addr());
    let service = PimbleClient::connect(&url).await.unwrap();
    let (store, root) = service.create_store(dir.path().join("work.pimble"), "Work").await.unwrap();
    let api = Pimble::new(RpcBackend::over(PimbleClient::connect(&url).await.unwrap()), "test:edit-identity");

    let addr = api.create(Addr::new(store, root), Place::Last, recipes::document_from_markdown("Plans", "# Plans\n\nFirst").unwrap()).await.unwrap();
    let made = clients(&service, addr).await;

    // The first edit adds the agent's client; the next ones add none.
    api.edit(addr, |doc, _| doc.append_markdown("Second").map(drop)).await.unwrap();
    let first = clients(&service, addr).await;
    assert_eq!(first, made + 1);
    for i in 0..5 {
        api.edit(addr, move |doc, _| doc.append_markdown(&format!("More {i}")).map(drop)).await.unwrap();
        api.edit(addr, move |doc, _| doc.replace_text(&format!("More {i}"), &format!("More {i}, changed")).map(drop))
            .await
            .unwrap();
    }
    assert_eq!(clients(&service, addr).await, first);

    // A refusal sends nothing and keeps the identity.
    let refused = api.edit(addr, |doc, _| doc.replace_text("not in the note", "x").map(drop)).await;
    assert!(matches!(refused, Err(ApiError::Refused { .. })), "{refused:?}");
    api.edit(addr, |doc, _| doc.append_markdown("After the refusal").map(drop)).await.unwrap();
    assert_eq!(clients(&service, addr).await, first);

    // Someone else edits (their own client); the agent's next edit resumes over
    // it, still as its one client, and both edits are there.
    service.edit_node(store, addr.node, "elsewhere", |doc, _| doc.append_markdown("From elsewhere").map(drop)).await.unwrap();
    heard(&api, addr.node).await;
    let with_theirs = clients(&service, addr).await;
    api.edit(addr, |doc, _| doc.replace_text("From elsewhere", "From elsewhere, seen").map(drop)).await.unwrap();
    assert_eq!(clients(&service, addr).await, with_theirs);
    let md = pimble_crdt::NodeDoc::load(&service.get_node(store, addr.node).await.unwrap().content).unwrap().markdown().unwrap();
    assert!(md.contains("More 4, changed") && md.contains("After the refusal") && md.contains("From elsewhere, seen"), "{md}");
    let _ = server.stop().await;
}
