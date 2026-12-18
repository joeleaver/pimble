//! A newer Pimble that finds an older one with changes on no disk: the older
//! one keeps its port, and the newer says why instead of waiting for it.
//! The one test of its binary, because it sets the environment
//! `ensure_connected` reads.

use pimble_client::PimbleClient;
use pimble_host::disk::faulty::{Faulted, FaultyDisk};
use pimble_host::Disk;
use pimble_server::{local, PimbleServer, ServerConfig};
use pimble_store::StoreManager;

#[tokio::test]
async fn a_refused_hand_over_names_the_store_that_is_not_saved() {
    let dir = tempfile::tempdir().unwrap();
    let mut old = PimbleServer::with_config(ServerConfig {
        addr: "127.0.0.1:0".parse().unwrap(),
        reported_version: Some("0.0.1".into()),
        ..ServerConfig::in_dir(dir.path())
    });
    let (disk, faults) = FaultyDisk::over(Disk::default());
    *old.store_manager().write().await = StoreManager::new().on_disk(disk);
    old.start().await.unwrap();
    // SAFETY: this binary has no other test, and nothing has read it yet.
    unsafe {
        std::env::set_var("PIMBLE_APP_ADDR", old.addr().to_string());
        std::env::set_var("XDG_CONFIG_HOME", dir.path().join("config"));
        std::env::set_var("XDG_DATA_HOME", dir.path().join("data"));
    }
    let client = PimbleClient::connect(format!("http://{}", old.addr())).await.unwrap();
    let (store_id, root) = client.create_store(dir.path().join("t.pimble"), "Work").await.unwrap();
    faults.fail(Faulted::Rename, "/nodes/", usize::MAX);
    client.create_node(store_id, Some(root), "document", "Note").await.unwrap();

    let Err(refused) = local::ensure_connected().await else { panic!("the older server handed over") };
    let said = refused.to_string();
    assert!(said.contains("would not hand over") && said.contains("“Work”"), "{said}");
    assert!(client.get_node(store_id, root).await.is_ok(), "the older server still serves");

    faults.clear();
    old.stop().await.unwrap();
}
