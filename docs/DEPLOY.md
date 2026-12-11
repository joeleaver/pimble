# Deploying Pimble

Everything server-side runs on [jkbase](https://github.com/joeleaver/jkbase), Joe's own
platform. This is the operator's guide: standing the project up, the secrets it needs, and
how to run the whole stack on your own machine first. The shape being deployed (identity
model, endpoints, ownership) is `docs/CLOUD_CONTRACT.md`; this file is just the mechanics.

## One-time project setup

```bash
jkbase login --token YOUR_JKBASE_TOKEN     # or pipe the token on stdin
jkbase project create pimble
jkbase project info pimble                 # prints the project id -- you need it below
```

`jkbase.toml` at the repo root already declares the four things this project serves (the
static `site/`, the trunk-built `web/` at `/app`, and the two source-built servers
`crates/pimble-cloud` and `crates/pimble-cli` at `/api/*` and `/rpc`) plus the managed
RhypeDB schema. Nothing there needs editing to deploy; it's committed.

## Custom domain (pimble.app)

The project already has `pimble.app` and `www.pimble.app` attached (`jkbase domain list
--project pimble`). Custom hosts get a per-host certificate over HTTP-01 after the TXT
verification passes, so the records point straight at the platform host with Cloudflare's
proxy **off** (DNS only): jkbase terminates TLS itself. Records in the Cloudflare zone:

| Type | Name | Content |
| --- | --- | --- |
| A | `pimble.app` | `54.39.17.150` |
| CNAME | `www` | `pimble.app` |
| TXT | `_jkbase-challenge` | the token `jkbase domain list --project pimble` shows for `pimble.app` |
| TXT | `_jkbase-challenge.www` | the token it shows for `www.pimble.app` |

All four records were created and both hosts verified on 2026-09-15; Let's Encrypt
certificates for `pimble.app` and `www.pimble.app` are issued. For a new host: `jkbase
domain add`, add its records, then `jkbase domain verify <host>`; the
certificate follows within a minute or two (`domain list` shows `tls: provisioning` until
then). `.app` is on the HSTS preload list, so the site is only ever reachable over HTTPS.

## jkbase-Auth issuer key

The accounts service (`pimble-cloud`) mints per-user tokens by presenting a `jkbk_…` issuer
key to jkbase-Auth:

```bash
jkbase auth key create --label pimble-cloud   # prints a jkbk_... key -- shown once, save it
```

That key is the `JKBASE_AUTH_KEY` secret below. `JKBASE_AUTH_ISSUER_URL` is
`https://auth.jkbase.app/v1/projects/pimble` (the project id is `pimble`, from `project info`).

## Secrets

Set these before the first deploy (`jkbase secret set NAME=value`); a later change takes
effect on the next `jkbase deploy`, or immediately with `jkbase restart` (no rebuild):

| Secret | Value |
| --- | --- |
| `PIMBLE_SERVER_TOKEN` | A long random string. This is the static service-principal token: generate one (e.g. `openssl rand -hex 32`) and set the *same* value for both servers -- `pimble-cloud` presents it to `pimble-cli server` as its `Authorization: Bearer`, and `pimble-cli server` accepts it as its own `--token-file`/`PIMBLE_TOKEN`-equivalent static token. |
| `JKBASE_AUTH_ISSUER_URL` | `https://auth.jkbase.app/v1/projects/pimble` |
| `JKBASE_AUTH_KEY` | The `jkbk_…` key from `jkbase auth key create` above |
| `PIMBLE_JWKS_URL` | `https://auth.jkbase.app/v1/projects/pimble/.well-known/jwks.json` -- what `pimble-cli server` fetches to verify user JWTs |
| `PIMBLE_JWT_ISSUER` | Same as `JKBASE_AUTH_ISSUER_URL` -- the `iss` claim `pimble-cli server` checks |
| `PIMBLE_ALLOW_ORIGINS` | `https://pimble.app,https://www.pimble.app,https://pimble.jkbase.app` |
| `RESEND_API_KEY` | Resend key for `m.pimble.app`: signup verification mail (set 2026-09-15). Unset means the service only logs the verification link |
| `PIMBLE_MAIL_FROM` | `Pimble <no-reply@m.pimble.app>` |
| `PIMBLE_CLOUD_PUBLIC_URL` | `https://pimble.app` -- used for the session cookie's `Secure` flag and, in development-signing mode only, as the fallback token issuer |
| `PIMBLE_STORES_DIR` | `/app/data/stores` -- must match the path `pimble-cli server --stores-dir` is given in `jkbase.toml`; `pimble-cloud` uses this same value when it asks the server to create a store |
| `PIMBLE_VAPID_PRIVATE_KEY` | This service's Web Push (VAPID) key for notifications (docs/NOTIFICATIONS_CONTRACT.md, wave 2): run `pimble-cloud --generate-vapid-key` once and set the private value it prints. Keep it: browsers subscribe to the matching public key, so a new key ends every existing push subscription (they come back as each browser next opens Pimble). Unset means no web push; the switch still shows and email still works |
| `PIMBLE_VAPID_SUBJECT` | `mailto:no-reply@m.pimble.app` (the default) -- the contact push services may use about this service's pushes |

`pimble-cloud`'s own `RHYPEDB_ADDR` (`127.0.0.1:4201`) and `PIMBLE_SERVER_URL`
(`http://127.0.0.1:7462`) are the loopback defaults baked into the same VM and don't need a
secret unless something is moved off those ports.

## Build cache

jkbase keys each target's build on its inputs, and each `context = "."` target in
`jkbase.toml` carries `exclude = ["site", "docs", "*.md", "jkbase.toml"]` so a change to
the site or the docs does not rebuild the Rust or web targets. Verified 2026-09-15: a
one-line site change rebuilt nothing but the site, with the hosted server and web targets
hitting the cache in 12 s and 21 s. A target whose inputs changed still compiles from
scratch (about 4 to 12 minutes). Keep the exclude lists in step if new top-level
directories appear that no build target reads.

## The two lock files must agree on wasm-bindgen

jkbase's trunk buildpack provisions the `wasm-bindgen` CLI for the offline build from the
`Cargo.lock` at the **build context root** (the repo root, because `web/` needs
`context = "."` for its path dependencies), not from `web/Cargo.lock`. If the two locks
pin different `wasm-bindgen` versions the web target fails after cargo finishes, with no
useful error in the tail (first deploy, 2026-09-15: root 0.2.108, web 0.2.128). Keep them
equal: after `cargo update` in either workspace, run
`cargo update -p wasm-bindgen -p js-sys -p web-sys -p wasm-bindgen-futures` in both and
check `grep -A1 'name = "wasm-bindgen"' Cargo.lock web/Cargo.lock`. The right fix is in
jkbase (read the lock of the cargo workspace that contains `source`, walking up from it).

## Push to deploy

The repo has a second git remote, `jkbase` (`jkbase repo connect`, added 2026-09-15; the
push token lives only in `.git/config`, nothing tracked). The platform builds whatever
lands on its `main` branch, and that name is fixed on the platform side, while this repo
ships `master` (work lands on `develop`; CLAUDE.md, "CI"). The remote's push refspec is
set to `HEAD:refs/heads/main`, so it deploys whatever is checked out; deploy only from the
`master` checkout at a promoted commit:

```bash
git push jkbase          # pushes the current HEAD to the platform's main: build + deploy
```

Watch it with `jkbase deployments` and `jkbase logs -f`. A push that the platform refuses
(the monthly build-minute quota was exhausted on 2026-09-16 after a day of 12-minute
Rust builds) is silently dropped: no error on the git side, no build record. `jkbase deploy`
from a clean export does report it (`402 build-minute quota exceeded`). Check that a new
build appears after every push; `jkbase usage` shows the month's build minutes and
`jkbase quota` raises them (admin token). `jkbase repo token` re-mints the
push token (revoking the old one); `jkbase repo disconnect` removes it. If another machine
needs the remote, run `jkbase repo connect` there and set the same refspec:
`git config remote.jkbase.push 'HEAD:refs/heads/main'`.

## A desktop release with every version

Every time a version is promoted (a production deploy, or any promotion of `master` that
changes what ships), the desktop builds are updated too (Joe, 2026-09-17): the download
page must never offer a client older than the service it talks to. On 2026-09-17 it was
offering v0.1.0, ten commits behind production and without the account UI. Work lands on
`develop` and reaches `master` only by promotion (CLAUDE.md, "CI"), so a release is a
version bump landed like any change:

```bash
# in a worktree branched from develop, with the change that ships already landed
sed -i '0,/^version = "/s/^version = ".*"/version = "X.Y.Z"/' Cargo.toml web/Cargo.toml
cargo check --workspace && (cd web && cargo check --target wasm32-unknown-unknown) \
  && (cd plugins && cargo check --target wasm32-wasip1)   # refreshes all three locks
git commit -am "Release X.Y.Z" && git push -u origin HEAD
gh pr create --base develop --title "Release X.Y.Z"   # merge it once the per-PR tier is green
# when a landing run on develop has passed on the merge, or on a later develop commit if a
# newer push cancelled the merge's own run (promote that commit: it contains the bump):
git fetch origin && git push origin <green sha>:master    # promotion: a fast-forward only
git tag vX.Y.Z <green sha> && git push origin vX.Y.Z
gh run list --workflow Release --limit 1          # about 13 minutes
# the deploy, from the master checkout brought up to the promoted commit:
git merge --ff-only origin/master && git push jkbase
```

`.github/workflows/release.yml` builds the packages and creates the GitHub release; the
download page reads it through `/api/v1/releases` (cached for ten minutes) and needs no
deploy of its own. The release build is a fresh checkout, so every git dependency must
resolve there: **a rinch branch that was deleted after its pull request merged fails the
build** even though it still builds locally from cargo's cache (`fix/collab-remote-caret`,
2026-09-17). Move the pins to `main` before tagging. Both packages are required (the
Windows job built for the first time at v0.3.2, once joeleaver/rhypedb#23 was in the pin);
check Windows before tagging with `cargo xwin check -p pimble-app --release --target
x86_64-pc-windows-msvc` (`llvm-lib` on PATH). The Linux binary needs glibc 2.38.

### pimble-mcp in the packages

Both packages carry `pimble-mcp` (`pimble-mcp.exe`) beside the app (docs/MCP_CONTRACT.md):
an MCP server over stdio that an LLM client launches. Check Windows before tagging with
`cargo xwin check -p pimble-mcp --release --target x86_64-pc-windows-msvc` too.

Every client is an **agent** with access the person chose (docs/AGENTS_CONTRACT.md):
`pimble-mcp` started without an agent key answers every tool with "Pimble needs this app
set up as an agent: in Pimble, Account > AI Agents... > New Agent." The Agents window
writes the client's config itself (for Claude, one agent in both
`claude_desktop_config.json` and `~/.claude.json` under the same name, so the Claude
app's Code tab loads it once; docs/AGENTS_CONTRACT.md section 6). By hand, make an agent
with the CLI and pass its key in the client's `env`, never on its command line, and give
Claude the same entry name in both files:

```bash
pimble-cli create-agent "Claude" <store-id>=reader <store-id>/<node-id>=editor
```

```jsonc
// The Claude app (Chat and Code tabs): claude_desktop_config.json
// (Settings > Developer > Edit Config)
{ "mcpServers": { "pimble-claude": {
    "command": "/home/<you>/.local/share/pimble/app/pimble-mcp",
    "env": { "PIMBLE_AGENT_KEY": "pmbl_agent_…" } } } }
```

```bash
claude mcp add --scope user pimble-claude -e PIMBLE_AGENT_KEY=pmbl_agent_… -- ~/.local/share/pimble/app/pimble-mcp
```

It joins the app's server when the app runs and starts the same server (opening the app's
saved stores) when it does not; logs go to stderr (`RUST_LOG=debug` for more).
`PIMBLE_APP_ADDR` moves it with the app, `PIMBLE_SERVER` points it at some other server
(with the agent key, or for development `PIMBLE_TOKEN`). `pimble-cli agents` lists the
agents and `remove-agent` revokes one at once. The Windows build has no console window,
so run it from a client, not a terminal.

## Deploy

```bash
jkbase deploy
```

This builds `site/` (committed, served as-is), `web/` (trunk, server-side), and both
`crates/pimble-cloud` and `crates/pimble-cli` (the rust buildpack, offline `cargo build
--release` after an online `cargo fetch`) and provisions the managed RhypeDB from
`crates/pimble-cloud/schema.rhype`. The whole project is one microVM at
`https://pimble.jkbase.app`.

**The accounts service runs as exactly one instance.** Never scale `cloud` beyond one
process. The managed RhypeDB has no transaction that spans a read and a write, so the rules
that need one (a store always keeps an owner; a password change, a recovery and a new
recovery code never write over each other) are kept by locks in the service's memory
(`crates/pimble-cloud/src/locks.rs`, docs/CLOUD_CONTRACT.md), and a second instance would
hold locks of its own that the first never sees: two owners demoting each other through two
instances could leave a store with no owner. The relay's registry of tunnels lives in the
same memory (docs/RELAY_CONTRACT.md). Running more than one needs those rules moved into the
database first.

```bash
jkbase logs -f --service cloud     # tail the accounts service
jkbase logs -f --service pimble    # tail the hosted Pimble server
jkbase deployments                 # history; jkbase rollback --version N to revert
```

**Which Pimble each device runs** (docs/FORMAT_GATE_CONTRACT.md section 7): every
`/api/v1/token` records the version and formats its request announced, per device (a
session), for 30 days. Before raising a format, or when someone reports a refusal, read it
through the database's reach plane:

```bash
jkbase db proxy --project pimble &                          # 127.0.0.1:4200 (key: jkbase db key create)
RHYPEDB_ADDR=127.0.0.1:4200 cargo run -p pimble-cloud --release -- --device-versions
```

It prints one line per device (last seen, version, reads, writes, account, session), then
how many devices run each version; `unknown` with reads 1 is a build from before the gate.

## Alpha diagnostics (pimble-diagnostics)

A jkbase project of its own: `diagnostics/` (its README has the first deploy and the
endpoints; docs/DIAGNOSTICS_CONTRACT.md is the contract). Deploy with `cd diagnostics &&
jkbase deploy`. Secrets `SEND_KEY` (also the repository secret `PIMBLE_DIAGNOSTICS_KEY`,
which release.yml builds into the app and `pimble-mcp`) and `READ_KEY`, both kept in
`~/.config/pimble-release/`. Read it with `tools/diagnostics.sh stats | export | reports |
report <code>`.

## Running the full stack locally

Four pieces, four terminals. None of this touches jkbase.

**1. The hosted Pimble server, in JWT mode, on loopback:**

```bash
cargo run -p pimble-cli --release -- server \
  --addr 127.0.0.1:7462 \
  --stores-dir ./dev-stores \
  --jwks http://127.0.0.1:8080/api/v1/.well-known/jwks.json \
  --issuer http://127.0.0.1:8080/api/v1 \
  --token-file ./dev-service-token.txt \
  --allow-origin http://127.0.0.1:8000
```

(`./dev-service-token.txt` holds whatever string you also set as `PIMBLE_SERVER_TOKEN`
below; create it once with `echo dev-secret > dev-service-token.txt`.)

**2. A local RhypeDB** (`rhypedb-server`, listening on `127.0.0.1:4201`/`:4200` -- see that
repo's own docs for running it standalone; the managed instance jkbase provisions in
production doesn't exist locally).

**3. `pimble-cloud`:**

```bash
RHYPEDB_ADDR=127.0.0.1:4201 \
PIMBLE_SERVER_URL=http://127.0.0.1:7462 \
PIMBLE_SERVER_TOKEN=dev-secret \
PIMBLE_STORES_DIR=./dev-stores \
PIMBLE_CLOUD_PUBLIC_URL=http://127.0.0.1:8080 \
PORT=8080 \
cargo run -p pimble-cloud --release
```

Leaving `JKBASE_AUTH_ISSUER_URL` unset puts `pimble-cloud` in development-signing mode: it
signs tokens itself with an Ed25519 key it generates (`PIMBLE_CLOUD_DEV_SIGNING_SEED` pins
it across restarts) and serves its own JWKS at `/api/v1/.well-known/jwks.json`, which is
what `--jwks`/`--issuer` above point at -- no jkbase account needed to develop against.

**4. The site and the web app:**

```bash
cd site && python3 -m http.server 8000
cd web && trunk serve   # or `trunk build` and serve dist/ at /app with any static server
```

Open `http://127.0.0.1:8000`. Signup, login and the account page talk to `pimble-cloud` on
`:8080`; wire a reverse proxy (or just open `pimble-cloud` directly at `:8080/api/v1/...`
while developing) if you want the same-origin path layout jkbase gives you in production.
The web app at `/app` fetches its own token from `pimble-cloud` and connects to
`pimble-cli server`'s WebSocket directly.
