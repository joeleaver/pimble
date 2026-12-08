//! What a reconnect between replicas in step costs on a real-sized store
//! (docs/STRUCTURE_INDEX_CONTRACT.md wave 0, section 10). Ignored: it needs a
//! store to copy, named by `PIMBLE_RECONNECT_STORE` (a `.pimble` folder; only
//! its `manifest.json` and `nodes/` are copied, so no `sync.json` of the
//! original ever starts a link anywhere but the local stack). Never a store in
//! use: copy one first.
//!
//! ```bash
//! PIMBLE_RECONNECT_STORE=/path/to/copy.pimble cargo test --release -p pimble-server \
//!   --test vault_reconnect_cost -- --ignored --nocapture
//! ```
//!
//! It hosts the copy on the stub stack, lets it settle, then takes the
//! network away and gives it back `PIMBLE_RECONNECT_ROUNDS` times (5 by
//! default), and prints per round the wall time from the network's return to
//! `Synced`, the CPU this process spent in that time (the device, the hosted
//! server and the stub all run in it) and the diffs the link encoded. The link
//! says `Synced` once its catch-up is done and before the state reports that
//! follow it (`compare_at_connect`), so the numbers are the connect and the
//! catch-up, not the reports. CPU is read from `/proc/self/stat` in clock
//! ticks taken as 10 ms (`CLK_TCK` 100, the Linux default).

mod common;
use common::*;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pimble_client::PimbleClient;
use pimble_core::{StoreId, SyncState};
use pimble_server::faults::LinkFaults;
use pimble_server::{PimbleServer, ServerConfig};

async fn synced(client: &PimbleClient, store_id: StoreId) -> bool {
    matches!(client.get_store_sync(store_id).await, Ok((_, SyncState::Synced { .. })))
}

/// This process's user and system CPU so far (`/proc/self/stat`, in clock ticks of 10 ms).
fn cpu() -> Duration {
    let stat = std::fs::read_to_string("/proc/self/stat").expect("/proc/self/stat");
    // The fields after the command's closing parenthesis; utime and stime are the 12th and 13th.
    let after = &stat[stat.rfind(')').expect("a stat line") + 2..];
    let fields: Vec<&str> = after.split_whitespace().collect();
    let ticks: u64 = fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap();
    Duration::from_millis(ticks * 10)
}

fn copy_store(from: &Path, to: &Path) {
    std::fs::create_dir_all(to.join("nodes")).unwrap();
    std::fs::copy(from.join("manifest.json"), to.join("manifest.json")).expect("the store has a manifest");
    for entry in std::fs::read_dir(from.join("nodes")).expect("the store has nodes/") {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), to.join("nodes").join(entry.file_name())).unwrap();
    }
}

#[tokio::test]
#[ignore = "needs PIMBLE_RECONNECT_STORE, a copy of a store to measure"]
async fn reconnect_cost_on_a_store_copy() {
    let source = PathBuf::from(std::env::var("PIMBLE_RECONNECT_STORE").expect("PIMBLE_RECONNECT_STORE names a store copy"));
    let rounds: usize = std::env::var("PIMBLE_RECONNECT_ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(5);

    let env = spawn_env().await;
    let faults = Arc::new(LinkFaults::new());
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("copy.pimble");
    copy_store(&source, &store_path);
    let mut server = PimbleServer::with_config(ServerConfig { link_faults: Some(Arc::clone(&faults)), ..device_config(dir.path()) });
    server.start().await.expect("the device starts");
    let client = PimbleClient::connect(format!("http://{}", server.addr())).await.unwrap();
    env.sign_in(&client, ALICE).await;
    let store = client.open_store(&store_path).await.expect("the copy opens");
    let store_id = store.id;
    let hosting = Instant::now();
    client.cloud_host_store(store_id).await.expect("the copy is hosted on the stub stack");
    let hosted = wait_until(Duration::from_secs(600), || async { synced(&client, store_id).await }).await;
    assert!(hosted, "the copy is hosted and synced");
    // Quiet: the hosting's pushes and the first reports behind it.
    tokio::time::sleep(Duration::from_secs(10)).await;
    let documents = env.h_admin.vault_list_docs(store_id).await.expect("the twin lists its documents").len();
    println!("hosted {documents} documents in {:.1} s", hosting.elapsed().as_secs_f64());

    let total = |faults: &LinkFaults| faults.diffs_encoded().values().map(|n| *n as u64).sum::<u64>();
    for round in 1..=rounds {
        faults.set_offline(true);
        assert!(wait_until(Duration::from_secs(15), || async { !synced(&client, store_id).await }).await, "the link notices");
        let diffs_before = total(&faults);
        let (wall, cpu_before) = (Instant::now(), cpu());
        faults.set_offline(false);
        assert!(wait_until(Duration::from_secs(120), || async { synced(&client, store_id).await }).await, "the link connects again");
        let (wall, spent) = (wall.elapsed(), cpu() - cpu_before);
        println!(
            "round {round}: back to synced in {:.0} ms wall, {:.0} ms CPU, {} diffs encoded",
            wall.as_secs_f64() * 1000.0,
            spent.as_secs_f64() * 1000.0,
            total(&faults) - diffs_before
        );
        // Let the reports after the reconcile finish before the next round.
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}
