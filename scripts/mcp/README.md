# Driving pimble-mcp by hand

`drive.py` is a minimal MCP client over stdio: it starts `pimble-mcp`, initializes, lists
the tools and calls each step of a JSON list of `[tool, {args}]` pairs, printing every
answer. Any stdout line that is not a protocol message fails the run (stdout carries the
protocol only, docs/MCP_CONTRACT.md). Two pseudo-steps pace a walk-through against the
app: `["_wait_file", {"path": ...}]` waits until the file exists, `["_sleep", {"s": n}]`.

Always on a store **copy**, its own config and data directories, and its own port, so
neither Joe's server nor his stores are touched (the same rule as `scripts/perf/`):

```bash
export M=/tmp/pimble-mcp-walk
mkdir -p $M/env/config/pimble $M/env/data/pimble
cp -r ~/dev/scrivener_convert/family-management.pimble $M/env/family.pimble
ln -sfn ~/.local/share/pimble/models $M/env/data/pimble/models
printf '{"open_stores":["%s/env/family.pimble"]}\n' $M > $M/env/config/pimble/state.json
cargo build -p pimble-mcp -p pimble-app --release
PIMBLE_APP_ADDR=127.0.0.1:7474 XDG_CONFIG_HOME=$M/env/config XDG_DATA_HOME=$M/env/data \
  python3 scripts/mcp/drive.py target/release/pimble-mcp scripts/mcp/tools.json
```

Since agents (docs/AGENTS_CONTRACT.md) `pimble-mcp` needs `PIMBLE_AGENT_KEY`. With a key
it is a bridge to the server's `/mcp` (docs/MCP_CONTRACT.md, "One MCP for every agent"),
which only a server the app or `pimble-mcp` runs serves (a `pimble-cli server` answers
404, and the bridge says so). So start the scratch app first with the same environment
(`PIMBLE_APP_ADDR=127.0.0.1:7474 ... target/release/pimble`), make a scratch agent with
`PIMBLE_SERVER=ws://127.0.0.1:7474 pimble-cli create-agent "Walk Agent" <store id>=editor`,
and pass its key in the environment. `PIMBLE_SERVER` set for `pimble-mcp` itself skips the
bridge and serves the tools from the process, against that server (`pimble-cli server`
included), as before.

Over HTTP without the bridge, with the scratch app running:

```bash
claude mcp add --transport http --scope user pimble-walk http://127.0.0.1:7474/mcp \
  --header "Authorization: Bearer <the agent's key>"
```

or by hand, `curl -s http://127.0.0.1:7474/mcp -H "Authorization: Bearer <key>" -H
'content-type: application/json' -H 'accept: application/json, text/event-stream' -d
'{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"curl","version":"1"}}}'`.
The edge answers 401 without an agent's key, 403 with any `Origin`, 421 for a `Host`
that is not loopback. Images a
tool answers (`render_canvas`) are saved beside the steps file as `<steps>.image-<n>.png`.

`tools.json` walks every tool on the family store copy (stderr lands in
`tools.json.stderr`). The handoff walk-through (2026-10-01, passed): start `pimble-mcp`
with a `_wait_file` step so it owns the server, start the app with the same environment
(it logs "Connected to existing server"), type in a note while `pimble-mcp` edits the same
paragraph, let `pimble-mcp` exit (the app logs "Started embedded server" within a second,
nothing lost), then run `pimble-mcp` again (it joins the app's server and reads what was
typed there).
