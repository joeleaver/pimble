//! Which Pimble each device runs (docs/FORMAT_GATE_CONTRACT.md section 7):
//! every `/token` records what its `X-Pimble-Format` said, per device (a
//! session), for the operator; nothing is refused for it, and a device not
//! seen for 30 days is forgotten.

use super::*;

async fn token_saying(stack: &Stack, session: &str, format: Option<&str>) -> u16 {
    let mut request = stack.http.post(format!("{}/token", stack.base_url)).bearer_auth(session).json(&json!({}));
    if let Some(format) = format {
        request = request.header("X-Pimble-Format", format);
    }
    request.send().await.unwrap().status().as_u16()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_request_records_the_pimble_its_device_runs() {
    let stack = skip_without_rhypedb!();
    let (body, _) = signup_verify_login(&stack, "versions@example.com", "a password for versions").await;
    let user = body["user"]["id"].as_str().unwrap().to_string();
    let first = body["session"].as_str().unwrap().to_string();
    let (second_login, _) = login(&stack, "versions@example.com", "a password for versions").await;
    let second = second_login["session"].as_str().unwrap().to_string();

    // A build from before the gate says nothing, and is served all the same.
    assert_eq!(token_saying(&stack, &first, None).await, 200);
    assert_eq!(token_saying(&stack, &second, Some("reads=2; writes=1; app=0.38.0")).await, 200);
    let mine = |rows: Vec<pimble_cloud::db::DeviceVersionRow>| rows.into_iter().filter(|r| r.user_uuid == user).collect::<Vec<_>>();
    let rows = mine(stack.app_state.db.device_versions().await.unwrap());
    assert_eq!(rows.len(), 2, "one row per device: {rows:?}");
    let said: std::collections::BTreeSet<_> = rows.iter().map(|r| (r.app.clone(), r.reads, r.writes)).collect();
    assert!(said.contains(&(String::new(), 1, 1)), "{rows:?}");
    assert!(said.contains(&("0.38.0".to_string(), 2, 1)), "{rows:?}");

    // The device updated: its one row says so.
    assert_eq!(token_saying(&stack, &first, Some("reads=3; writes=2; app=0.40.0")).await, 200);
    let rows = mine(stack.app_state.db.device_versions().await.unwrap());
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!((rows[0].app.as_str(), rows[0].reads, rows[0].writes), ("0.40.0", 3, 2), "the most recently seen first: {rows:?}");

    // Not seen for 30 days: forgotten.
    let later = chrono::Utc::now().timestamp_millis() + 1;
    assert!(stack.app_state.db.forget_device_versions_before(later).await.unwrap() >= 2);
    assert!(mine(stack.app_state.db.device_versions().await.unwrap()).is_empty());
}
