//! Pimble Cloud's accounts service failing to mint tokens, as it did for an
//! hour on 2026-12-09 (it answered 500 with its database connection lost).
//! A store shared from this computer links to this process's own relay
//! face with a token minted from the signed-in account, so its link cannot
//! connect while the service fails. Then the link asked every 30 seconds
//! (its ordinary backoff's cap) and warned each time: 240 warnings from two
//! relayed stores in 50 minutes. Now it keeps doubling its wait to the
//! longer cap of `LinkRetry::most_while_cloud_fails`, and comes back once
//! the service answers.

use super::*;
use pimble_server::link_retry::LinkRetry;
use pimble_rpc::StoreChangeKind;
use std::time::Instant;

/// The default's shape, shortened: an ordinary failure would be tried again
/// every 200 ms, a failing accounts service every 2 s.
const RETRY: LinkRetry = LinkRetry { first: Duration::from_millis(50), most: Duration::from_millis(200), most_while_cloud_fails: Duration::from_secs(2) };

async fn start_device_retrying(dir: &Path) -> (PimbleServer, PimbleClient) {
    let mut server = PimbleServer::with_config(ServerConfig { link_retry: Some(RETRY), ..device_config(dir) });
    server.start().await.expect("local server starts");
    let client = PimbleClient::connect(format!("http://{}", server.addr())).await.expect("client connects");
    (server, client)
}

#[tokio::test]
async fn a_failing_accounts_service_is_asked_less_and_less_and_the_link_returns_when_it_answers() {
    let env = spawn_env().await;
    let a_dir = tempfile::tempdir().unwrap();
    let (mut a, alice) = start_device_retrying(a_dir.path()).await;
    let fx = relayed_fixture(&env, &alice, a_dir.path()).await;

    // The app starts again while the accounts service fails: the link to the
    // relay face mints a token at its first connect, and cannot.
    drop(alice);
    a.stop().await.unwrap();
    env.stub.token_fails.store(true, Ordering::SeqCst);
    env.stub.token_asked.lock().unwrap().clear();
    let started = Instant::now();
    let (_a, alice) = start_device_retrying(a_dir.path()).await;
    alice.open_store(a_dir.path().join("a.pimble")).await.expect("the store opens again");

    tokio::time::sleep(Duration::from_secs(8)).await;
    let asked = env.stub.token_asked.lock().unwrap().clone();
    let late = asked.iter().filter(|at| at.duration_since(started) >= Duration::from_secs(4)).count();
    assert!(asked.len() >= 4, "the link keeps trying: asked {} times", asked.len());
    // Every 200 ms, the ordinary cap, would be 20 asks in those 4 seconds.
    assert!(late <= 3, "past the first seconds the service is asked every 2 s at most: {} asks in the last 4 s, {} in all", late, asked.len());
    assert!(matches!(link_state(&alice, fx.store_id).await, SyncState::Offline), "the link says it is offline");

    // The service answers again: the link is back within the longer wait.
    env.stub.token_fails.store(false, Ordering::SeqCst);
    let back = wait_until(Duration::from_secs(15), || async { matches!(link_state(&alice, fx.store_id).await, SyncState::Synced { .. }) && env.stub.relay.serves(fx.store_id) }).await;
    assert!(back, "the link connects and the store is served again: {:?}", link_state(&alice, fx.store_id).await);
}

/// A link that starts with no account signed in does not try at all until a
/// sign-in: before, it tried every 30 seconds and warned each time. (Signing
/// out leaves a connected link alone; it is the next connect that needs a
/// token, so the device starts again signed out.)
#[tokio::test]
async fn with_no_account_signed_in_the_link_waits_for_a_sign_in() {
    let env = spawn_env().await;
    let a_dir = tempfile::tempdir().unwrap();
    let (mut a, alice) = start_device_retrying(a_dir.path()).await;
    let fx = relayed_fixture(&env, &alice, a_dir.path()).await;

    alice.cloud_sign_out().await.expect("signing out");
    drop(alice);
    a.stop().await.unwrap();
    env.stub.token_asked.lock().unwrap().clear();
    let (_a, alice) = start_device_retrying(a_dir.path()).await;
    alice.open_store(a_dir.path().join("a.pimble")).await.expect("the store opens again");
    let mut changes = alice.subscribe_store_changes(fx.store_id).await.expect("subscribing");

    // Every try to connect says `Syncing` first, and its failure `Offline`:
    // a link that kept trying (every 50 to 200 ms with `RETRY`) would flap
    // between the two. Waiting for a sign-in, it says `Offline` and is still.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    let mut offline_seen = false;
    let mut tries_after = 0;
    // Only the deadline ends the watch: a subscription that ended early
    // would watch nothing, and pass.
    while let Ok(next) = tokio::time::timeout_at(deadline, changes.next()).await {
        let change = next.expect("the subscription stays open").expect("a change notification");
        match change.change_kind {
            StoreChangeKind::SyncStateChanged { state: SyncState::Offline } => offline_seen = true,
            StoreChangeKind::SyncStateChanged { state: SyncState::Syncing } if offline_seen => tries_after += 1,
            _ => {}
        }
    }
    assert!(matches!(link_state(&alice, fx.store_id).await, SyncState::Offline), "signed out, the link is offline: {:?}", link_state(&alice, fx.store_id).await);
    assert_eq!(tries_after, 0, "with nobody signed in the link does not try again");
    assert!(env.stub.token_asked.lock().unwrap().is_empty(), "nothing asks for a token while nobody is signed in");

    env.sign_in(&alice, ALICE).await;
    let back = wait_until(Duration::from_secs(20), || async { matches!(link_state(&alice, fx.store_id).await, SyncState::Synced { .. }) }).await;
    assert!(back, "a sign-in brings the link back: {:?}", link_state(&alice, fx.store_id).await);
}
