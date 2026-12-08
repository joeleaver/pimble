//! The stdio pipe against real servers (docs/MCP_CONTRACT.md, "One MCP for
//! every agent", items 5, 7 and 9): a client's tool calls pass through it,
//! it carries the client across a server handing over on the same address,
//! and a removed agent's calls are answered with the sentence that says so.

use std::sync::Mutex as StdMutex;

use pimble_client::PimbleClient;
use pimble_core::{NodeId, StoreId};
use pimble_rpc::{AgentGrant, AgentRole};
use pimble_server::{PimbleServer, ServerConfig};
use rmcp::model::{CallToolRequestParams, ClientConfig};
use rmcp::service::RunningService;
use rmcp::ServiceExt;
use tempfile::TempDir;

use super::*;

/// A server serving `/mcp` from `dir`, on `addr` (a port of its own for "0").
async fn start(dir: &std::path::Path, addr: std::net::SocketAddr) -> PimbleServer {
    let hosts = Arc::new(crate::http::Hosts::default());
    let mut server = PimbleServer::with_config(ServerConfig { addr, mcp: Some(crate::http::endpoint_over(hosts)), ..ServerConfig::in_dir(dir) });
    server.start().await.expect("server starts");
    server
}

struct Fixture {
    dir: TempDir,
    server: PimbleServer,
    service: PimbleClient,
    store_path: std::path::PathBuf,
    store: StoreId,
    project: NodeId,
    agent: String,
    key: String,
    /// The `/mcp` URL the pipe reaches next; none while no server runs (the
    /// pipe waits, as joining or starting one does).
    url: Arc<StdMutex<Option<String>>>,
}

async fn fixture() -> Fixture {
    let dir = TempDir::new().unwrap();
    let server = start(dir.path(), "127.0.0.1:0".parse().unwrap()).await;
    let service = PimbleClient::connect(format!("http://{}", server.addr())).await.expect("service connects");
    let store_path = dir.path().join("work.pimble");
    let (store, root) = service.create_store(&store_path, "Work").await.expect("store");
    let project = service.create_node(store, Some(root), "document", "Project").await.unwrap();
    let created = service.create_agent("Claude", vec![AgentGrant { store, node: Some(project), role: AgentRole::Editor }]).await.unwrap();
    let url = Arc::new(StdMutex::new(Some(format!("http://{}/mcp", server.addr()))));
    Fixture { dir, server, service, store_path, store, project, agent: created.agent.id, key: created.key, url }
}

impl Fixture {
    /// A client talking to a pipe as stdio would, the pipe reaching `self.url`.
    async fn client(&self) -> RunningService<RoleClient, ClientConfig> {
        let (client_end, pipe_end) = tokio::io::duplex(1 << 20);
        let (pipe_read, pipe_write) = tokio::io::split(pipe_end);
        let down = AsyncRwTransport::<RoleServer, _, _>::new_server(pipe_read, pipe_write);
        let url = self.url.clone();
        let reach = move || {
            let url = url.clone();
            async move {
                loop {
                    if let Some(url) = url.lock().unwrap().clone() {
                        return Ok(url);
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
        };
        tokio::spawn(pipe(down, self.key.clone(), reach));
        let (read, write) = tokio::io::split(client_end);
        ClientConfig::default().serve((read, write)).await.expect("the client starts through the pipe")
    }
}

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

#[tokio::test]
async fn a_tool_call_passes_through_the_pipe() {
    let f = fixture().await;
    let client = f.client().await;
    let stores = call(&client, "list_stores", serde_json::json!({})).await.expect("list_stores answers");
    assert!(stores.contains("Work"), "{stores}");
    call(&client, "append", serde_json::json!({ "node": f.project.to_string(), "markdown": "piped words" })).await.expect("append answers");
    let node = f.service.get_node(f.store, f.project).await.unwrap();
    assert!(pimble_crdt::NodeDoc::load(&node.content).unwrap().textblock_texts().join("\n").contains("piped words"));
    client.cancel().await.ok();
}

#[tokio::test]
async fn the_client_rides_a_hand_over_on_the_same_address() {
    let mut f = fixture().await;
    let client = f.client().await;
    call(&client, "get_node", serde_json::json!({ "node": f.project.to_string() })).await.expect("before the hand-over");

    // The server stops and the next one takes its address, as the app does
    // when it takes over from a `pimble-mcp` that started the server.
    let addr = f.server.addr();
    f.server.stop().await.unwrap();
    // A pipe joining the server finds whichever answers at the address.
    let next = start(f.dir.path(), addr).await;
    let service = PimbleClient::connect(format!("http://{addr}")).await.unwrap();
    service.open_store(f.store_path.to_str().unwrap()).await.expect("the next server opens the store");

    // A call in the moment between is told to try again; once the next server
    // answers, the same client works, never having started over itself.
    let mut answered = None;
    for _ in 0..60 {
        match call(&client, "get_node", serde_json::json!({ "node": f.project.to_string() })).await {
            Ok(text) => {
                answered = Some(text);
                break;
            }
            Err(e) => {
                assert!(e.contains("try it again") || e.contains("did not come back") || e.contains("could not"), "{e}");
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    }
    assert!(answered.is_some(), "the client works again after the hand-over");
    client.cancel().await.ok();
    drop(next);
}

#[tokio::test]
async fn a_call_in_the_gap_reaches_the_server_at_its_new_address() {
    let mut f = fixture().await;
    let client = Arc::new(f.client().await);
    call(&client, "get_node", serde_json::json!({ "node": f.project.to_string() })).await.expect("before the move");

    // The server goes; a call is made while none runs.
    *f.url.lock().unwrap() = None;
    f.server.stop().await.unwrap();
    let in_gap = {
        let (client, node) = (client.clone(), f.project.to_string());
        tokio::spawn(async move { call(&client, "get_node", serde_json::json!({ "node": node })).await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;

    // The next one comes up elsewhere.
    let next = start(f.dir.path(), "127.0.0.1:0".parse().unwrap()).await;
    let service = PimbleClient::connect(format!("http://{}", next.addr())).await.unwrap();
    service.open_store(f.store_path.to_str().unwrap()).await.unwrap();
    *f.url.lock().unwrap() = Some(format!("http://{}/mcp", next.addr()));

    // That call never reached a server, so it is sent to the next one, not refused.
    let answered = tokio::time::timeout(Duration::from_secs(20), in_gap).await.expect("the call is answered").unwrap();
    assert!(answered.is_ok(), "{answered:?}");
    call(&client, "get_node", serde_json::json!({ "node": f.project.to_string() })).await.expect("and later calls work");
}

#[tokio::test]
async fn a_removed_agent_is_told_so() {
    let f = fixture().await;
    let client = f.client().await;
    call(&client, "get_node", serde_json::json!({ "node": f.project.to_string() })).await.expect("before removal");
    f.service.remove_agent(&f.agent).await.unwrap();
    for _ in 0..2 {
        let refused = tokio::time::timeout(Duration::from_secs(20), call(&client, "get_node", serde_json::json!({ "node": f.project.to_string() })))
            .await
            .expect("a removed agent's call is answered, never left hanging");
        let e = refused.expect_err("a removed agent is refused");
        assert!(e.contains("removed"), "{e}");
    }
    client.cancel().await.ok();
}

#[tokio::test]
async fn a_server_that_serves_no_mcp_is_named_as_such() {
    // A `pimble-cli server` on the app's address: it serves stores, not MCP.
    let dir = TempDir::new().unwrap();
    let mut server = PimbleServer::with_config(ServerConfig::in_dir(dir.path()));
    server.start().await.unwrap();
    let service = PimbleClient::connect(format!("http://{}", server.addr())).await.unwrap();
    let (store, root) = service.create_store(dir.path().join("w.pimble"), "W").await.unwrap();
    let created = service.create_agent("Claude", vec![AgentGrant { store, node: Some(root), role: AgentRole::Reader }]).await.unwrap();

    let (client_end, pipe_end) = tokio::io::duplex(1 << 20);
    let (pipe_read, pipe_write) = tokio::io::split(pipe_end);
    let down = AsyncRwTransport::<RoleServer, _, _>::new_server(pipe_read, pipe_write);
    let url = format!("http://{}/mcp", server.addr());
    tokio::spawn(pipe(down, created.key, move || std::future::ready(Ok(url.clone()))));
    let (read, write) = tokio::io::split(client_end);
    let started = tokio::time::timeout(Duration::from_secs(20), ClientConfig::default().serve((read, write))).await.expect("the client hears why, never hangs");
    let e = started.expect_err("no MCP here");
    assert!(e.to_string().contains("serves no MCP"), "{e}");
    server.stop().await.unwrap();
}

/// A transport up that records the order its sends begin in, as rmcp's
/// queues them, and never answers.
struct Recording(Arc<StdMutex<Vec<RequestId>>>);

impl Transport<RoleClient> for Recording {
    type Error = std::io::Error;
    fn send(&mut self, item: ClientJsonRpcMessage) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        let log = self.0.clone();
        async move {
            if let ClientJsonRpcMessage::Request(r) = item {
                log.lock().unwrap().push(r.id);
            }
            std::future::pending::<()>().await;
            Ok(())
        }
    }
    fn receive(&mut self) -> impl Future<Output = Option<rmcp::model::ServerJsonRpcMessage>> + Send {
        std::future::pending()
    }
    async fn close(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn messages_go_up_in_the_order_the_client_sent_them() {
    let log = Arc::new(StdMutex::new(Vec::new()));
    let mut up = Recording(log.clone());
    let (sent, _sent_rx) = mpsc::unbounded_channel();
    let ids: Vec<RequestId> = (0..32).map(RequestId::Number).collect();
    for id in &ids {
        let ping = ClientJsonRpcMessage::request(ClientRequest::PingRequest(Default::default()), id.clone());
        send_up(&mut up, ping, &sent);
    }
    // Queued before send_up returned, so before any task could run: a send
    // left to a spawned task would leave this empty or out of order.
    assert_eq!(*log.lock().unwrap(), ids);
}
