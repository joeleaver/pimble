//! `/mcp` against a real server (docs/MCP_CONTRACT.md, "One MCP for every
//! agent", item 9): the edge refuses anything that is not an agent's request
//! on loopback, an agent's tool calls reach what its grants reach, agents never
//! share an API, and a removed agent's sessions end.

use std::time::{Duration, Instant};

use pimble_client::PimbleClient;
use pimble_core::{NodeId, StoreId};
use pimble_rpc::{AgentGrant, AgentRole};
use pimble_server::{PimbleServer, ServerConfig};
use rmcp::model::{CallToolRequestParams, ClientConfig, ProtocolVersion};
use rmcp::service::RunningService;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::{RoleClient, ServiceExt};
use tempfile::TempDir;

use super::*;

struct Fixture {
    _dir: TempDir,
    server: PimbleServer,
    hosts: Arc<Hosts>,
    service: PimbleClient,
    store: StoreId,
    project: NodeId,
    journal: NodeId,
}

async fn fixture() -> Fixture {
    let dir = TempDir::new().unwrap();
    let hosts = Arc::new(Hosts::default());
    let mut server = PimbleServer::with_config(ServerConfig { mcp: Some(endpoint_over(hosts.clone())), ..ServerConfig::in_dir(dir.path()) });
    server.start().await.expect("server starts");
    let service = PimbleClient::connect(format!("http://{}", server.addr())).await.expect("service connects");
    let (store, root) = service.create_store(dir.path().join("work.pimble"), "Work").await.expect("store");
    let project = service.create_node(store, Some(root), "document", "Project").await.unwrap();
    let journal = service.create_node(store, Some(root), "document", "Journal").await.unwrap();
    Fixture { _dir: dir, server, hosts, service, store, project, journal }
}

impl Fixture {
    /// A new agent with `role` on `node`: its id and key.
    async fn agent(&self, name: &str, node: NodeId, role: AgentRole) -> (Uuid, String) {
        let created = self.service.create_agent(name, vec![AgentGrant { store: self.store, node: Some(node), role }]).await.expect("an agent is made");
        (created.agent.id.parse().expect("an agent id is a uuid"), created.key)
    }

    fn url(&self) -> String {
        format!("http://{}{}", self.server.addr(), pimble_server::mcp_http::PATH)
    }
}

/// An MCP client of `url` presenting `key`. `legacy` speaks the protocol
/// before 2026-07-28, which holds a session; otherwise every call stands alone.
async fn client(url: &str, key: &str, legacy: bool) -> Result<RunningService<RoleClient, ClientConfig>, String> {
    let transport = StreamableHttpClientTransport::from_config(StreamableHttpClientTransportConfig::with_uri(url.to_string()).auth_header(key.to_string()));
    let mut info = ClientConfig::default();
    if legacy {
        info.protocol_version = ProtocolVersion::V_2025_11_25;
    }
    info.serve(transport).await.map_err(|e| e.to_string())
}

/// `tool` called with `args`: its answer's text, or why the call failed.
async fn call(client: &RunningService<RoleClient, ClientConfig>, tool: &'static str, args: serde_json::Value) -> Result<String, String> {
    let serde_json::Value::Object(args) = args else { panic!("arguments are an object") };
    let result = client.call_tool(CallToolRequestParams::new(tool).with_arguments(args)).await.map_err(|e| e.to_string())?;
    let text = serde_json::to_string(&result.content).unwrap();
    if result.is_error == Some(true) {
        Err(text)
    } else {
        Ok(text)
    }
}

/// A raw `initialize` POST to `url` with `headers`, as anything on this
/// computer might send one: the status and body it gets.
async fn post(url: &str, headers: &[(&str, &str)]) -> (reqwest::StatusCode, reqwest::header::HeaderMap, String) {
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"probe","version":"1"}}}"#;
    let mut request = reqwest::Client::new()
        .post(url)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(body);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = request.send().await.expect("the server answers");
    let (status, headers) = (response.status(), response.headers().clone());
    (status, headers, response.text().await.unwrap_or_default())
}

#[tokio::test]
async fn the_edge_admits_only_an_agent_on_loopback() {
    let f = fixture().await;
    let (_, key) = f.agent("Claude", f.project, AgentRole::Editor).await;
    let url = f.url();
    let bearer = format!("Bearer {key}");

    // The agent itself, by its key.
    let (status, _, _) = post(&url, &[("authorization", &bearer)]).await;
    assert!(status.is_success(), "an agent's initialize is served: {status}");

    // No credential: on the app's own server that is the person (`Service`),
    // never an agent; MCP needs an agent's key.
    let (status, headers, body) = post(&url, &[]).await;
    assert_eq!(status, 401);
    assert!(headers.contains_key("www-authenticate"), "a 401 carries the challenge MCP clients read");
    assert!(body.contains("agent"), "{body}");

    // A key that names no agent.
    let wrong = format!("Bearer pmbl_agent_{}_notasecret", Uuid::new_v4());
    let (status, headers, _) = post(&url, &[("authorization", &wrong)]).await;
    assert_eq!(status, 401);
    assert!(headers.contains_key("www-authenticate"));

    // A browser, even with the key.
    let (status, _, _) = post(&url, &[("authorization", &bearer), ("origin", "https://evil.example")]).await;
    assert_eq!(status, 403, "any Origin is refused");

    // A name that is not loopback (DNS rebinding), even with the key.
    let (status, _, _) = post(&url, &[("authorization", &bearer), ("host", "evil.example")]).await;
    assert_eq!(status, 421);
    let port = f.server.addr().port();
    let local = format!("localhost:{port}");
    let (status, _, _) = post(&url, &[("authorization", &bearer), ("host", &local)]).await;
    assert!(status.is_success(), "localhost is loopback: {status}");

    // A key in the URL is refused: it would end up in logs.
    let key = bearer.trim_start_matches("Bearer ");
    let (status, _, _) = post(&format!("{url}?access_token={key}"), &[]).await;
    assert_eq!(status, 401, "a key in the query is not taken");
    let (status, _, _) = post(&format!("{url}?access_token={key}"), &[("authorization", "Basic eDp5")]).await;
    assert_eq!(status, 401, "nor beside another kind of Authorization");
}

#[tokio::test]
async fn a_server_that_is_not_the_apps_own_serves_no_mcp() {
    // With a token (a hosted or shared server).
    let dir = TempDir::new().unwrap();
    let hosts = Arc::new(Hosts::default());
    let config = ServerConfig { auth_token: Some("secret".into()), mcp: Some(endpoint_over(hosts)), ..ServerConfig::in_dir(dir.path()) };
    let mut server = PimbleServer::with_config(config);
    server.start().await.expect("server starts");
    let (status, _, _) = post(&format!("http://{}/mcp", server.addr()), &[("authorization", "Bearer secret")]).await;
    assert_eq!(status, 404, "a tokened server has no /mcp");
    server.stop().await.unwrap();

    // Without an endpoint (a server whose process holds no tools).
    let dir = TempDir::new().unwrap();
    let mut server = PimbleServer::with_config(ServerConfig::in_dir(dir.path()));
    server.start().await.expect("server starts");
    let service = PimbleClient::connect(format!("http://{}", server.addr())).await.unwrap();
    let (store, root) = service.create_store(dir.path().join("w.pimble"), "W").await.unwrap();
    let created = service.create_agent("Claude", vec![AgentGrant { store, node: Some(root), role: AgentRole::Reader }]).await.unwrap();
    let bearer = format!("Bearer {}", created.key);
    let (status, _, _) = post(&format!("http://{}/mcp", server.addr()), &[("authorization", &bearer)]).await;
    assert_eq!(status, 404);
    server.stop().await.unwrap();
}

#[tokio::test]
async fn an_agents_tools_reach_its_grants_over_http() {
    let f = fixture().await;
    let (_, key) = f.agent("Claude", f.project, AgentRole::Editor).await;
    for legacy in [true, false] {
        let mcp = client(&f.url(), &key, legacy).await.expect("the agent connects");
        let stores = call(&mcp, "list_stores", serde_json::json!({})).await.expect("list_stores answers");
        assert!(stores.contains("Work"), "{stores}");
        let project = f.project.to_string();
        let markdown = format!("written over http, legacy {legacy}");
        call(&mcp, "append", serde_json::json!({ "node": project, "markdown": markdown })).await.expect("the project is the agent's to edit");
        let read = call(&mcp, "get_node", serde_json::json!({ "node": project })).await.expect("get_node answers");
        assert!(read.contains(&markdown), "{read}");
        let journal = call(&mcp, "get_node", serde_json::json!({ "node": f.journal.to_string() })).await;
        assert!(journal.is_err(), "the journal was never granted: {journal:?}");
        mcp.cancel().await.ok();
    }
    // The person sees the agent's edit, attributed to nobody else.
    let node = f.service.get_node(f.store, f.project).await.unwrap();
    let text = pimble_crdt::NodeDoc::load(&node.content).unwrap().textblock_texts().join("\n");
    assert!(text.contains("written over http, legacy false"), "{text}");
}

#[tokio::test]
async fn agents_never_share_an_api_and_sessions_of_one_do() {
    let f = fixture().await;
    let (editor, editor_key) = f.agent("Claude", f.project, AgentRole::Editor).await;
    let (reader, reader_key) = f.agent("Cursor", f.journal, AgentRole::Reader).await;
    let first = client(&f.url(), &editor_key, true).await.unwrap();
    let second = client(&f.url(), &editor_key, true).await.unwrap();
    let other = client(&f.url(), &reader_key, true).await.unwrap();
    call(&first, "get_node", serde_json::json!({ "node": f.project.to_string() })).await.unwrap();
    call(&second, "get_node", serde_json::json!({ "node": f.project.to_string() })).await.unwrap();
    call(&other, "get_node", serde_json::json!({ "node": f.journal.to_string() })).await.unwrap();

    let mut held = f.hosts.agent_ids();
    held.sort();
    let mut expected = vec![editor, reader];
    expected.sort();
    assert_eq!(held, expected, "one host per agent, however many sessions");
    let (a, b) = (f.hosts.api_of(editor).unwrap(), f.hosts.api_of(reader).unwrap());
    assert!(!std::sync::Weak::ptr_eq(&a, &b), "two agents never read through one API");

    // The reader's API never held what only the editor reached.
    let refused = call(&other, "get_node", serde_json::json!({ "node": f.project.to_string() })).await;
    assert!(refused.is_err(), "{refused:?}");
    for c in [first, second, other] {
        c.cancel().await.ok();
    }
}

#[tokio::test]
async fn removing_an_agent_ends_its_sessions_and_drops_its_documents() {
    let f = fixture().await;
    let (id, key) = f.agent("Claude", f.project, AgentRole::Editor).await;
    let mcp = client(&f.url(), &key, true).await.unwrap();
    call(&mcp, "get_node", serde_json::json!({ "node": f.project.to_string() })).await.unwrap();
    let api = f.hosts.api_of(id).expect("the agent is held");

    f.service.remove_agent(&id.to_string()).await.unwrap();
    let after = call(&mcp, "get_node", serde_json::json!({ "node": f.project.to_string() })).await;
    assert!(after.is_err(), "a removed agent's next call is refused: {after:?}");
    wait_until(|| f.hosts.agent_ids().is_empty()).await;
    wait_until(|| api.upgrade().is_none()).await;
    mcp.cancel().await.ok();
}

#[tokio::test]
async fn an_idle_agent_is_dropped_after_its_last_session() {
    let f = fixture().await;
    let (id, key) = f.agent("Claude", f.project, AgentRole::Editor).await;
    let mcp = client(&f.url(), &key, true).await.unwrap();
    call(&mcp, "get_node", serde_json::json!({ "node": f.project.to_string() })).await.unwrap();

    // With a session open it stays, however long.
    f.hosts.sweep(Instant::now(), Duration::ZERO);
    f.hosts.sweep(Instant::now(), Duration::ZERO);
    assert_eq!(f.hosts.agent_ids(), vec![id]);

    mcp.cancel().await.ok();
    let sessions = f.hosts.agents.lock().unwrap().get(&id).unwrap().sessions.clone();
    wait_until(|| sessions.load(Ordering::SeqCst) == 0).await;
    let start = Instant::now();
    f.hosts.sweep(start, Duration::from_secs(600));
    assert_eq!(f.hosts.agent_ids(), vec![id], "kept until the idle time has passed");
    f.hosts.sweep(start + Duration::from_secs(601), Duration::from_secs(600));
    assert!(f.hosts.agent_ids().is_empty(), "dropped once it has");
}

#[tokio::test]
async fn one_agent_holds_at_most_its_sessions() {
    let f = fixture().await;
    let (_, key) = f.agent("Claude", f.project, AgentRole::Reader).await;
    let mut open = Vec::new();
    for _ in 0..SESSIONS_PER_AGENT {
        open.push(client(&f.url(), &key, true).await.expect("a session within the limit"));
    }
    assert!(client(&f.url(), &key, true).await.is_err(), "one more is refused");
    open.pop().unwrap().cancel().await.ok();
    let mut admitted = None;
    for _ in 0..50 {
        if let Ok(c) = client(&f.url(), &key, true).await {
            admitted = Some(c);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(admitted.is_some(), "a closed session makes room");
}

#[tokio::test]
async fn a_stopping_server_ends_every_agents_sessions() {
    let mut f = fixture().await;
    let (id, key) = f.agent("Claude", f.project, AgentRole::Editor).await;
    let mcp = client(&f.url(), &key, true).await.unwrap();
    call(&mcp, "get_node", serde_json::json!({ "node": f.project.to_string() })).await.unwrap();
    let api = f.hosts.api_of(id).expect("the agent is held");
    // A process that hands its server over serves no one, and holds nothing.
    f.server.stop().await.unwrap();
    assert!(f.hosts.agent_ids().is_empty());
    wait_until(|| api.upgrade().is_none()).await;
    mcp.cancel().await.ok();
}

#[tokio::test]
async fn a_server_handing_over_ends_every_agents_sessions() {
    let f = fixture().await;
    let (id, key) = f.agent("Claude", f.project, AgentRole::Editor).await;
    let mcp = client(&f.url(), &key, true).await.unwrap();
    call(&mcp, "get_node", serde_json::json!({ "node": f.project.to_string() })).await.unwrap();
    let api = f.hosts.api_of(id).expect("the agent is held");
    // A newer Pimble asks for the port, as the app does at start; the
    // server stops through `handOver`, never `stop`. (This marks the test
    // process as handed over, which nothing else here reads.)
    f.service.hand_over().await.expect("the server hands over");
    wait_until(|| f.hosts.agent_ids().is_empty()).await;
    wait_until(|| api.upgrade().is_none()).await;
    mcp.cancel().await.ok();
}

#[tokio::test]
async fn a_removed_agent_is_dropped_without_waiting_for_a_sweep() {
    let f = fixture().await;
    let (id, key) = f.agent("Claude", f.project, AgentRole::Editor).await;
    let mcp = client(&f.url(), &key, true).await.unwrap();
    call(&mcp, "get_node", serde_json::json!({ "node": f.project.to_string() })).await.unwrap();
    let api = f.hosts.api_of(id).expect("the agent is held");

    // No sweep runs here (the reaper's first is a minute away): removing the
    // agent is what ends its sessions and drops its documents.
    f.service.remove_agent(&id.to_string()).await.unwrap();
    wait_until(|| f.hosts.agent_ids().is_empty()).await;
    wait_until(|| api.upgrade().is_none()).await;
    mcp.cancel().await.ok();
}

#[tokio::test]
async fn the_link_to_the_server_ignores_the_host_a_request_names() {
    let f = fixture().await;
    let (_, key) = f.agent("Claude", f.project, AgentRole::Editor).await;
    // Something else listening on this computer, on another port.
    let decoy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let decoy_host = decoy.local_addr().unwrap().to_string();
    let reached = Arc::new(AtomicUsize::new(0));
    let counter = reached.clone();
    tokio::spawn(async move {
        while let Ok((_stream, _)) = decoy.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
        }
    });

    // The agent's first request names the decoy's port in `Host` (loopback,
    // so the edge lets it through)...
    let bearer = format!("Bearer {key}");
    let (status, _, body) = post(&f.url(), &[("authorization", &bearer), ("host", &decoy_host)]).await;
    assert!(status.is_success(), "a loopback Host is admitted: {status} {body}");
    // ...and every later call of that agent still reaches this server.
    let mcp = client(&f.url(), &key, true).await.unwrap();
    let answer = call(&mcp, "get_node", serde_json::json!({ "node": f.project.to_string() })).await;
    assert!(answer.is_ok(), "the agent's calls reach its server: {answer:?}");
    assert_eq!(reached.load(Ordering::SeqCst), 0, "nothing connected to the port the Host header named");
    mcp.cancel().await.ok();
}

#[test]
fn sessions_opening_at_once_never_pass_the_cap() {
    // Many sessions of one agent opening together, with one place left:
    // exactly one gets it, every round.
    const AT_ONCE: usize = 8;
    for round in 0..2000 {
        let count = Arc::new(AtomicUsize::new(SESSIONS_PER_AGENT - 1));
        let barrier = Arc::new(std::sync::Barrier::new(AT_ONCE));
        let threads: Vec<_> = (0..AT_ONCE)
            .map(|_| {
                let (count, barrier) = (count.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    Lease::admit(&count)
                })
            })
            .collect();
        let leases: Vec<_> = threads.into_iter().filter_map(|t| t.join().unwrap()).collect();
        assert_eq!(leases.len(), 1, "round {round}: {} sessions took the last place", leases.len());
        assert_eq!(count.load(Ordering::SeqCst), SESSIONS_PER_AGENT);
        drop(leases);
        assert_eq!(count.load(Ordering::SeqCst), SESSIONS_PER_AGENT - 1);
    }
}

async fn wait_until(mut done: impl FnMut() -> bool) {
    for _ in 0..100 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the condition never came true");
}
