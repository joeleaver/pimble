# Key files

Where things are (moved from `CLAUDE.md` 2026-12-17).


- `docs/RESTART_PLAN.md` - vision, diagnosis, decisions, ordered plan
- `docs/ARCHITECTURE.md` - the architecture, including mounts
- `crates/pimble-core/src/node.rs` - Node, NodeId, NodeLink, MountRef
- `docs/NODE_DOCUMENT_CONTRACT.md` - node documents and sharing on them
- `crates/pimble-crdt/src/node_doc.rs`, `tree.rs` - NodeDoc (one node's document) and Tree
- `crates/pimble-server/src/share/`, `vault_link/` - the owner's side of a share; the encrypted link (`mod.rs` its loop, `connection.rs`, `reconcile.rs` the catch-up at connect, `outbound.rs`, `inbound.rs`, `progress.rs` what the remote is known to hold, `reports.rs`, `out_of_step.rs`, `share_session.rs`), keys, grants
- `crates/pimble-server/tests/common/mod.rs` - the sharing test harness (`share/`, `share_upkeep.rs`): stub accounts service, hosted server, cuttable relay, fixture
- `docs/RELAY_CONTRACT.md`, `crates/pimble-server/src/relay_face.rs`, `relay_tunnel.rs`, `crates/pimble-cloud/src/relay.rs` - sharing from an unhosted store
- `scripts/local-stack/` - the whole stack on one machine, and the sharing walk-through
- `docs/MCP_CONTRACT.md`, `crates/pimble-mcp/`, `scripts/mcp/` - the MCP server, its tools, and driving it over stdio; `crates/pimble-server/src/mcp_http.rs` - who reaches `/mcp` (loopback `Host`, no `Origin`, an agent's key)
- `crates/pimble-crdt/src/markdown.rs` - Markdown in and out of a node's content, and the edits that touch only the blocks they name
- `crates/pimble-server/src/local.rs` - how every local client finds, joins or starts the server; the open-store list
- `scripts/perf/` - profiling the desktop app: an isolated app on a store copy, a driver for rinch's debug port, per-thread CPU, and a patch that logs every DOM write
- `crates/pimble-store/src/local.rs` - LocalStore
- `crates/pimble-rpc/src/methods.rs` - RPC API trait
- `crates/pimble-server/src/handler.rs`, `handler/` - `RpcHandler`; `handler/api.rs` is the RPC trait, each method handing its request to the module under `handler/` that answers it
- `crates/pimble-app/src/app/` - the UI tree: `mod.rs` (`build_view`), `explorer.rs`, `tree_row.rs`, `explorer_menu.rs` (the tree, rename, drag-and-drop, the row menu), `shell.rs` (the page and status bar), `search.rs`, and the dialogs (`store_modals.rs`, `share_modal.rs`, `hosting.rs`, `account.rs`, ...)
- `crates/pimble-app/src/editor.rs` - the editor of each pane + collaboration wiring
- `docs/SPLIT_VIEW_CONTRACT.md`, `crates/pimble-app/src/panes.rs`, `pane_view/` - the split view: the tiling model, and the pane and divider slots
- `crates/pimble-app/src/protocol/` - `BackendCommand` (`commands.rs`), `BackendEvent` (`events.rs`), `Asked`/`CloudOp` (`asked.rs`); `commands/` - the adapter onto `pimble_api::Pimble`, shared by desktop and web; `doc_session.rs` - the one plumbing for views of a document
- `crates/pimble-app/src/backend.rs` - desktop background thread, the API over RPC, and `Local` (the connection: join or start the embedded server, reconnect), `backend/line.rs` the command line itself (`native` only); `commands/importing.rs` - File > Import, run beside the line on both platforms
- `crates/pimble-server/src/auth.rs`, `jwt.rs`, `principal.rs` - HTTP-edge auth, JWT verification, `Principal` and `authorize`
- `crates/pimble-cloud/src/routes/` - the accounts API; `schema.rhype` - its RhypeDB schema
- `web/src/worker_mode/` - the browser's side of its own server: the hub (`web/hub.js`), the backend over the `MessagePort`, sign-in and the account page; `crates/pimble-worker` - the server's worker entry
- `jkbase.toml`, `docs/DEPLOY.md` - deployment
- `crates/pimble-app/src/events/` - `BackendEvent` -> UI state: `mod.rs` dispatches, a module per concern (`connection`, `stores`, `nodes`, `sync`, `cloud`, `view`, `links`)
- `docs/IMAGE_MARKUP_CONTRACT.md`, `crates/pimble-board/`, `crates/pimble-app/src/boards.rs`, `boards/`, `text_boards.rs` - boards: image nodes, whiteboards, markup on pictures in text
- `docs/THEMES_CONTRACT.md`, `crates/pimble-themes/`, `crates/pimble-app/src/themes/`, `styles/document_theme.css` - document themes: tokens, resolution, drawing per pane, the picker
- `crates/pimble-app/src/appearance.rs` - tree icon and colour choices, name lookup, dark-theme legibility
- `docs/PROPERTIES_CONTRACT.md`, `crates/pimble-app/src/properties/` - the Properties panel: the focused pane's node's tags, fields and place (View > Properties, Alt+Enter); `mod.rs` draws the panel, `tags.rs`, `fields.rs`, `place.rs` and `references.rs` its sections
