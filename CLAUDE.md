# Pimble - Claude Context

Read `docs/NEXT_SESSION.md` first (where things stand, open decisions, how to verify), then
`docs/RESTART_PLAN.md` (vision, diagnosis, ordered plan).

## Project

An **offline-first personal information manager**: nodes in a tree inside a store (a
`.pimble` directory); every node is one yrs document, the only CRDT in a store, so devices
and people edit concurrently and merge. Rust backend, **rinch** UI (desktop and, built with
trunk, the browser: one code base), an embedded JSON-RPC server (jsonrpsee over WebSocket)
between UI and stores, mounts (any subtree of any store inside another), keyword and
semantic search, WASM plugins, Pimble Cloud (accounts, end-to-end encrypted hosting,
sharing, relay), an MCP server. Crates and current design: `docs/ARCHITECTURE.md`.

## Rules

- **rinch comes from GitHub `main`** (`joeleaver/rinch`), never a `path` dependency on
  `/home/joe/dev/rinch`, which is off limits (read rinch in `~/.cargo/git/checkouts/` or a
  scratch clone). Move the pin with `cargo update rinch rinch-tabler-icons
  rinch-editor-core`, and in `web/` and `plugins/` with `cargo update -p rinch --precise
  <sha>`: all three locks pin one revision (`scripts/ci/check-rinch-pins.sh`, in CI). rinch
  fixes go upstream as PRs (point `Cargo.toml` at the branch until merged), and never put a
  Pimble concept into rinch: propose a general mechanism.
- Always build and run `pimble-app` with `--release`; debug builds are unusably slow.
- **Nothing is hosted unless the person asked.** Only "Host on Pimble Cloud..."
  (`cloudHostStore`) uploads a store, and only that store. Sharing an unhosted store goes
  through the relay (stores nothing) or is refused with a sentence saying so (Joe,
  2026-09-18). The one exception is a person's own account data, encrypted for their own
  devices: discussions' read state and place in each node (the personal document),
  notifications and watched documents' opaque ids; signing in turns it on, a switch turns
  it off, and no store content is ever uploaded because someone signed in
  (docs/DISCUSSIONS_CONTRACT.md section 8, docs/NOTIFICATIONS_CONTRACT.md).
- **Everything is co-editable.** Every piece of a person's data (text, place in the tree,
  title and metadata, a plugin's JSON) lives in a CRDT document everyone with edit rights
  edits directly. No projections, mirrors, op logs, copies kept in step, or one party's
  device interpreting another's edits. A feature that seems to need one has the wrong
  design; say so and stop (Joe, 2026-09-17).
- **One way to write node content:** `applyEdit`. If a second path appears, one is a bug.
- A yrs diff is never empty, so `is_empty()` on a diff is always wrong; use what
  `NodeDoc::apply_update` reports (docs/ARCHITECTURE.md, "Hardening").
- A canvas in the interface is a **board** in code and storage: people and the MCP read
  "canvas", identifiers keep "board" (docs/CANVAS_CONTRACT.md).
- American spelling ("color") in UI, docs and new code.
- Work lands on `develop` through reviewed pull requests; `master` moves only by promotion
  (see CI). Nobody pushes to `develop` or `master` directly.
- Every promotion that changes what ships cuts a desktop release too: bump the workspace
  version, tag `v<version>` on `master`, push the tag, check the Release run and the
  download page (`docs/DEPLOY.md`, "A desktop release with every version").

## Read before touching

- the editor, panes, `doc_session.rs`, sending or receiving document updates:
  `docs/COLLABORATION.md` (invariants)
- node documents, `Tree`, repair, sharing: `docs/NODE_DOCUMENT_CONTRACT.md`; repair also
  `docs/MOVE_CONTRACT.md` (run the convergence seed sweep it names)
- structure index and entries: `docs/STRUCTURE_INDEX_CONTRACT.md`,
  `docs/STRUCTURE_INDEX_FRESHNESS.md`; resident vs at-rest documents,
  the tests' document budget: `docs/DOCS_AT_REST_CONTRACT.md`; document formats: `docs/FORMAT_GATE_CONTRACT.md`
- search, mounts, replica sync, auth at the edge: `docs/ARCHITECTURE.md` ("Current design")
- the API every client uses: `docs/API_CONTRACT.md`; the browser build and worker:
  `docs/ONE_CODEBASE_CONTRACT.md`
- split view: `docs/SPLIT_VIEW_CONTRACT.md`; explorer tree, drops, appearance, app CSS
  colors: `docs/TREE_CONTRACT.md`; canvases: `docs/IMAGE_MARKUP_CONTRACT.md`; pictures:
  `docs/IMAGES_CONTRACT.md`; themes: `docs/THEMES_CONTRACT.md`; Properties:
  `docs/PROPERTIES_CONTRACT.md`; menus: `docs/MENUS_CONTRACT.md`
- cloud and accounts: `docs/CLOUD_CONTRACT.md`; encryption and vault stores:
  `docs/CRYPTO_CONTRACT.md`; relay: `docs/RELAY_CONTRACT.md`; desktop account UI:
  `docs/DESKTOP_ACCOUNT_CONTRACT.md`; deploy: `docs/DEPLOY.md`
- MCP: `docs/MCP_CONTRACT.md`; plugins: `docs/PLUGINS_CONTRACT.md`
- where files are: `docs/FILE_MAP.md`; CI details, landing, promotion: `docs/CI.md`

## Build, test, run

```bash
cargo check --workspace
cargo build -p pimble-app --release
cargo run -p pimble-app --release          # starts the embedded server itself
cargo test -p <crate> --release <filter>   # the tests of what you changed
cd web && trunk build --release            # the browser build (cargo install trunk once)
cd web && cargo check --workspace --target wasm32-unknown-unknown
```

The full local stack: `web/README.md`, `docs/DEPLOY.md`, `scripts/local-stack/README.md`.
A test app runs on its own port (`PIMBLE_APP_ADDR`), never against Joe's server. The app
has rinch's `debug` feature: the rinch MCP tools (`list_apps`, `connect`, `screenshot`,
`dom_tree`, `click`, `type_text`) and `scripts/perf/rd.py` drive an instance started with
`RINCH_DEBUG=1`.

## CI

GitHub's default branch is `develop`; `master` is what ships. `.github/workflows/ci.yml`
has four jobs: `cargo check`, `cargo check (web, wasm)`, `cargo test` (`--release`) and
`cargo test (windows)`. Details: `docs/CI.md`.

- **Per PR** (into `develop`): all four jobs; `cargo test` only for the changed crates and
  their dependents (`scripts/ci/test_scope.py`; a file outside every crate runs the whole
  workspace; docs, `site/` and `web/` run none). Minutes.
- **Per landing** (every push to `develop`, a PR into `master`): all four jobs with
  `cargo test --workspace --release`, then the `landing` commit status; a newer push
  cancels the old run. About 25-40 minutes.
- **Per release** (a `v*` tag on `master`): `release.yml` builds the Linux and Windows
  packages and the signed plugin library, then the GitHub release. About 15 minutes.

Merge a reviewed PR when its per-PR tier is green; run locally `cargo check` and the tests
of what you changed, never the whole suite. The master session watches `develop` and
promotes with `git push origin <sha>:master` (a fast-forward to a commit with a passing
`landing` status). A red `develop` stops the line: revert the breaking merge through a PR.
