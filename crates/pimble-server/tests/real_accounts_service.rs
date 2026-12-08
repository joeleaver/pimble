//! Pimble against the REAL accounts service: the `rhypedb-server` and
//! `pimble-cloud` binaries as children of the test (`accounts_stack`), a
//! real `PimbleServer` in JWT mode as the hosted server `H`, and the edge
//! proxy that gives them one public origin, as jkbase does.
//!
//! Everything in `tests/vault_link/` and `tests/share/` drives an axum stub of the
//! accounts service; these walk the same flows against the real one: real
//! signups (built with real `pimble-crypto` output), the verification links
//! `pimble-cloud`'s `LogMailer` logs, sign-in, hosting, a second device,
//! sharing with scoped members, and the token's role per root as the real
//! service mints it. Each test skips itself (saying why on stderr) when
//! either binary is missing, unless CI's `RHYPEDB_SERVER_REQUIRED` and
//! `PIMBLE_CLOUD_REQUIRED` make that a failure.

mod accounts_stack;
mod common;
mod pimble_cloud_bin;
mod rhypedb_bin;

use std::path::Path;
use std::time::Duration;

use accounts_stack::{Cloud, EdgeProxy, RhypeDb};
use common::*;
use pimble_client::PimbleClient;
use pimble_core::{AuthMethod, NodeId, StoreAccess, StoreId, SyncState};
use pimble_crypto::{derive_password_keys, wrap_account_keys, AccountKeys};
use pimble_rpc::{MemberRole, ShareMemberStatus, VaultDocId};
use pimble_server::{PimbleServer, ServerConfig};
use serde_json::json;
use uuid::Uuid;

/// A real signup with real `pimble-crypto` output, then the verification
/// link `LogMailer` logged for it (the newest one in the log).
async fn sign_up_and_verify(cloud_url: &str, cloud_log: &Path, email: &str, password: &str) {
    let kdf = cheap_kdf_params();
    let password_keys = derive_password_keys(password, &kdf).unwrap();
    let account_keys = AccountKeys::generate();
    let recovery_kdf = cheap_kdf_params();
    let recovery_kek = pimble_crypto::derive_recovery_kek(&pimble_crypto::generate_recovery_code(), &recovery_kdf).unwrap();
    let logged_before = std::fs::read_to_string(cloud_log).map(|log| log.len()).unwrap_or(0);

    let signup = reqwest::Client::new()
        .post(format!("{cloud_url}/api/v1/signup"))
        .json(&json!({
            "email": email,
            "auth_key": pimble_crypto::encode_auth_key(&password_keys.auth_key),
            "kdf": kdf,
            "public_keys": account_keys.public_keys(),
            "account_key_blob": wrap_account_keys(&account_keys, &password_keys.kek).unwrap(),
            "recovery_salt": recovery_kdf.salt,
            "recovery_key_blob": wrap_account_keys(&account_keys, &recovery_kek).unwrap(),
        }))
        .send()
        .await
        .expect("signup request sends");
    assert_eq!(signup.status(), 202, "signup of {email}");

    let mut verify_url = None;
    let found = wait_until(Duration::from_secs(5), || {
        let log = std::fs::read_to_string(cloud_log).unwrap_or_default();
        let link = log.get(logged_before..).and_then(|fresh| {
            let start = fresh.find("/api/v1/verify?token=")?;
            let rest = &fresh[start..];
            let end = rest.find(|c: char| c.is_whitespace() || c == '"' || c == '\\').unwrap_or(rest.len());
            Some(rest[..end].to_string())
        });
        let found = link.is_some();
        if found {
            verify_url = link;
        }
        async move { found }
    })
    .await;
    assert!(found, "the verification link for {email} must appear in pimble-cloud's log");
    let no_redirect = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let verified = no_redirect.get(format!("{cloud_url}{}", verify_url.unwrap())).send().await.expect("verify link is reachable");
    assert_eq!(verified.status(), 303);
    assert!(verified.headers().get("location").unwrap().to_str().unwrap().contains("verified=1"), "verification of {email}");
}

/// The verification link `pimble-cloud`'s `LogMailer` writes at `info`
/// (`RUST_LOG=pimble_cloud=info`, set on the child below) — polls the
/// captured log file until the link appears.
async fn wait_for_verify_url(log_path: &Path, timeout: Duration) -> Option<String> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Ok(contents) = std::fs::read_to_string(log_path) {
            if let Some(start) = contents.find("/api/v1/verify?token=") {
                let rest = &contents[start..];
                let end = rest.find(|c: char| c.is_whitespace() || c == '"' || c == '\\').unwrap_or(rest.len());
                return Some(rest[..end].to_string());
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_children_nonempty(client: &PimbleClient, store_id: StoreId, node_id: NodeId) -> (StoreId, Vec<pimble_core::Node>) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok((sid, children)) = client.get_children(store_id, node_id).await {
            if !children.is_empty() {
                return (sid, children);
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return (store_id, Vec::new());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}


#[tokio::test]
async fn sharing_against_the_real_accounts_service() {
    let Some(rhypedb_bin) = rhypedb_bin::find() else {
        eprintln!("SKIPPING sharing_against_the_real_accounts_service: no rhypedb-server binary found (set RHYPEDB_SERVER_BIN, or build ~/dev/rhypedb)");
        return;
    };
    let Some(cloud_bin) = pimble_cloud_bin::find() else {
        eprintln!("SKIPPING sharing_against_the_real_accounts_service: no pimble-cloud binary found (set PIMBLE_CLOUD_BIN, or `cargo build -p pimble-cloud --release`)");
        return;
    };

    let rhypedb = RhypeDb::start(&rhypedb_bin).await;

    let h_dir = tempfile::tempdir().unwrap();
    let h_token = "h-service-token".to_string();
    let proxy = EdgeProxy::bind();
    let cloud_url = format!("http://127.0.0.1:{}", proxy.port);
    let issuer = format!("{cloud_url}/api/v1");
    let mut h = PimbleServer::with_config(ServerConfig {
        auth_token: Some(h_token.clone()),
        jwks_url: Some(format!("{issuer}/.well-known/jwks.json").parse().unwrap()),
        jwt_issuer: Some(issuer),
        ..ServerConfig::in_dir(h_dir.path())
    });
    h.start().await.expect("H starts");
    let h_url = format!("http://{}", h.addr());
    let h_admin = PimbleClient::connect_with_auth(&h_url, &AuthMethod::Bearer { token: h_token.clone() }).await.expect("admin client connects to H");

    let cloud_stores_dir = tempfile::tempdir().unwrap();
    let cloud_log = h_dir.path().join("cloud.log");
    let cloud = Cloud::start(&cloud_bin, &cloud_log, |command| {
        command
            .env("RHYPEDB_ADDR", format!("127.0.0.1:{}", rhypedb.tcp_port))
            .env("PIMBLE_SERVER_URL", &h_url)
            .env("PIMBLE_SERVER_TOKEN", &h_token)
            .env("PIMBLE_STORES_DIR", cloud_stores_dir.path())
            .env("PIMBLE_CLOUD_DEV_SIGNING_SEED", format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()))
            .env("PIMBLE_CLOUD_PUBLIC_URL", &cloud_url);
    })
    .await;
    proxy.serve(cloud.port, h.addr().port());

    let tag = Uuid::new_v4().simple().to_string();
    let (alice_email, bob_email, late_email) = (format!("alice-{tag}@example.com"), format!("bob-{tag}@example.com"), format!("late-{tag}@example.com"));
    let password = "correct horse battery staple";
    sign_up_and_verify(&cloud_url, &cloud_log, &alice_email, password).await;
    sign_up_and_verify(&cloud_url, &cloud_log, &bob_email, password).await;

    // The owner: a hosted store with a folder to share and a document not to.
    let (mut a, alice, a_dir) = start_local_server().await;
    alice.cloud_sign_in(&cloud_url, &alice_email, password).await.expect("the owner signs in");
    let (store_id, root_id) = alice.create_store(a_dir.path().join("a.pimble"), "Alice's Notes").await.unwrap();
    let shared = alice.create_node(store_id, Some(root_id), "folder", "Holiday").await.unwrap();
    let inside = alice.create_node(store_id, Some(shared), "document", "Packing").await.unwrap();
    let private = alice.create_node(store_id, Some(root_id), "document", "Diary").await.unwrap();
    seed_content(&alice, store_id, inside, "seed", "socks and a map").await;
    seed_content(&alice, store_id, private, "seed", "PRIVATE-DIARY-TEXT").await;
    alice.cloud_host_store(store_id).await.expect("hosting against the real service");
    let seeded = wait_until(Duration::from_secs(15), || async {
        let listed = h_admin.vault_list_docs(store_id).await.unwrap_or_default();
        [root_id, shared, inside, private].iter().all(|id| listed.iter().any(|d| d.doc_id == VaultDocId::Node(*id) && d.head > 0))
    })
    .await;
    assert!(seeded);

    // Share, and invite an account that exists: the grant, and the key at once.
    let answer = alice.cloud_share_node(store_id, shared, "Holiday Plans").await.expect("cloudShareNode against the real service");
    assert_eq!(answer.members.iter().map(|m| (m.email.as_str(), m.role)).collect::<Vec<_>>(), vec![(alice_email.as_str(), MemberRole::Owner)]);
    assert!(matches!(answer.share.state, SyncState::Synced { .. }), "{:?}", answer.share.state);
    let answer = alice.cloud_share_invite(store_id, shared, &bob_email, MemberRole::Editor).await.expect("cloudShareInvite against the real service");
    assert_eq!(
        answer.members.iter().map(|m| (m.email.as_str(), m.role, m.status)).collect::<Vec<_>>(),
        vec![(alice_email.as_str(), MemberRole::Owner, ShareMemberStatus::Active), (bob_email.as_str(), MemberRole::Editor, ShareMemberStatus::Active)]
    );

    // The member: the real service's rows and token (a role per root) make
    // a partial replica, and both sides edit the tree.
    let (mut b, bob, b_dir) = start_local_server().await;
    bob.cloud_sign_in(&cloud_url, &bob_email, password).await.expect("the member signs in");
    let rows = bob.cloud_list_hosted_stores().await.unwrap();
    assert_eq!(rows.iter().map(|r| (r.root, r.name.as_str(), r.role.as_str(), r.shared_by.as_deref())).collect::<Vec<_>>(), vec![(Some(shared), "Holiday Plans", "editor", alice_email.split('@').next())]);
    let store = bob.cloud_add_hosted_store(store_id).await.expect("the share is added as a partial replica");
    assert_eq!((store.roots.clone(), store.name.as_str()), (vec![shared], "Holiday Plans"));
    assert!(wait_until(Duration::from_secs(15), || async { node_text(&bob, store_id, inside).await.contains("socks and a map") }).await, "read with the share's key");
    assert!(bob.get_node(store_id, private).await.is_err() && !contains_bytes_recursive(b_dir.path(), b"PRIVATE-DIARY-TEXT"));
    let ferry = bob.create_node(store_id, Some(shared), "document", "Ferry").await.unwrap();
    assert!(wait_until(Duration::from_secs(20), || async { child_ids(&alice, store_id, shared).await == vec![inside, ferry] }).await, "the member's create reaches the owner");
    rename(&alice, store_id, ferry, "Night ferry").await;
    assert!(wait_until(Duration::from_secs(10), || async { node_title(&bob, store_id, ferry).await == "Night ferry" }).await, "the owner's rename reaches the member");

    // An address with no account: invited, claimed when it verifies, and
    // handed the key by the owner's sweep.
    let answer = alice.cloud_share_invite(store_id, shared, &late_email, MemberRole::Reader).await.expect("inviting an address with no account");
    assert_eq!(answer.members.last().map(|m| (m.email.as_str(), m.status)), Some((late_email.as_str(), ShareMemberStatus::Invited)));
    sign_up_and_verify(&cloud_url, &cloud_log, &late_email, password).await;
    let handed = wait_until(SWEEP_EVERY * 5 + Duration::from_secs(5), || async {
        alice.cloud_share_info(store_id, shared).await.is_ok_and(|info| info.members.iter().any(|m| m.email == late_email && m.status == ShareMemberStatus::Active))
    })
    .await;
    assert!(handed, "the sweep hands the key to the member who turned up: {:?}", alice.cloud_share_info(store_id, shared).await.map(|info| info.members));
    let (mut l, late, _l_dir) = start_local_server().await;
    late.cloud_sign_in(&cloud_url, &late_email, password).await.unwrap();
    assert_eq!(late.cloud_add_hosted_store(store_id).await.expect("the late member adds the share").access, StoreAccess::Read);
    assert!(wait_until(Duration::from_secs(15), || async { node_text(&late, store_id, inside).await.contains("socks and a map") }).await);

    // Remove one, stop the rest.
    let after = alice.cloud_share_remove_member(store_id, shared, &late_email).await.expect("cloudShareRemoveMember against the real service");
    assert_eq!(after.members.len(), 2);
    alice.cloud_stop_sharing(store_id, shared).await.expect("cloudStopSharing against the real service");
    assert!(bob.cloud_list_hosted_stores().await.unwrap().is_empty(), "the member's grant is gone");
    assert!(h_admin.get_scopes(store_id).await.unwrap().iter().all(|scope| scope.root != shared), "and the scope");
    assert!(alice.get_node(store_id, shared).await.unwrap().metadata.share().is_none(), "and the marker");
    assert!(h_admin.vault_list_docs(store_id).await.unwrap().iter().any(|d| d.doc_id == VaultDocId::Node(ferry)), "the documents stay hosted");
    assert!(alice.cloud_list_hosted_stores().await.unwrap().iter().any(|row| row.store_id == store_id.to_string() && row.role == "owner"));

    a.stop().await.unwrap();
    b.stop().await.unwrap();
    l.stop().await.unwrap();
    h.stop().await.unwrap();
}

#[tokio::test]
async fn interop_with_the_real_accounts_service() {
    let Some(rhypedb_bin) = rhypedb_bin::find() else {
        eprintln!(
            "SKIPPING interop_with_the_real_accounts_service: no rhypedb-server binary found \
             (set RHYPEDB_SERVER_BIN, or build ~/dev/rhypedb in release or debug mode)"
        );
        return;
    };
    let Some(cloud_bin) = pimble_cloud_bin::find() else {
        eprintln!(
            "SKIPPING interop_with_the_real_accounts_service: no pimble-cloud binary found \
             (set PIMBLE_CLOUD_BIN, or `cargo build -p pimble-cloud --release`)"
        );
        return;
    };

    let rhypedb = RhypeDb::start(&rhypedb_bin).await;

    // H, the hosted Pimble server: real, in-process, JWT-verified against
    // pimble-cloud's own dev-mode JWKS (its issuer is fixed by pimble-cloud
    // to `{public_url}/api/v1`).
    let h_dir = tempfile::tempdir().unwrap();
    let h_token = "h-service-token".to_string();

    // pimble-cloud computes `rpc_url` (`mint_token`) and its verification
    // link from `PIMBLE_CLOUD_PUBLIC_URL` alone, on the assumption that in
    // production jkbase's edge proxies that one public origin's `/rpc` to
    // the hosted Pimble server and everything else to this service (see the
    // crate's README, "Layout on jkbase"). Locally there is no such edge, so
    // the test stands up the minimal version of it (`EdgeProxy`) in front of
    // one public port. Without it, `rpc_url` would point at pimble-cloud's
    // own HTTP port, which serves no such route at all.
    let proxy = EdgeProxy::bind();
    let public_url = format!("http://127.0.0.1:{}", proxy.port);
    let issuer = format!("{public_url}/api/v1");
    let jwks_url = format!("{issuer}/.well-known/jwks.json");

    let mut h = PimbleServer::with_config(ServerConfig {
        auth_token: Some(h_token.clone()),
        jwks_url: Some(jwks_url.parse().unwrap()),
        jwt_issuer: Some(issuer),
        ..ServerConfig::in_dir(h_dir.path())
    });
    h.start().await.expect("H starts");
    let h_url = format!("http://{}", h.addr());
    let h_admin = PimbleClient::connect_with_auth(&h_url, &AuthMethod::Bearer { token: h_token.clone() }).await.expect("admin client connects to H");

    let cloud_stores_dir = tempfile::tempdir().unwrap();
    let cloud_log_path = h_dir.path().join("cloud.log");
    let cloud = Cloud::start(&cloud_bin, &cloud_log_path, |command| {
        command
            .env("RHYPEDB_ADDR", format!("127.0.0.1:{}", rhypedb.tcp_port))
            .env("PIMBLE_SERVER_URL", &h_url)
            .env("PIMBLE_SERVER_TOKEN", &h_token)
            .env("PIMBLE_STORES_DIR", cloud_stores_dir.path())
            // 32 bytes hex (README): two v4 UUIDs' 16-byte simple forms concatenated.
            .env("PIMBLE_CLOUD_DEV_SIGNING_SEED", format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()))
            .env("PIMBLE_CLOUD_PUBLIC_URL", &public_url);
    })
    .await;
    proxy.serve(cloud.port, h.addr().port());
    let cloud_url = public_url;

    // A real signup, with real pimble-crypto output.
    let email = format!("interop-{}@example.com", Uuid::new_v4());
    let password = "correct horse battery staple";
    let kdf = cheap_kdf_params();
    let password_keys = derive_password_keys(password, &kdf).unwrap();
    let auth_key = pimble_crypto::encode_auth_key(&password_keys.auth_key);
    let account_keys = AccountKeys::generate();
    let public_keys = account_keys.public_keys();
    let account_key_blob = wrap_account_keys(&account_keys, &password_keys.kek).unwrap();
    let recovery_kdf = cheap_kdf_params();
    let recovery_code = pimble_crypto::generate_recovery_code();
    let recovery_kek = pimble_crypto::derive_recovery_kek(&recovery_code, &recovery_kdf).unwrap();
    let recovery_key_blob = wrap_account_keys(&account_keys, &recovery_kek).unwrap();

    let http = reqwest::Client::new();
    let signup_resp = http
        .post(format!("{cloud_url}/api/v1/signup"))
        .json(&json!({
            "email": email,
            "auth_key": auth_key,
            "kdf": kdf,
            "public_keys": public_keys,
            "account_key_blob": account_key_blob,
            "recovery_salt": recovery_kdf.salt,
            "recovery_key_blob": recovery_key_blob,
        }))
        .send()
        .await
        .expect("signup request sends");
    assert_eq!(signup_resp.status(), 202, "signup must accept a well-formed real body");

    // Before the link is followed, `cloudSignIn` is refused with the code a
    // sign-in page reads to offer the link again (the password matched).
    let (mut a, client_a, a_dir) = start_local_server().await;
    let unverified = client_a.cloud_sign_in(&cloud_url, &email, password).await.expect_err("an unverified address cannot sign in");
    assert!(unverified.is_email_unverified(), "an unverified address is told apart by its code, got {unverified:?}");

    let verify_url = wait_for_verify_url(&cloud_log_path, Duration::from_secs(5))
        .await
        .expect("the verification link must appear in pimble-cloud's log (LogMailer, RUST_LOG=pimble_cloud=info)");
    let no_redirect = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let verify_resp = no_redirect.get(format!("{cloud_url}{verify_url}")).send().await.expect("verify link is reachable");
    assert_eq!(verify_resp.status(), 303);
    let location = verify_resp.headers().get("location").unwrap().to_str().unwrap().to_string();
    assert!(location.contains("verified=1"), "verification must succeed, got redirect to {location}");

    // The desktop side: real `cloudSignIn`/`cloudHostStore` against the real service.
    client_a.cloud_sign_in(&cloud_url, &email, password).await.expect("cloudSignIn against the real service succeeds");
    let status = client_a.cloud_status().await.unwrap();
    assert!(status.signed_in);
    assert_eq!(status.email.as_deref(), Some(email.as_str()));

    let (store_id, root_id) = client_a.create_store(a_dir.path().join("a.pimble"), "Interop Notes").await.unwrap();
    let doc_id = client_a.create_node(store_id, Some(root_id), "document", "Doc").await.unwrap();
    let marker = "REAL-SERVICE-PLAINTEXT-MARKER-4471";
    seed_content(&client_a, store_id, doc_id, "seed", marker).await;

    let hosted_id = client_a.cloud_host_store(store_id).await.expect("cloudHostStore against the real service succeeds");
    assert_eq!(hosted_id, store_id);

    let doc_key = VaultDocId::Node(doc_id);
    let seeded = wait_until(Duration::from_secs(10), || async {
        h_admin.vault_fetch(store_id, doc_key.clone(), 0).await.map(|f| f.head > 0).unwrap_or(false)
    })
    .await;
    assert!(seeded, "hosting must upload the store's existing content (see {:?} for pimble-cloud's log)", cloud_log_path);
    assert!(
        !contains_bytes_recursive(cloud_stores_dir.path(), marker.as_bytes()),
        "the plaintext must never reach the real hosted server's disk"
    );

    // A second device (same account) receives the content and can edit back.
    let (mut b, client_b, _b_dir) = start_local_server().await;
    client_b.cloud_sign_in(&cloud_url, &email, password).await.expect("a second device signs in to the same account");
    let store_on_b = client_b.cloud_add_hosted_store(store_id).await.expect("cloudAddHostedStore against the real service succeeds");
    assert_eq!(store_on_b.id, store_id);

    let (_, b_children) = wait_children_nonempty(&client_b, store_id, store_on_b.root_node_id).await;
    assert_eq!(b_children.len(), 1);
    let b_doc_id = b_children[0].id;
    let pulled = wait_until(Duration::from_secs(10), || async { node_text(&client_b, store_id, b_doc_id).await.contains(marker) }).await;
    assert!(pulled, "the second device must receive the first device's content");

    seed_content(&client_b, store_id, b_doc_id, "b-editor", "edited from the second device").await;
    let reached_a = wait_until(Duration::from_secs(10), || async {
        node_text(&client_a, store_id, doc_id).await.contains("edited from the second device")
    })
    .await;
    assert!(reached_a, "an edit on the second device must reach the first through the real hosted vault");

    a.stop().await.unwrap();
    b.stop().await.unwrap();
    h.stop().await.unwrap();
}
