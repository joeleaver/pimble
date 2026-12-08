# Next session: start here

**2026-12-08: 0.36.1, the release 0.36.0 should have been.** The v0.36.0 tag's Release
run failed in `build-plugins`: PR #21 moved rinch in the root and `web/` locks, and
`plugins/Cargo.lock` still pinned the rinch before `CollabSession::park`. No GitHub release
was published for v0.36.0 (the web app was deployed from it, jkbase v80). 0.36.1 moves the
plugins' pin, and CI's `cargo check` job now fails when the three locks name different
rinch revisions (`scripts/ci/check-rinch-pins.sh`) and checks the plugins workspace in
`wasm32-wasip1`, so the release tier is no longer the first build of it.

**2026-12-08: 0.36.0 cut, the first of the efficiency plan (docs/EFFICIENCY_STUDY.md).**
- PR #17, structure index wave 0: the vault link compares state vectors before encoding a
  diff. On a copy of Personal (654 documents) a reconnect went from 654 diffs to 0.
- PR #23, wave 1 (docs/STRUCTURE_INDEX_CONTRACT.md): `Tree` keeps a derived, in-memory
  entry per document, built at open and refreshed by every write path. Link resolution,
  Recently Deleted, mount resolution, share and watch scopes, the vault catch-up vector,
  folder merges, change detection and hashtags read entries. `getChildren`/`getNodes`
  still copy documents until Step 2 (contract section 7). A local edit still rebuilds its
  whole entry (decodes the text); a partial refresh like a merge's is wave 2.
- PR #18, pictures as binary WebSocket frames (subprotocol `pimble.frames.1`, ranged
  reads, -32007/-32008 for oversized messages). Extra server memory at peak: 266-323 MB to
  52-75 MB one picture at a time, 402-450 MB to 79-125 MB with 16 at once.
- PRs #20 and #22, one MCP for every agent: the app's server answers MCP at `/mcp` on
  127.0.0.1:7462 (agent key as bearer token, Origin and Host checks); `pimble-mcp` is a
  thin stdio bridge to it. Before, 36 agent processes held 511 MB. #16 first landed with a
  flaky test (`stop()` returned before the port was free), was reverted (#19) and re-landed.
- PR #21, Markdown edits keep one yrs client per node instead of one per edit (rinch
  park/resume), so documents stop growing a client id per MCP edit.
- Open: split `handler.rs` (~6,900 lines) and `pimble-store/src/local.rs` (~2,670); the
  flaky `sharing_against_the_real_accounts_service` (rhypedb-server start timeout); CI's
  "Install system dependencies" step timed out twice on 2026-12-08; waves 2-6 and Step 2.

**2026-12-07: 0.35.1 cut, the memory fixes.**
- PR #10, the picture runaway: pictures in text are canvases, and they sent `GetBlob` on
  every render, every arrival redrew every canvas, and the cache evicted oldest-first. On
  a 1,000-note store with 309 pictures the app passed 5.5 GB, still climbing, by 200 note opens. Now one fetch
  per picture goes through `pictures::want` (`pictures/showing.rs`), with an LRU cache,
  pins until a picture is drawn, and a timer that re-sends lost asks. Over 200 opens it
  stays near 1.1 GB; "full channel" log lines went from 361 to 0.
- PR #11, explorer rows: a leaf row is 9 elements instead of 28, the rename box is built
  only while renaming, and `AppStore` is a pointer, so each row's closures hold bytes
  instead of ~6 KB. On the rinch session's 1,041-row repro: idle RSS 552 to 249 MB, peak
  622 to 437 MB.
- PR #8, embedding threads (2026-12-07 entry below). PR #9: CI installs apt packages
  without recommends.
- Open for Joe: every node document is held whole in the server, history included (19.5x
  its size on disk), and the desktop app's `pimble_api` holds a second full copy once a
  whole-store read runs. Recommended first step: the app holds structure, not content.
  The server loading content on demand would change the storage contract.

**2026-12-07: fewer embedding threads (branch `mem/thread-pools`).**
- Of the app's ~80 threads, 24 were tokio workers, 24 rayon's global pool (started by the
  tokenizer's batch encode, never torn down) and 11 ONNX intra-op threads (rhypedb-embed's
  default, half the cores). All read "tokio-rt-worker": an unnamed thread takes its
  creator's name. `embed::load` now turns the tokenizer's parallelism off and asks for 2
  intra-op threads (`INTRA_THREADS`); `tests/model_threads.rs` (ignored, needs the model)
  checks loading starts at most 4 threads.
- Measured on a fresh copy of the 674-node family store, index deleted (idle 2 min, open a
  note, scroll, type): threads 81 to 46, CPU during the first backfill 138 s to 48 s, the
  backfill 18 s to 26 s. Memory did not move (idle RSS 458-484 MB before, 466-480 after,
  within run-to-run noise). Capping tokio at 4 workers saved nothing either and was dropped.
- Memory for comparison: the keyword-only build idles at 369 MB; a fresh app sits near
  460 MB while a long-running one reaches ~1.2 GB, so the growth comes from use (the rinch
  session reproduced it by switching notes), not from the model.

**2026-12-04: 0.35.0 cut.**
- The first release through `develop` and promotion (CLAUDE.md "CI"): PRs #5 and #6 set up
  the tiers and the `landing` status that `master` requires; nothing else in the product
  changed since 0.34.4 except rinch.
- rinch moves from `68e23c0a` to `main` `578b6b8a` (203 commits), for its memory work: the
  COLR painter's cap (#3151), softbuffer remaking a surface that shrank to a quarter of its
  peak, parley at half the bytes per character, style sharing pruned when a document frees
  half its nodes, text leaves out of Taffy, `BaseStyles::Off` (#3191), and the Markdown
  writer fixes (#3198). The parley fork moves with it (`909eb3bf` to `3f0748fb`).
- The web lock was moved by editing the two shas only: `cargo update -p rinch` there
  re-resolved `ahash`'s and `password-hash`'s `getrandom` again (see 0.34.2).

**2026-11-27: 0.34.4 cut.**
- In 0.34.4 (branch `claude/claude-config-detect-5ccd8f`, merged as `5006e1c`): "Add to
  Claude" finds every Claude install (`crates/pimble-app/src/agents/locations.rs`) and
  writes the config file each one reads. The Store/MSIX Claude reads only its private
  `%LOCALAPPDATA%\Packages\Claude_pzs8sxrjxfjjc\LocalCache\Roaming\Claude\
  claude_desktop_config.json` when it made that folder itself; 0.34.1 wrote there only
  if the file already existed, so Will's Claude (6.28899.6, no `%APPDATA%\Claude\logs`)
  listed no local MCP servers. Pimble now creates that file from the plain one; each Add
  and removal logs the installs found and files written (docs/AGENTS_CONTRACT.md
  section 6 has the research and sources). Two review rounds; round 2's fixes
  (the copy keeps the plain file's permissions) not reviewed again.
- Will, after updating: Account > AI Agents > Add to Claude, quit Claude from its tray
  icon, reopen; the agent shows under Settings > Desktop app > Extensions > Manage >
  "Local MCP servers". If not, read his `pimble_app::agents` diagnostics lines.

**2026-11-27: 0.34.3 cut.**
- In 0.34.3 (branch `subtitle-pictures`, merged as `081c6b6`, Joe's "merge it"; two review
  rounds, the second round's two findings fixed with tests in `58520a2` and not reviewed
  again before Joe said to merge): a Subtitle paragraph style in the toolbar (bylines too), which
  themes style; a picture alone on a line gets space and no indent (centered in Book,
  Manuscript, Report, Journal). An older Pimble keeps the mark while typing but does not
  draw it, and an older version's agent rewrite of that paragraph drops it.

**2026-11-27: 0.34.2 cut.**
- In 0.34.2: File > New Store (and every other file dialog) no longer aborts the app on
  Linux. The tray (since 0.31.0) pulls in ksni with zbus's `tokio` feature, and zbus then
  panics on any call made outside a tokio runtime, which rfd's portal dialogs were.
  rinch #3104 (batch #3106, main `68e23c0a`) runs every rfd call inside one shared tokio
  runtime kept for the process, with a test that makes the portal call on a private
  dbus-daemon in both zbus modes. Checked in a release test app: New Store, Open Store,
  the three imports, Mount Store Here and Save as PNG, and the tray.
- Moving the pin: `cargo update -p rinch --precise` in `web/` also re-resolved `ahash`'s
  and `tempfile`'s `getrandom`, which broke the wasm check (E0464, two `getrandom`
  candidates). Check the web lock's diff holds only rinch source lines after a pin move.
- rinch follow-ups found on the way (not filed yet): accesskit_unix's thread would hit the
  same zbus panic (its `tokio` feature fixes it); `rinch-screen-capture` asks for ashpd's
  `tokio` feature while rfd builds it with `async-std`, so a build with both fails to
  compile; `crates/rinch/src/tray.rs` is 2,926 lines.

**2026-11-26: 0.34.1 cut.**
- In 0.34.1:
  - "Add to Claude" works with the Claude app installed as a Windows package (MSIX): it also
    writes the package's private config copy (`%LOCALAPPDATA%\Packages\Claude_<id>\LocalCache\
    Roaming\Claude`) once Claude has made it, finds the package by its publisher-id shape, and
    counts Claude installed by its program or package even before its first run. Found from
    Will's diagnostics: his machine had never started `pimble-mcp` (docs/AGENTS_CONTRACT.md
    section 6);
  - agent setup logs what it wrote or failed to write (`pimble_app::agents`, sent at `info`);
  - the diagnostics scrubber takes out a Windows home printed with `{:?}` (doubled
    backslashes: Will's user name reached the server), in any case, and network homes.
- Not verified on a real Windows machine: ask Will to press "Add to Claude" again in 0.34.1,
  quit Claude from the tray and reopen it; an `mcp` system record from his install
  (`tools/diagnostics.sh stats`, then `export --kind system`) means it connected.
- Seen in Will's records, not looked into: every start says something on 127.0.0.1:7462 did
  not answer as a Pimble server, writes under `AppData\Local\pimble\stores\...` fail with
  "Access is denied", and his app warns that DESKTOP-52CDFF9 runs 0.32.0 (perhaps a leftover
  process on his own machine).

**2026-11-26 (master local_198b8f9e, transcript 3e8511e5): 0.34.0 cut.**
- In 0.34.0:
  - who can open a note: the `whoCanOpen` RPC (names and account ids only) and people refreshes
    numbered per store;
  - the Themes group in the explorer: with View > Show Internal > Themes on, a parent's themes sit
    under a Themes row at the end of its rows (presentation only, nothing stored); Edit, New Theme
    and Customize turn it on and select the theme;
  - the theme editor's dropdowns open opaque and on top (an inherited line dimmed its whole
    control box, dropdown included; now only the fields are dimmed);
  - tests that wait on conditions, not the clock (Joe asked whether load-failing tests meant
    load-failing code: they did not; the indexer, relay and vault link only slow down under load).
- The full suite passed on the combined master: 2,215 tests, 0 failed.
- Follow-up from the load work: fixed sleeps remain in `src/vault_link/`, `tests/share.rs` and
  pimble-cloud `tests/integration.rs` (all over 700 lines: fix them in their splits), and a few
  quiet-window append counts (`link_faults`, `convergence`). Details: `load-robustness.md` in the
  shared notes folder of session local_0e9ad72e.

**2026-11-26 (master local_198b8f9e, transcript 3e8511e5): 0.33.0 cut.**
- In 0.33.0:
  - themes wave 2 (theme nodes, the theme editor, New Theme, bases, copying, internal nodes the
    server refuses to place anything inside, View > Show Internal);
  - notifications wave 5 (plain hosted stores, readers' replicas, the account pages, members,
    diagnostics tied to the signed-in account) and part 5c (the browser's old store path deleted;
    CI builds rhypedb-server, runs the web tests and scripts/check-one-path.sh);
  - rinch main 7236314 (kanban drags light the drop target, keyboard drag in the kanban and todo
    lists; Ctrl+Shift+B quote, Tab indent, PageUp/PageDown and Ctrl+A in the tree, all bound by Pimble
    now that rinch #3062 left them to the app);
  - a new note opens as it is made (Joe, 2026-11-26): its rename box keeps the keyboard, Enter
    moves it into the note.
- The full suite passed on the combined master: 2,197 tests, 0 failed.
- The web deploy is Joe's: jkbase never finished the 0.32.1 builds, so the web stayed on v70
  (0.32.0). Joe said he would handle the jkbase builder.
- Deferred by Joe (2026-11-26): link identity. `is_link_client` (handler.rs) trusts a
  `sync-link:`/`vault-link:` prefix the caller sends. Such a caller skips its own replica's
  read-only lock, the internal-node placement rule and the modified-at stamp. Grants and Reach
  still apply. Related: an update parked as pending and released later by a real link's relay is
  merged unjudged. And yrs can merge a crafted part-held struct into a state its own reload does
  not keep. That is closed only where edits are judged (`NodeDoc::merged_as_saved`); relayed,
  vault and client merges still accept it.
- Next: split handler.rs (about 7,000 lines; Joe agreed, its own session), then vault_link.rs,
  canvas_tools.rs, sheet_tools.rs, and pimble-cloud tests/integration.rs, pimble-server
  tests/share.rs and tests/vault_link.rs. Then themes wave 3 (app themes).
- Small follow-ups:
  - A kanban card lifts by keyboard only once it has Tab focus; a click doesn't give it.
  - Opening a new note logs `start_collaboration_guest failed: expected meta.format`, which is
    harmless: the join could check for content first.
  - The desktop Account modal could offer a resend on the new -32011 (email unverified).
  - Opening the browser logs one reconnect right after sign-in.

**2026-11-25 (master local_198b8f9e, transcript 3e8511e5): 0.32.0 shipped.**
- Release 0.32.0: themes wave 1 (built-ins, the Node menu, the two-column chooser), spellcheck
  and Markdown shortcuts in the note editor (rinch main f9d15abf). Tag `v0.32.0`, Release green
  with 13 assets, installed here, web on jkbase v70 (sw.js 200), Bear summary posted 11/25.
- Pinned rinch: every lock (root, web, plugins) is back on rinch `main` at 7236314, which holds
  #3070 (Book/Manuscript first-line indent), #3065 (drag ghost damage, sortable slot) and #3071
  (Sortable's keyboard drag is opt-in: the kanban and todo lists set `keyboard: true`). rinch's
  DomDocument is five supertraits now (#2999); the plugin SDK implements each.
- Kanban drags (`claude/priceless-fermi-4489df`, d5dfc63: the landing column lit, no GPU trails)
  is merged on the branch that moved the pins; it ships with the next release once that branch is
  on master.
- 0.32.0 web deploy failure: web/Cargo.lock left ahash 0.8.13 with two getrandoms (E0464 in the
  worker). Fixed with ahash 0.8.14 (80e0de1). CI now has a `cargo check (web, wasm)` job.
- rinch spellcheck gaps filed: #3067 (no web suggestions or Add to dictionary), #3068 (an editor
  focused before the dictionary loads isn't checked). Read-only notes get no underlines, on purpose (Joe).
- No working keyboard shortcut for center-align: Ctrl+Shift+E opens Focus Explorer. Pimble has no
  left-align UI at all.
- Notifications wave 5 (local_29e8b449, /home/joe/dev/pimble-wave5): its `hosted_plain` test was
  hung for 14h at 0% CPU (pid 1740428 on 2026-11-25). Left for that session.
- Next: themes waves 2 (theme nodes, editor, copying) and 3 (app themes), which can run side by side,
  then waves 4 and 5 (MCP). The splits of handler.rs, vault_link.rs, canvas_tools.rs and
  sheet_tools.rs are still open.

**2026-11-23 (master session local_198b8f9e, transcript 3e8511e5): wave 5 started.**
Cleanup of session 78e7f30f done: its scratch (1.8 GB) deleted. It is the app session
`local_0e9ad72e` ("Pimble"); archiving it was refused while a Remote Control client is
attached, so Joe archives it from the sidebar. The three other worktrees are untouched.
Roles (Joe, 2026-11-23: one master, one worker, one Bear liaison), agreed by all three:
- Master: local_198b8f9e. It keeps this file, reviews, merges, releases and deploys.
- Open work: local_29e8b449 ("Pimble master: finish notifications"). It works on notifications
  waves 3-4 and the walk-through in `/home/joe/dev/pimble-notifications`, then wave 5. It reports
  its branch tip and Joe's open decisions to the master and does not merge or release itself.
- Bear liaison: local_9f92929f (`bear-liaison`). It handles Shared Pimble Notes and the Pimble To
  Do board, and posts release summaries only once a release is published.
- Waiting on rinch: a code block can't grow past one line (Enter has no `newlineInCode`;
  Shift+Enter's hard break isn't allowed in code). Sent to the Rinch master 2026-11-23; move
  the pin when it merges.
- Release 0.30.2 (kanban 0.1.2: drops and column heights) shipped 2026-11-23: tag `v0.30.2`,
  Release run green, installed here, web on jkbase v65 (sw.js 200), Bear summary asked of the liaison.
- Notifications (worker local_29e8b449, branch `notifications` in /home/joe/dev/pimble-notifications,
  not pushed): waves 0-4 built, walk-through passed, master merged in (cc5f404). Two independent
  reviews of the round-2 fixes are done (cc5f404..393ff27 fixed 6 of 7; it added one undercount bug
  in `gather_watch_write`, plus two Inbox lows). Joe said "Fix, check, merge": the worker is fixing
  those three; one narrow review of that diff, then merge to master, release, set the VAPID key
  before deploy, and put Joe's notification decisions to him (list in the side notes'
  `notifications-ready.md`). Then the worker starts wave 5 from master.
- Markdown typing shortcuts (rinch #2975, on rinch main): Joe said 2026-11-23 "Turn them on" for the
  note editor. Do it with the pin move for #2997 (code-block Enter): one pin move, one release.
- Asked for (via the Bear liaison, 2026-11-23): make pimble-mcp's block edits safe. A
  `replace_block` with `block: "13"` read it as a quote and deleted a paragraph silently. Wanted:
  echo of what changed, refuse tiny/numeric quotes for deletes, `block_index`, `occurrence`,
  `dry_run`, a recovery path within "everything is co-editable" (ask Joe if none fits), tests,
  MCP_CONTRACT.md. Not started: needs its own session.
- Possibly flaky on master under load (passed 3 of 3 reruns): pimble-server `--test search`
  `a_locked_index_is_waited_for_and_never_rebuilt`, `--test vault_link`
  `a_share_recipients_replica_holds_its_scope_and_edits_it_with_the_owner`.
- Card proposed to Joe (task_9911cfe9): an owner's discussion on a shared note never reaches the member.
- Kanban worker local_97f04d79 (`kanban-fixes`): `claude/kanban-column-view` (07cb523) holds stage 1. Next is Joe's
  column view (a column node opens as one kanban column, with a column icon; ABI 7
  `Provision::ChildViewer`). Its ABI, SDK and plugin parts can be built now. Its app edits, with the splits
  of app.rs, state.rs, events.rs and plugins.rs, wait until notifications merges.
- The old-path inventory for wave 5 is in the side-session notes folder (`wave5-inventory.md`).

**2026-11-23 handover (master session badfd859-f16b-4ea1-9262-11df8582780f, stopped at
the weekly limit; every agent of it is dead).** Released today: 0.30.0 and 0.30.1 (Bear
cards: copy a picture, Save Picture As, hourly update check; summaries posted in Shared
Pimble Notes). Building: **notifications**, docs/NOTIFICATIONS_CONTRACT.md (design agreed
with Joe; he said "build the whole thing, all waves").

- Branch `notifications`, worktree `/home/joe/dev/pimble-notifications`, target dir
  `/home/joe/dev/pimble-notif-target`. Not pushed, not merged. Must survive.
- Done and committed: wave 0 (mentions, d55c115), wave 1 (notice key, inbox, sending,
  Inbox view, switch; 11a2b8e, 4fb67a1), wave 2 (email fallback, web push, seen/read,
  channel switches; 6d96320, 5a9faea). Each has a "Built in wave N" section in the contract.
- Wave 3 (watches): only a checkpoint, ba4a2de, **which does not build**: `pimble-core`
  `watch.rs`, RPC types and the declarations `watchNode`, `unwatchNode`, `listWatches`,
  `subscribeWrites`. Still to write: the handler, the accounts service's
  `PUT/GET /api/v1/me/watches` and 5-quiet-minute batching per (watcher, doc, writer)
  (injectable clock, as `notify.rs`), Watch/Unwatch UI with subtrees, the relay face,
  the switch deleting watches, tests, the contract's "Built in wave 3".
- Then wave 4 (the tray, on by default), then the end-to-end walk-through on
  `scripts/local-stack` (OS notification, Inbox, a real browser push).
- Decisions to put to Joe at the end: mention names in note text do not follow renames
  (needs a rinch mechanism); the `list_people` MCP tool; one account-wide switch; notices
  open at the mention, a discussion as a whole; the service now learns mention vs reply
  (for the email wording; else "wrote to you"); seen-but-unread is not emailed; push
  switched per account, not per browser. Before deploying: `pimble-cloud
  --generate-vapid-key` into `PIMBLE_VAPID_PRIVATE_KEY` (docs/DEPLOY.md).
- Offer as its own task: in the sharing test harness, a discussion the owner starts on a
  shared note did not reach the member within 30 s (member to owner works).
- Bear board: the welcome-note card is still in To Do; the notifications card points at
  the contract. Post Bear summaries only once a release is published.
- Not this session's, leave alone: worktrees `pimble-tree-drops` and
  `.claude/worktrees/jolly-lovelace-c07780`.

**2026-11-23 handover (master session 78e7f30f-9d69-4df3-984a-dee51fb8f54e, ended after
a compaction and a session-limit stop; no background jobs or agents survive).**

State: v0.30.1 released and installed here; the web app is deployed as jkbase v64
(8c150b9) with the browser's own server (worker) as its default, `/app/sw.js` 200.
docs/ONE_CODEBASE_CONTRACT.md waves 0-4 and the wave 4 follow-ups are done.

Fixed in passing: every web deploy since 0.30.0 failed silently ("[static] app failed"),
because jkbase's trunk buildpack fetches only web/'s workspace and the worker was built
from the main one. The worker now builds through `web/worker` (a member of web's
workspace; files `pimble-web-worker-<hash>`). A failed build's reason is not in
`jkbase logs`: read it from `GET https://api.jkbase.app/projects/pimble/builds`
(targets[].detail) with the CLI's token from `~/.jkbase/credentials` (never print it).
Local check of a deploy build: an empty `CARGO_HOME`, `cargo fetch --locked` in web/,
then `trunk build --release --offline` with wasm-bindgen 0.2.128 on PATH.

Open, in order:

1. **Wave 5** (docs/ONE_CODEBASE_CONTRACT.md): delete the browser's old path
   (`?server=old`, web's vault.rs, vault_backend.rs, routed.rs, endpoints.rs and what
   only they use) and turn on the no-second-path check. Not briefed yet.
2. The plain hosted stores in the browser; a Settings switch and "Forget This Browser";
   worker diagnostics; Safari untested.
3. Joe may want to rotate the jkbase CLI token (it was printed into session 78e7f30f's
   transcript by mistake on 2026-11-23; it went nowhere else).

Cleanup for the next master (docs: ~/.claude/rules/master-session-handover.md):
- Archive session 78e7f30f-9d69-4df3-984a-dee51fb8f54e. It started no side sessions that
  are still open, and its agents ran in this checkout (no agent worktrees of its own).
- Not this session's, leave them: worktrees `/home/joe/dev/pimble-notifications`
  (`notifications`), `/home/joe/dev/pimble-tree-drops` (`tree-drops-stores`),
  `.claude/worktrees/jolly-lovelace-c07780` (detached), and the uncommitted work of the
  notifications session, if any.
- Scratch to delete: `/tmp/claude-1000/-home-joe-dev-pimble/78e7f30f-9d69-4df3-984a-dee51fb8f54e/`
  (a fresh cargo home, dist checks, a deploy export, wasm-bindgen 0.2.128).

**2026-11-22: v0.29.0 released and installed. Everything below this line up to 0.28.9 is
committed and released** (0.28.10 to 0.29.0): text color (docs/TEXT_COLOR_CONTRACT.md),
whole-window zoom (docs/ZOOM_CONTRACT.md), the toolbar that follows the selection, one-row
toolbars and embedded items (docs/TOOLBAR_CONTRACT.md), startup (docs/STARTUP_CONTRACT.md),
store folders rules 1-5 (docs/STORE_FOLDERS_CONTRACT.md), convergence wave 3
(docs/CONVERGENCE_CONTRACT.md), and measuring on canvases (docs/MEASURE_CONTRACT.md: a scale
per canvas, dimensions, labels, readouts, unit grid, MCP in real units; a switch, off until
turned on).

Open, in order:

1. ~~The store-folder walk-through by hand~~: passed 2026-11-22 (two apps, one folder).
2. **One sync engine for both apps** (docs/CONVERGENCE_CONTRACT.md "Next"): a contract first.
3. **rinch is pinned to branch `zoom`** (rinch PR #2861) in every Cargo.toml and the root,
   `web/` and `plugins/` locks; move back to `main` once Joe merges it.
4. Not walked by hand: measuring's calibrate-by-drawing, typed sizes while drawing, and
   measuring in the browser; the toolbar's More menu stays open after a press; a picture's
   own controls can draw over a toolbar dropdown.
5. Look at Joe's startup log after a pimble-mcp hand-over (no "Rebuilt search index").

Cleaned 2026-11-22 (Joe's OK): 235 per-store state folders a test run left in
`~/.local/share/pimble/stores/` on 2026-11-19/20 (before commit eb60d11's isolation guard),
and every scratch copy of his stores.

**2026-11-19 (session 78e7f30f): v0.28.9: convergence wave 2.** "Out of step" on the note
(row mark, pane line, Properties, MCP; names whose device), canonical state vector
encoding (`pimble_crdt::canonical_state_vector`). Next, in order: docs/STORE_FOLDERS_CONTRACT.md
(one store folder on several computers, merge what is on disk), convergence wave 3 (the
randomized fault test; dropping what nobody holds after 24 h), then one sync engine for both
apps (docs/CONVERGENCE_CONTRACT.md "Next"). The new marks have not been looked at on screen.

**2026-11-19 (session 78e7f30f): v0.28.8: convergence wave 1.** Devices of an encrypted
store report, sealed, what they hold of each document (state vector and delete-set
digest), and send what another's report lacks (docs/CONVERGENCE_CONTRACT.md "Built: wave
1"; `tests/convergence.rs`). Device ids live in `<data dir>/pimble/devices.json`. Next:
wave 2 (requests for what a parked update waits for; "out of step" on the note), wave 3
(the randomized fault test; dropping what nobody holds after 24 h). Known hazard, not yet
fixed: `vault-link.json` and `sync.json` cursors live inside the store folder, which a
Dropbox-synced store shares between computers.

**2026-11-19 (session 78e7f30f): v0.28.7: Send Diagnostics, and diagnostics from the
browser.** Diagnostics wave 3 (docs/DIAGNOSTICS_CONTRACT.md section 8): Help > "Send
Diagnostics..." in both apps (logs, stores, a note; a report code to tell us), and the web
app's records through the accounts service. All three waves built. Not yet seen live: the
browser's records on pimble.app, and the Windows-only parts on a Windows machine (Will's
records will show both).

**2026-11-19 (session 78e7f30f): v0.28.6: a large change read whole.** The flaky
`relay.rs` `a_twenty_megabyte_document...` was a real fault, about 2 runs in 3: a member
joining just after a 20 MiB edit held part of it ("Part of a large change to it has not
arrived yet") until a reconnect. A paged `vaultFetch` counts entries (`skip`), so a snapshot
stored between two pages (the log compacted right after the large append) shifted them.
Now every page carries `snapshot_seq` and `PimbleClient::vault_fetch` starts again when it
changes, and a document read incomplete is read again shortly (`keyring.unread`), like one
waiting for its key. 6 of 6 runs pass.

**2026-11-19 (session 78e7f30f): v0.28.5: sign-ins that last, and no repair loops.** (1) A
Pimble Cloud session lasts 30 days from its last use, not from sign-in (Joe's desktop lost
its sign-in on day 30, silently). (2) A refused session stops every link until someone
signs in (`SessionExpired`, `Keystore::session_expired`), the status bar says "sign-in
expired", and the tooltip says what waits. (3) What left a list is written in the list's
own document (`left:<child>`, docs/MOVE_CONTRACT.md "Repair"): a device with an older copy
of a deleted or moved node no longer puts it back. Why Will's device lacked that tombstone
is still unknown; diagnostics will say next time.

**2026-11-19 (session 78e7f30f): v0.28.4: alpha diagnostics send.** Diagnostics wave 2
(docs/DIAGNOSTICS_CONTRACT.md section 8): release builds send warnings, errors, the sync and
sharing `info` lines, `system`, `stores`, panics and crashed runs to `pimble-diagnostics`
(jkbase, deployed), scrubbed on the tester's computer; Settings > Diagnostics turns it off,
and opens once as the notice. Read with `tools/diagnostics.sh`. Next: wave 3 (Help > "Send
Diagnostics...", the browser's records).

**2026-11-19 (session 78e7f30f): v0.28.3: dictation on Windows, and logs everywhere.** rinch
814cac5 (#2848): text typed with `SendInput` `KEYEVENTF_UNICODE` (beardictate and other
dictation tools) reaches the editor and inputs; characters outside the BMP (emoji) are still
lost (rinch #2850, a winit-fork change). Grammarly and ProWritingAid need a UI Automation
provider (rinch #2847, not started). Diagnostics wave 1 (docs/DIAGNOSTICS_CONTRACT.md): the
app logs to `<data dir>/pimble/logs/pimble.log` on every platform, and
`pimble_core::diagnostics::Scrubber` is built and tested; waves 2-3 (upload, server, Send
Diagnostics) next.

**2026-11-19 (session 78e7f30f): v0.28.2: sharing fixes from "Shared with Will".**
Three faults found in the journal and the documents themselves. (1) A parked yrs update
(one that arrives before what it builds on) was relayed only as the late bytes when it
merged, so its own content reached no other device: Joe's copy of "Shared Pimble Notes"
holds 10 KB of Will's edits parked behind twelve structs (client 5596681811603945, clocks
129-140) that the twin never got. Now the merge relays everything it let in, a parked
update is logged, and a vault link fills a known gap right after a live append
(docs/NODE_DOCUMENT_CONTRACT.md section 4, "Parked updates"). Will's device should send the
twelve on its next connect (its `pushed_sv` stops before them); if not, his logs say why.
(2) A repair loop on the share's top list, 10:53-12:05: Joe's device took "We have a whole
shared node-tree now" (deleted 2026-11-18) out, Will's put it back, about 3 a second. Now
detected and slowed, with the documents sent again whole ("Repair loops" there). Why Will's
device lacked the tombstone is not known without his log. (3) The server ran in a
`pimble-mcp` from 07:07 (0.28.1 installed under the running 0.28.0 app), its log lost. Now
the app takes the server back from a same-version MCP, and an MCP-run server logs to
`<data dir>/pimble/logs/server.log` (docs/MCP_CONTRACT.md "Which server it talks to").
Tests: `crates/pimble-server/tests/parked_updates.rs` (the relay test fails on the old code).

**2026-11-19 (session 78e7f30f): v0.28.1: zoomed-out paint is fast.** Paint tiles have a
pyramid (docs/DRAWING_CONTRACT.md "The tile pyramid"): a view far out reads coarse tiles (its
four children at half size, or pictures drawn straight when only pictures touch it), in memory
and on disk. The wave 6 "Soft" canvas (a picture stretched over a county-sized paint layer)
went from 8-14 s to 130-260 ms a zoom step in the app. Layer thumbnails drawn before their
picture decoded are drawn again when it arrives. Still open: `export_canvas` on that canvas
(62 s, a full-scale render), zoom-to-fit leaving handles behind, Will's edits, the 369-byte
resend, tray mode.

**2026-11-18 (session 78e7f30f): v0.28.0: drawing wave 6** (docs/DRAWING_WAVE6_CONTRACT.md,
every part built). Clip masks on layers and groups; pictures placed, scaled and painted over in
paint layers; map lettering (nine bundled Noto faces, halos, tracking, text on a path); symbols
and scatter (Make Symbol, Edit Symbol, the Stamp on Shift+S, Scatter in Shape, MCP `add_symbol`
and `scatter`: 25,000 trees in about 400 KB); soft edges (`feather` on filled elements and
layers, `blur` on layers, cached, baked by Flatten and Merge, `feGaussianBlur` in SVG). Open: a
paint layer holding one picture stretched over a county-sized canvas takes 6-9 s a zoom step
(the picture is decoded again each step; the picture cache's 4 s idle trim is shorter than the
step), `export_canvas` 62 s there; zoom-to-fit sometimes leaves the selection handles and zoom
label behind; `relay.rs` `a_twenty_megabyte_document...` timed out once under a loaded full
run (5 s alone). Still open from before: Will's edits, the 369-byte resend, tray mode.

**2026-11-18 (session 78e7f30f): v0.27.0: no size stops a store from syncing**
(docs/SYNC_LIMITS_CONTRACT.md, built). Vault logs compact by size (past twice the last
snapshot, at least 1 MiB) besides every 200 appends; anything over 8 MiB of plaintext goes in
sealed parts (`VaultPart`, servers that say `parts: true`); fetches are paged under the relay's
16 MiB message; a document held back is listed (`waiting`) on the store row ("1 note waiting"),
in Properties and in the MCP. An old reader stops at parts and misapplies nothing. Open: Will's
edits to "Shared Pimble Notes" (Personal, share "Shared with Will") never reached Joe's twin;
ask Will for Help > About, the store row's badge and his "Vault link" log lines. Joe's own link
re-sends the same 369-byte update after restarts (look into it). Next: drawing wave 6 (Joe
decided all recommendations: docs/DRAWING_WAVE6_CONTRACT.md), clip masks first; tray mode
offered to Joe.

**2026-11-18 (session 78e7f30f): v0.26.2: large canvases.** `syncNodes` answers by bytes
(`max_bytes`, `deferred`), so no document locks a store for new clients; a single document too
big for one message is named with a sentence. Flatten, Merge Down and Merge Group work in tiles
(about 1,024 units, one blob each, one undo; `flatten_layer` takes `scale`). Memory: the tile
cache keeps its budget during a draw, the picture cache keeps 512 MB, freed heap goes back to
the system (painting peak 3.9 GB -> 1.76 GB). MCP: `get_canvas` `layer`/`offset`/`limit` and
sizes, `get_elements`, `export_canvas`, `copy_elements`, `copy_layer`, an 8 MB warning. Open: a
coarse paint-tile level for far zoom-outs; the sync design (compaction by size, snapshots in
parts, a document that cannot sync said in the app); the wave 6 contract for Joe; a tray mode
so sync runs with the window closed (offered to Joe).

**2026-11-18 (session 78e7f30f): v0.26.1, emergency: Personal stopped syncing.** The relay
twin's encrypted log for "County map (illustrated)" (4.9 MB) hit the vault's 64 MiB log limit;
its snapshot was refused at the 4 MiB blob limit; and the vault link took "snapshot required"
for a lost connection and dropped every document, retrying every 32 s, so nothing in Personal
synced (Will's edits) and the relay stopped announcing it (gone on the web). Fixed: the vault's
limits are runaway guards only (256 MiB a blob, 1 GiB a log), the link snapshots and retries on
-32006 and leaves only that document waiting, the 3 MiB catch-up skip is 200 MiB, and the RPC
message caps (jsonrpsee's 10 MB) are `pimble_rpc::MAX_MESSAGE_BYTES` (512 MiB) on the server and
the native client. Next: the real design (logs compacted by size, snapshots in parts, a
document that cannot sync said in the app), merged with the "Large canvases" batch.

**2026-11-18 (session 78e7f30f): v0.26.0: the MCP for large notes, from the Braynard sessions'
feedback.** `get_node` takes `section` (a heading or heading path), `outline: true` and
`blocks`, and warns over 15,000 characters; search hits carry `in: <heading path>`, exact
title and heading matches rank first (the index schema changed: every store's index rebuilds
once at open), and an unscoped search puts the store the MCP process last worked in first
(Joe's option a); `split_note`. The probe no longer calls a server that drops mid-handover
"from before 0.12.2" (only "method not found" is), and retries. Next: Batch 1 of the map
session's list (a 25,000-stroke canvas made a store unloadable for new clients: the 10 MB RPC
cap; tiled Flatten; `get_canvas` by layer and paging; full geometry reads; copying layers
across canvases; size readouts; the 3 GB memory peak), then a wave 6 contract for Joe (clip
masks, stamp brushes and symbols, soft edges, map lettering, pictures into paint layers).

**2026-11-17 (session 78e7f30f): v0.25.1**: the highlighter on bare canvas paints into a
normal "Highlights" layer at 40% opacity (multiply smeared dark on the dark theme); over a
picture it stays multiply (docs/DRAWING_CONTRACT.md decision 10).

**2026-11-17 (session 78e7f30f): v0.25.0 released from `master`: the drawing plan is finished.**
docs/DRAWING_CONTRACT.md waves 3-5 and "Loose ends closed": combining (linesweeper), gradients,
flip, SVG in; paint layers (ops as `paint:<id>` keys, brush engine and presets, 256 px tiles
with memory and disk caches), Brush, Highlighter, Eraser, Eyedropper; Fill, Smudge, Blur,
rectangle and lasso paint selections, Flatten, Merge Down across kinds; Outline Stroke,
multi-element Direct select, miter and dash controls. Letters: Rectangle U, Polygon Y, Line
Shift+W, Numbered step J, Highlighter Shift+B, Blur Shift+R. Hand-tested in the browser on the
local stack (encrypted store). Open for Joe: wave 4 defaults (highlighter always multiply,
markup hides Highlights, caches 256 MB / 512 MB), wave 5 questions (sample all layers, merging
hidden layers, fill reach, defaults), Pencil pressure widths. Tilt needs a rinch pointer field.

**2026-11-16 (session 78e7f30f): v0.24.0 released from `master`: drawing wave 2, paths.**
docs/DRAWING_CONTRACT.md "Built in wave 2 (model)" and "(UI)": the `path` element (SVG `d`
in and out of the MCP), Bezier fitting, live shapes (rect radius, polygon, star) that turn
into a path when a point is edited, stroke caps, joins, miter and dash patterns. Tools: Pen
(P), Direct select (A), Pencil (N, today's pen, fitted on release), Polygon (G), Star (K);
Arrow moved to W, Numbered step to I. Not tried by hand in the browser yet. Not built:
multi-element direct select, point snapping, miter and custom-dash controls, pressure on
fitted strokes. Next: wave 3 (combining, gradients, flip, SVG in) after its boolean spike.

**2026-11-14 (session 78e7f30f): v0.23.0 released from `master`: drawing wave 1.** The
canvas tab is redesigned (docs/DRAWING_CONTRACT.md section 4, "Built in wave 1 (UI)"):
floating tool rail with flyouts, a context bar of picker buttons, the color well, folding
panels, the zoom corner; the app toolbar dims for a canvas. Layers have a kind (vector,
paint, group), a blend mode and a parent: groups nest, hide and lock what they hold, and
fold in the rebuilt Layers panel ("Built in wave 1 (model)"). Layer opacity now fades the
layer as a whole. Next: wave 2, paths (Pen, Direct select, Pencil, live shapes, fill and
stroke detail). `a_subtree_transplanted_between_shares_is_readable_at_every_planted_node`
can time out under load; it passes alone.

**2026-11-14 (session 78e7f30f): v0.22.9 released from `master`; rinch `main` a83aaa43 in all
three locks.** The note scroll thumb can be grabbed (rinch #2681: the scrollbar search went
through the `display: contents` pane slot). Explorer: store rows drag to reorder (the order
is the window's), and below an expanded row the pointer's column picks inside or outside
with the drop line showing which (branch `tree-drops-stores`, docs/TREE_CONTRACT.md). Next:
docs/DRAWING_CONTRACT.md (vector and paint tools, layer groups, the floating canvas UI;
Joe's decisions of 2026-11-14), wave 1 starting with a mockup he saw in chat. rinch #2691
(a scrollbar under a popover takes no press) in review. `sharing_against_the_real_accounts_service`
can fail under load when rhypedb-server takes over 15 s to start; it passes alone.

**2026-11-14 (session 78e7f30f): v0.22.8 released from `master`; rinch `main` 78528484 in all
three locks.** The selection shows over code blocks, inline code, highlights and table
headers (rinch #2670, #2673). Canvases in text redraw on completion (`text_boards::pump`,
`plan_renders`: at once, one render at a time per source, at most every 100 ms), no
debounce flag that a dropped timer could leave set: the cause of Joe's Testing Doc canvas
showing a share member's agent's strokes only in the canvas view. Open: the note scroll
thumb (rinch #2681, the `display: contents` pane slot); explorer drops (session).

**2026-11-14 (session 78e7f30f): v0.22.7 released from `master`.** Other people's carets are
clipped to the text's box (a caret beside a picture, as tall as it, stood over the strip,
toolbar and status bar); the canvas-in-text redraw timer is armed unowned. Open: a share
member's agent edit to a canvas did not show in Joe's note (the server path is proven by
`relay.rs` `a_members_canvas_edit_reaches_the_owners_copy...`; not reproduced in the app on one
machine); the note scroll thumb cannot be grabbed (sent to rinch); explorer drags (session).

**2026-11-13 (session 78e7f30f): v0.22.6 released from `master` (hosted server first, jkbase
v60).** Pictures in encrypted stores in the browser and from imports (images waves 4 and 5);
a half-sent picture finished by whoever holds it whole; a canvas in text draws when its
picture arrives (it stayed a 1 px placeholder until the note was edited).

**2026-11-13 (session 78e7f30f): v0.22.4 released from `master`: a log on Windows.**
`%LOCALAPPDATA%\pimble\logs\pimble.log` (the last run's as `pimble.previous.log`), since
the window program has no console; a command that fails with an error the window shows
is logged with what it asked (`commands::process_command`). Open: Nico's window keeps
showing "Node not found"; read his log after he updates (nico-top, read-only, error lines).

**2026-11-13: pictures replicate (docs/IMAGES_CONTRACT.md waves 2 and 3), released in
v0.22.5 (hosted server deployed first, jkbase v58).** An open note or canvas asks again
for a missing picture on a timer (2 s doubling to a minute). Waves 4 and 5 (the browser,
imports), the half-sent fix and a canvas-in-text redraw fix follow on branch
`claude/exciting-wu-75d655`. Joe's report: a picture on a canvas
in a shared node reached the other side as a canvas with no picture.
- A document's pictures are `NodeDoc::pictures()`: text image atoms and any
  `pimble-blob:` string under `data` (canvas elements). `crate::pictures` in the server: a
  per-state-vector cache of them, and a copier beside every link connection that copies
  what either side lacks, after the reconcile and 400 ms after any change.
- Plain links: `haveBlobs`/`getBlob`/`putBlob { copy_of }`. A share's member reads a blob a
  document in its reach names (tombstones too). A transplant copies and renames them.
- Encrypted: a picture is a vault document `blob-<id>` in 2 MiB chunks under its own data
  key; never listed to old clients (`vaultListDocs { blobs }`) and never announced. Share
  upkeep wraps it under each share's key and publishes it (`addScopeBlobs`); a member's
  upload joins their scope. The relay needed nothing.
- Tests: `tests/pictures.rs`, `tests/share_pictures.rs`, the relay test, `blobs.rs`;
  the full server suite is green. The local-stack walk-through passed, in carol's desktop
  app too.
- A half-sent picture is finished by whichever device holds it whole when it next connects.
- Wave 4: the browser puts and shows pictures in encrypted stores (`VaultClient::put_picture`
  / `get_picture`). Wave 5: RTF, Scrivener and Word imports bring PNG/JPEG (and Word's
  GIF/WebP) pictures in as canvases in the text (`BackendCommand::StorePicture`); the MCP's
  `attach_image` is `insert_canvas`/`create_canvas` with a picture file, already built.
- Browser walk-through on the local stack (Chromium, a share's editor of an encrypted
  store): the owner's canvas drew; pictures put with "Insert Canvas from Picture..." reached
  the owner byte for byte and drew in the note at once and after a reload. It found a bug
  in every kind of store: a canvas in text whose picture was not held when first drawn stayed
  a 1-pixel placeholder until the note was edited (`BlobLoaded` now calls
  `text_boards::picture_arrived`).
- Open: an open note learns of an arrived picture only by asking again on its timer; the browser
  refetches pictures after a reload; `\NeXTGraphic`/`.rtfd` and metafile pictures are not
  imported. See IMAGES_CONTRACT "Left after waves 2 to 5".
  Deploy the hosted server (and the accounts service is unchanged) before or with the
  desktop release: a new desktop against an old hosted server cannot upload a picture (the
  old server cannot read a `blob-` document id) and keeps retrying on its backoff. An older
  desktop against the new server ignores pictures, which is safe, but sends none.

**2026-11-13 (session 78e7f30f): v0.22.3 released from `master`.**
- **Paragraph spacing per note** (docs/PARAGRAPHS_CONTRACT.md): compact unless a note
  says spaced; a new node copies its parent's (`Tree::add_node`), so a store's root is
  its default; Edit > "Compact Paragraphs" and an Appearance row; imports are spaced.
- **Windows:** `pimble.exe` carries Pimble's icon (`build.rs`, winresource); after
  adding an agent to Claude Desktop the app says to quit it from the tray (closing its
  window leaves it running, and it reads its config only at start).
- Open: the selection is invisible inside code blocks, inline code, highlights and
  table header cells (rinch paints it under opaque block backgrounds); the rinch
  session is fixing it, then move the pin and release.

**2026-11-13 (session 78e7f30f): v0.22.2 released from `master`: Windows fixes.** (v0.22.1
was tagged but its Release run failed: Rust 1.100 links `crt1-reactor.o` into a wasip1
plugin, and the SDK's own `_initialize` collided; `export!` defines it only before 1.100.) A
Windows user reported no File/Edit/View menu and a console window beside the app.
- **Menu bar on Windows:** a borderless window there got a native Win32 menu, which a
  borderless window never shows. rinch#2642 (on main at c5e02314, all three locks) draws
  the bar in the title bar as on Linux. Checked on nico-top (Windows 11), isolated (its own
  port, a scratch profile through a test build of dirs-sys): File/Account/Edit/View/Help
  in the title bar, menus open.
- **No console window:** `pimble.exe` is a GUI-subsystem program; `--install`, `--help` and
  argument errors attach to the parent terminal's console (`main.rs`).
- Also in this release: rinch#2619 (discarded nodes freed), #2624 (long notes laid out
  only where seen), #2613 (a press on a scrollbar over draggable content).
- Flaky under a full release run, both green alone 5/5: `vault_link`
  `restarting_a_server_resumes...` (an IO NotFound at `stop`) and `pimble-api`
  `a_query_metanode_finds...` (Order::Modified ties).

**2026-11-12 (session 78e7f30f): v0.22.0 released from `master`: the window's memory
growth fixed.** Joe's window reached 5 GB while an agent wrote notes: every note
rebuilt every explorer row (about 500 DOM nodes each, mostly an eager context menu), and
rinch never frees a discarded node (rinch#723). Fixed by:
- **One explorer menu** (`ExplorerMenu` in `app/row_menu.rs`, `explorer_menu` in `app/explorer_menu.rs`): a right press on a
  row aims it; one signal per flag, written only on change.
- **rinch#2573** (on rinch main since 758adc72, with #2549, the scrollbar over an editor):
  a change under a tree row redraws that row's list only. All three locks pin 758adc72.
- **Search results**: a keyed list with live row text (201 -> 0 nodes for "note" -> "notes").
- **Long notes** (measured, not fixed; rinch editor): a 180k-word note takes ~560 ms of
  layout in one frame to open, ~17 ms per keystroke, and +95-120 MB per open that is never
  freed until #723 PR 2 lands; a 30k-word note is fine.
- **One embedding model per process** (`pimble_search::embed`), rhypedb fed plain vectors;
  rhypedb at 32a5b87. Indexes rebuild once on the schema change.
- Measured, three stores, an agent making 150 notes: 0.21.2 558 MB -> 3,757 MB; this branch
  534 MB -> 554 MB. DOM nodes per agent-made note 3,773 -> 43 (`scripts/perf`, a node
  counter added to a scratch rinch).
- Open: rinch#723 PR 2 (free discarded nodes; proposed as its own session); a menu switching
  between store and node rows rebuilds that kind's items (about 240 nodes, right-click only).

**2026-11-10 (session 78e7f30f): v0.21.2 released from `master`; rinch `main` b969d01a in
all three locks.**
- **Header:** the search is a field in the header band, which shares one height
  (`--pimble-header-height`) and color with the toolbar, so one line runs under both. A
  pane alone has no focus strip; in a split view the focused pane shows a short accent
  pad centered on its top edge (docs/SPLIT_VIEW_CONTRACT.md).
- **rinch:** the debug interface is off unless the app starts with `RINCH_DEBUG=1`, and
  a client needs the discovery file's token (#2481; `scripts/perf/rd.py` sends it);
  Renderer::Auto declines a software GPU adapter (#2436); system fonts scanned once per
  process (#2467); layout fixes.

**2026-11-10 (session 78e7f30f): v0.21.1 released from `master`.**
- **Explorer:** a metanode with no icon of its own shows its viewer's (a note turned into a
  kanban by `set_metanode` or "Show as ..." looks like one made with New > Kanban;
  docs/METANODES_CONTRACT.md).
- **Restart to update** works after an install replaced the running binary (Linux names
  it "pimble (deleted)"), and a version already installed in place is offered on the bar
  with nothing downloaded (docs/UPDATE_CONTRACT.md). Checked in a scratch install.

**2026-11-10 (session 78e7f30f): v0.21.0 released from branch `agent-guides`, merged into
`master`; rinch `main` b0da1607 in all three locks (root, `web/`, `plugins/`).**
- **Viewer guides and plugin tools** (docs/AGENT_GUIDES_CONTRACT.md): plugins embed a
  guide that tells an agent what their viewers read and take, and can run checks and tools
  for an agent headlessly. The MCP has `list_viewers`, `get_viewer_settings`,
  `set_viewer_settings` and `call_plugin_tool`, and checks settings and fields with the
  plugin before writing them.
- **Timeline 0.1.1** (kanban and todo list 0.1.1 carry their guides): `check_field`,
  `read_date` and `outline` for agents. Two blind trials fixed a day/year swap in
  invented calendars. Dates are checked in the calendar's own terms, with the Gregorian
  only where the timeline shows it (section 11).
- **rinch:** subpixel (LCD) text and grayscale by the OS's settings, font fallback and
  fontconfig substitutes as Chrome takes them, drawn faux bold and italic, a shared glyph
  atlas, and table, float and image-layout fixes. Smooth wheel scrolling was already in
  0.20.

Open:
- joeleaver/rinch#2310 (`focus_current_window`) is still open. When it merges, switch
  `app::bring_to_front` to it.
- Windows link registration has not been tried on a real machine.
- The pimble-mcp test binary crashed with SIGSEGV once, after all 35 tests passed, as it
  exited (the release test run, 2026-11-10); the rerun passed. Likely teardown of a
  background thread; look if it comes back.

**2026-11-06 (session 78e7f30f): v0.20.0 released from branch `settings`, merged into
`master`; rinch `main` 8bfa6c42 in all three locks (root, `web/`, `plugins/`).**
- **Status bar:** "This computer" and "Pimble Cloud", each showing its real state
  (`subscribeCloudConnection`). The owner's store row has no "shared from here" badge.
- **Settings** (File > Settings..., Ctrl+,; docs/SETTINGS_CONTRACT.md): General, Keyboard,
  Account, Shares, Plugins, AI Agents and Updates. Plugin changes take effect at once on
  the desktop.
- **Edit menu:** Insert ▸ and New ▸ match the toolbar and the row menu. Focus Search is
  Ctrl+Shift+F.
- **Split Note at Caret (Ctrl+K) and Join Note Below (Ctrl+M):** docs/SPLIT_CONTRACT.md.
  Their shortcuts are set in Settings > Keyboard.
- **Plugin library, all four waves** (SETTINGS_CONTRACT sections 10 to 12):
  - CI publishes the kanban, todo list and timeline plugins, signed.
  - The accounts service serves them at `/api/v1/plugins`.
  - Settings > Plugins installs and verifies them, and updates them on their own.
  - `site/plugins.html` lists them.
  - `pimble:` links open in Pimble from outside, through OS registration and
    `openInApp`.

Open:
- The first install signed with the real key happens against this release: check
  `/api/v1/plugins` on pimble.app and an Install in the installed app.
- joeleaver/rinch#2310 (`focus_current_window`) is open. When it merges, switch
  `app::bring_to_front` to it.
- Windows link registration has not been tried on a real machine.

**2026-11-05 (session 78e7f30f): v0.19.0 released with three plugin pieces since v0.18.1,
each merged into `master` from its own branch:**
- **Kanban open beside** (`open-beside`, plugin ABI 6): a card opens in a pane beside the
  board, which keeps the focus; no buttons on the board.
- **Todo list** (`todo-list`, `plugins/todo-viewer`, docs/TODO_CONTRACT.md): a subtree as
  a checklist.
- **Timeline** (`timeline`, `plugins/timeline-viewer`, docs/TIMELINE_CONTRACT.md, all
  four waves): nodes on a line of time by their fields; calendars as data, invented ones
  made up in a calendar node's form; drags; several calendars lined up; rough dates;
  presence on bars. One change outside the plugin: `NodeDoc::edit_data` (pimble-crdt),
  a general edit of one place inside a node's data.

Joe has not judged the timeline's calendar shape (contract section 3, built as proposed)
and has not seen the timeline in the browser; both are open. Plugins are not in the
packages: `scripts/plugins/install.sh` installs all three.

**2026-11-04 (session b7ec70bd): v0.18.1 released (release commit 7fc903a), deployed (jkbase
v47) and installed here, with the kanban plugin; rinch `main` c69c65ec in all three locks
(root, `web/`, `plugins/`).** `master` = `origin/master`, clean. Eleven releases in two days
(v0.16.0 to v0.18.1, jkbase v40 to v47); no accounts-DB backup was taken before these
deploys (none changed the accounts schema). The branch `api` was merged into `master`
(fast-forward) at v0.16.0 and is no longer worked on.

What was built, in order (each has its contract; "Built" sections at their ends say what,
where, tests, and what was checked in the app):

1. **The internal API refactor** (docs/API_CONTRACT.md waves 0-5): `pimble-api` (one
   `Pimble` used by the desktop, the web app, the MCP and plugins), `pimble_core::plan`,
   one write path, held documents. Shipped in v0.16.0.
2. **Metanodes** (docs/METANODES_CONTRACT.md): a node with `metanode:viewer` and
   `metanode:source` keys. **The user-facing word is "Metanode"** (Joe, 2026-11-04: never
   "Smart List"); memory has it.
3. **Plugins** (docs/PLUGINS_CONTRACT.md): wasm32-wasip1 guests, wasmtime on the desktop,
   the page's WebAssembly in the browser, ABI **5** (`Props::remembered` and
   `HostRequest::Remember`: a viewer's look kept per device in `views.rs`). Approvals are
   per store; the app asks for the stores a metanode's mounts reach.
4. **Kanban** (docs/KANBAN_CONTRACT.md, plugin in `plugins/kanban-viewer`): columns are
   children, cards grandchildren, order is priority; sub-kanbans (and mounted kanbans)
   are **lanes**; one shared header row when lanes agree; lanes collapse, minimize,
   expand; columns fold by name; Done never taller than its row; "Add card" on hover;
   drags with the card's picture under the pointer and a gap (rinch #2154,
   `SortPreview::Snapshot` because rinch's element copy loses a plugin's look across the
   host; the browser has no snapshot so it shows only the gap). Install the plugin with
   `scripts/plugins/install.sh` after a release (it is not in the packages).
5. **Menus** (docs/MENUS_CONTRACT.md): one New list (`crate::creating`) for "+", the row
   menus (New ▸) and File > New ▸; "+" makes beside the selected row; Copy (link + node for
   mounting), Cut, one Paste that chooses (`crate::pasting`); Ctrl+V a straight paste;
   submenus New ▸, Mount ▸, Sync ▸ (rinch #2214); no "Show as Outline"/"Show as Kanban"
   (Joe: a metanode is made by a recipe; the MCP's `set_metanode` changes one).
6. **Query metanodes** (docs/QUERY_METANODES_CONTRACT.md): New ▸ Metanode; own children
   plus found nodes (tag, no tag, text, field, links to, type; within; order; limit),
   evaluated over held documents, never stored; found rows violet with an arrow, their
   place unchangeable (greyed with a sentence); the pane shows the setup. MCP
   `set_metanode`/`get_metanode` take and show queries.
7. **Properties panel** (docs/PROPERTIES_CONTRACT.md): right of the panes, follows the
   focused pane, View > Properties / Alt+Enter, closed at first; tags (chips with
   suggestions), fields (replaces the fields band), Lives in, Shown in, Links here (new
   `backlinks` RPC), Rows pointing here (shared with the MCP), Created/Changed. Tags left
   the Appearance dialog.
8. **Fixes**: a move between stores now keeps a node's fields and metanode keys
   (`CuttingNode`), a mount row opens the node it mounts, a draggable's child gets its own
   click in the browser (rinch #2134), a new node's rename starts empty.

**Open, in Joe's priority as far as known:**
- **Wave 4 checks of Properties and query metanodes** were never run: the browser, an
  encrypted store, a read-only share, a node through a mount (Properties), a colored
  metanode's violet dot, Alt+Shift moves and Ctrl+X on a found row.
- **Known limits** (in the contracts): text matching is a per-word substring, not stemmed;
  every query re-read walks the store (fine at Joe's sizes; index it if a store grows);
  "Links here" misses links from other stores (each store's index knows its own); "Found
  by ..." in Lives in comes from the explorer and is missing after a restart; a kanban's
  card ghost is absent in the browser.
- **Kanban not built**: one shared header row's "Rename in every lane" is built, but
  dragging a lane to reorder it, the milestone party (plugins cannot animate), tag filters,
  drops onto a folded column.
- **Joe's real data**: Personal/Kanban has the mounted Apex Kanban as a lane; Apex/Apex
  Kanban was restored to a kanban through the MCP after the move-between-stores bug.

**How to work here** (all in memory and CLAUDE.md; the ones that bit this session):
- ONE heavy cargo job at a time on this machine (other projects build too; load 40-60 is
  normal): every cargo command through `CARGO_BUILD_JOBS=6 scripts/guarded.sh cargo ... --release`; never the whole
  workspace suite except before a big release.
- Check UI in the release desktop app isolated from Joe's: the scratch environment of this
  session was `/tmp/claude-1000/-home-joe-dev-pimble/b7ec70bd-7c99-4bc0-bd8c-ff39695a2ced/scratchpad/desk`
  (`start-app.sh` on port 7473 with scratch XDG dirs, `drive.py` over rinch's debug port via
  `scripts/perf/rd.py`; `key_press` needs `shift`, `ctrl` and `alt`; menus open on hover
  after 400 ms, so move the pointer in steps; the first click after a menu closes is
  swallowed). Recreate it from `scripts/perf/README.md` if /tmp was cleared.
- Releases: Windows check (`cargo xwin check -p pimble-app -p pimble-mcp --release
  --target x86_64-pc-windows-msvc`), bump `Cargo.toml` and `web/Cargo.toml`,
  `cargo update -w` in `plugins/`, tag, push, `git push jkbase`, then
  `tools/install-release.sh` and `scripts/plugins/install.sh`.
- rinch work goes to the peer session "Rinch master session" (SendMessage by that name; the
  socket address changes when it restarts). It merges through batches and tells this
  session when a PR is on main; then move all three locks to the same revision
  (`cargo update rinch rinch-tabler-icons rinch-editor-core`; `--precise <sha>` in `web/`
  and `plugins/`) and keep root and `web/` on the same wasm-bindgen.
- Joe's words for things are decisions: "Metanode", "Properties", "canvas" (code: board).


**2026-11-02: v0.15.1 released (release commit 490cbaa), deployed (jkbase v39; backup
`bkp_1793634527332_f7581ddf58f5fea8`) and installed here: rinch `main` 2d1f11a0.** A
rinch-only release: 332 rinch commits past v0.15.0's 6c2bedc0 (element ids are u64,
a7e519c; Vello frames no longer block the main thread, #2071; nothing hidden reaches
Vello; scroll into view moves every scrolling ancestor; Page Up/Down move the editor's
caret; element `onwheel`; every SVG stroke property). Still not in rinch: setting an
element's scroll from the app, file drags over a `RenderSurface`. Checked: 1151 tests, the
web build, the Windows check of `pimble-app` and `pimble-mcp`, and the isolated app on
Vulkan (port 7494, a store copy: search, the long note, typing, Page Down, wheel scroll,
a clean close). Branch `rinch-main` is merged into `master`.

**2026-10-29: v0.15.0 released (release commit e93a32b), deployed (jkbase v38; backup
`bkp_1793312298113_d1c1a2c37eed3dfa`) and installed here: canvas tools for the MCP and canvas meaning.**
1151 tests, the web and Windows builds checked before tagging.
Joe: "We need MCP tools for everything." Eleven tools (`get_canvas`, `render_canvas`,
`create_canvas`, `insert_canvas`, `add_elements`, `update_elements`, `delete_elements`,
`add_layer`, `update_layer`, `delete_layer`, `set_canvas`) in
`crates/pimble-mcp/src/tools/canvas_tools.rs`, and Markdown going in now accepts Pimble's
own pictures (`#canvas=<id>`), so rewriting a note no longer drops or refuses its pictures.
docs/MCP_CONTRACT.md "Canvases". Checked: tests, and every tool driven over stdio on a
store copy (port 7474, scratch agent), renders looked at. Then, from sketching a floor
plan and a game level through it: renderer fixes (callout pointer winding, text
descenders clipped, a pen with a fill is a filled shape), smooth/closed strokes and
centered labels in the MCP, and **meaning** (Joe: a free note and named fields on both
elements and layers, never put on a legend by itself; docs/IMAGE_MARKUP_CONTRACT.md
"Meaning"), with a Meaning section in the app's canvas panel. Checked in an isolated app
over the debug port (`scripts/perf/rd.py`): the agent's canvas opens, the section shows an
element's or layer's meaning, typing a note and adding a field reach the document.
Open, found while sketching: a canvas's colors do not follow the theme (near-black walls
vanish on the dark canvas); no arc, dimension or line-cap tools; labels have no halo; the
style panel cannot yet set a pen's fill or smooth a stroke.

**2026-10-25: v0.14.0 released, deployed (jkbase v36) and installed here (tag `v0.14.0`, release commit 79520e3; backup
`bkp_1792941339823_f4d20995a78a9314` before the deploy).** It brings:
- **Each client remembers how things looked** (branch `remember-views`, merged; Joe,
  2026-10-23: per device, everything): the explorer's expanded rows, the place in every text
  node (selection and first line in view) and every canvas's camera, in
  `<data dir>/pimble/views.json` (`localStorage` `pimble.views` in the browser;
  `crates/pimble-app/src/views.rs`). Text places left the personal document, which empties
  what earlier versions wrote there (`Personal::drop_places`). docs/DISCUSSIONS_CONTRACT.md
  section 8b.
- **The window** opens at its saved size and place, maximized if it was (`state.json`
  `window`); on Wayland only the size and maximized state (no position exists there).
- **Canvases** (branch `canvas`, merged): boards are "canvas" in the interface only (the
  code and storage keep `board`); there is no image node; pictures in text are canvases
  from the start; Insert Image... and Insert Canvas...; Markdown writes `#canvas=<id>`.
  docs/CANVAS_CONTRACT.md.

**2026-10-28: rinch back on `main`** (6c2bedc0, batch #1967, with #1884 merged; branch
`rinch-main`). Pimble has no `[patch.crates-io]` block any more: rinch carries its own wgpu
30 + Vello 0.11 and a pinned winit fork (#1960, #1965). The window state now keeps
`monitor` (`WindowRestore::monitor`, passed back as `WindowProps::monitor` with a place),
which tells monitors of different scales apart; `None` on Wayland. rinch's
`window-restore` branch was then deleted (Joe accepted it): `v0.14.0` no longer rebuilds
from source as tagged. To rebuild it, point its rinch dependencies at `rev = "620bc231"`
(the branch's last head, all of it on rinch main) instead of the branch. Checked: 1137 tests, the web and Windows builds, and the isolated desktop app on the
GPU (Vulkan) with views and the window restored. **Released as v0.14.1** (release commit
79e18fa), deployed (jkbase v37; backup `bkp_1793214273715_e44c1b2d874d82eb`) and installed
here.

A push named `git push jkbase master` (instead of plain `git push jkbase`, whose refspec is
`HEAD:refs/heads/main`) created a `master` branch on the jkbase remote on 2026-10-25. It
deploys nothing, and jkbase refuses to delete it (the bare repository's HEAD names it).
Deploy with plain `git push jkbase`.

Not kept per device yet (rinch has no way to set an element's scroll from the app): a
sheet's selected cell and scroll, a discussion node's scroll, the explorer's own scroll.
Next big feature under discussion: diagrams as canvas features (shape library, routed
connectors, snapping, one-shot auto-layout); charts and timelines as views of data in
sheets or node fields, never canvas geometry.

**2026-10-23, latest: Joe's slow desktop start, branch `faster-start` (pushed, not merged;
Joe: no release for it yet).** Joe sees his stores take "many seconds" to load at times,
with only "Personal" shown at first; he suspects it happens when the server was also shut
down and the app has to open everything. Not reproduced: on his real stores (`Personal`,
relayed, 34 nodes; `Family Management`, plain, 635 nodes, both in Dropbox) three cold
starts with no server running took about 1.6 s (0.13.1), 1.0 s (`faster-start`) and
0.45 s to open both stores with the app, the model and the stores evicted from the page
cache. The method: `timeline` (screenshots every 0.5 s over the debug port,
`scripts/perf/rd.py ... close_app` to quit cleanly) and `posix_fadvise(DONTNEED)` to
evict files; never touch Joe's running app without asking.

What `faster-start` has:
- 17a3839: `GetPeople`, `CloudListShares` and the Shares dialog's writes run beside the
  app's one-at-a-time command loop (`commands.rs` `answer_later`); `cloudPeople` answers
  `people.json` at once and refreshes behind it (`PeopleChanged` follows a change); the
  accounts-service HTTP client is reused per tokio runtime (`cloud.rs` `client()`).
  Before, opening a relayed or encrypted store made the loop wait on several round trips
  to pimble.app (about 0.3 s each, a TLS handshake each).
- 2ff7ecc: every run logs to `<data dir>/pimble/logs/pimble.log` (the run before kept as
  `pimble.log.1`): server found, started or handed over, each store opening, rows loading.
  The next time Joe sees a slow start, read that file first.

The leading suspect, not caught: 19 `pimble-mcp` processes were running (one per Claude
session that loaded the Pimble tools), every one on a binary replaced by later updates,
so older versions. With the app closed, the first AI tool call starts an older server on
7462 that opens Joe's stores; the next app launch asks it to hand over and waits
(`crates/pimble-server/src/local.rs` `probe`/`connect_or_start`). Possible follow-ups:
an old `pimble-mcp` noticing its binary was replaced and exiting, or never starting a
server older than the installed app.
Still waiting on the network at start, unchanged: `SyncPersonal` (the personal
document); left serial because two syncs at once could race.

**2026-10-23: v0.13.0 released, deployed (jkbase v34) and installed here** (release
commit be02abd, tag `v0.13.0`, rinch `main` 2dbec067 in both locks; backup
`bkp_1792718932955_7f80163a2c514082` before the deploy, which added `ShareName` and
`User.display_name` to the accounts schema). It brings presence (docs/PRESENCE_CONTRACT.md,
waves 0-5: names per share with no emails between members, who is here, carets and
selections in text, pointers on boards, follow, agents), the explorer rework (tree waves
1-3) and columns that drag like rows. 1128 tests passed; Windows checked with `cargo xwin`
for `pimble-app` and `pimble-mcp`; a right-click near the bottom of the window opened
whole with the new rinch. After the deploy: the site, `/app/`, health, JWKS and releases
answer 200; `/rpc`, `/api/v1/me` and `/api/v1/me/shares` answer 401; the hosted server
opened its three stores and a relay tunnel reconnected. Branch `presence` is merged.
What is left of presence is the "Gaps" lists in the contract's "Built in wave N" sections.

**2026-10-23: v0.13.1 released, deployed (jkbase v35) and installed here** (release commit
1b306db; backup `bkp_1792775703839_e1bbc9f406d1df0c`). It is the rinch move to `main`
cbf6655b, coordinated with the Rinch session: dropdowns stay inside the window (#1764),
inline padding takes room on its line (#1426), an ellipsis keeps inline styling (#1100),
inline code split by another mark is one pill (#1833). Sheet link pills (`.pimble-sheet__chip`)
are plain inline spans again: a pill too long for its cell is clipped with the "…" inside.
The flip of a dropdown at a window edge was not exercised (Wayland: no scripted resize).
Known in rinch: pills sit about 3 px higher than in Chrome (no line strut, #1463 family); a
click past an ellipsis can still hit a hidden chip (#1864); RTL caret at a padded edge
(#1835).

**2026-10-22, latest: presence is complete, all six waves built on branch `presence`.**
Wave 5 (agents) is built and checked: `pimble-mcp` publishes a frame after every tool call
that reads or writes a node (one session per node, `agent:{id}:{node}`, 15 s, no
heartbeat), with its caret at the end of what it wrote (`NodeDoc::sticky_after_change`);
the app shows an agent with a robot on the pane pill, the caret flag and the tree row,
names it "Claude, an AI agent in <client app>", and never offers to follow it. See "Built
in wave 5" in docs/PRESENCE_CONTRACT.md. 1128 workspace tests pass; the web build checks.
**Next: merge `presence` and cut a release** (with the deploy, per Decisions 7: the
accounts service change ships with it).

**2026-10-22, later: presence started, branch `presence` (not merged, nothing pushed).**
docs/PRESENCE_CONTRACT.md has Joe's answers:
- everything shows: open notes, carets, board pointers, follow;
- every remote tier;
- agents present;
- no opt-out;
- a name per share, and members never see each other's emails.

Waves 0 (names), 1 (transport, who is here: pane initials, tree dots, through every
link, sealed on encrypted ones), 2 (other people's carets and selections in text), 3
(other people's pointers and selections on boards) and 4 (follow) are built and checked
on the local stack. See "Built in wave 0..4" at the end of the contract.
- Wave 4 needed no rinch change. `viewport_top` is found by searching caret rectangles
  (`presence/text.rs` `first_in_view`: over the textblocks, then inside the one at the
  top), since rinch has no point hit-test. Following lives in `presence/follow.rs`:
  `step` judges where the leader is, a following pane opens their document through
  `link_open` and scrolls with `scroll_into_view_aligned(.., Fraction(0.0))` or takes
  their board viewport, and a press, key, local edit, hand scroll, Stop or another
  document in the pane stops it.
- Wave 3 needed no rinch change. `BoardPresence` (pointer, selection, viewport, and the
  picture's board id for markup in text) rides in the same body, coalesced with the text
  part (`presence::moved`). Arrows and outlines are drawn over the surface like the
  discussion pins (`boards::draw_others`, `presence/board.rs`).
- Wave 2 needed no rinch change. A caret is drawn at `caret_rect` in a fixed layer and
  read again on frames, margin reports, caret moves, peers' edits and scrolls.
  Selections are a decoration plugin (`presence/text.rs`).

1124 workspace tests pass (wave 4). Joe answered the open questions (contract "Decisions" 6
and 7): invitation mails keep naming the inviter by email, and the accounts service
change ships with the next deploy, together with desktop and web.

Next is wave 5 (agents: `pimble-mcp` publishes), then a release.

**2026-10-22, end of session: v0.12.6 released, deployed (jkbase v33) and installed
here** (release commit 4f96e4d, tag `v0.12.6`, rinch `main` 5fbdfb98 in both locks;
backup `bkp_1792690516114_11787680e5879add`). Since v0.12.3 the releases brought:
Help > About (versions, update status, Check Now, Restart to Update; 0.12.4), sheet
cells typed in place with nothing resizing (0.12.5), eight resize grips on pictures and
boards in text (0.12.5), a sheet node's own toolbar (`sheets/toolbar.rs`), link pills
as inline-blocks and whole-pixel rows (rinch #1426/#1762 are the real bugs), and rows
and columns moved by dragging a grip (0.12.6). docs/SHEETS_CONTRACT.md section 3 has
every one of them.

**On `master`, not released yet (Joe: "Not yet"; nothing pushed since v0.12.6):**

- 67185d5, columns drag like rows. `sheets/moving.rs` `Slide`: what moves follows the
  pointer in the ghost's color and the columns (or a rotated table's records and fields)
  it passes slide aside, each neighbor's box learned from `ondragover` as the drag
  reaches it (rinch-web fills no `bounds_signal`); the grid itself takes a drop let go
  over the empty landing slot. Checked on the desktop over the debug port; the web build
  checks but was not tried in a browser.
- 4348c31, the explorer rework merged (branch `tree`, waves 1-3 of
  docs/TREE_CONTRACT.md: drops before, into or after a row, the keyboard cursor,
  multi-select with `moveNodes`). Node creation and transplants take a `Place` now.
  1096 tests pass; a drop between rows and a Shift range checked in the desktop app.
  The explorer's own wave 4 (undo) is still to come.

With the next release also move rinch to `main` 7b58166d or later: #1761 (a ContextMenu
shifted back inside the window, PR #1765; Joe's menus were cut off at the bottom) is
merged. Pimble's only menu CSS targets `.rinch-context-menu__dropdown`, which still
exists; check a right-click near the top of a short window. Still open in rinch: #1764
(DropdownMenu/Popover edges), #1426/#1762 (inline padding; the pill workaround stays),
#1731 (paint does not follow damage).

**Not merged, on purpose:** branch `claude/relaxed-bassi-bdfa13` (2 commits, 2026-10-20):
a picture file dropped on a desktop board's surface, and a preview while files are
dragged over it. It needs rinch `RenderSurface::set_file_drops` and
`SurfaceEvent::FileDragEnter/Over/Leave/FilesDropped`, from a rinch branch
(`pimble/surface-file-drop`) that was never pushed; rinch main has none of it. Master
already lands a dropped picture where it was let go (af431ff, rinch #1654), so only the
drag preview is missing. To finish it: ask the Rinch session for surface file-drag
events (a general mechanism), then rebase the second commit onto master.

**Start here next: presence indicators** (Joe, 2026-10-22: before the next release).
Nothing exists yet, in Pimble or in rinch's editor (no remote carets or selections).
What is already decided, all of it in the contracts:

- Presence is designed once, for the whole app, text and boards together
  (docs/IMAGE_MARKUP_CONTRACT.md section 7, Joe 2026-10-09). It is **never document
  data**: cursors, selections, viewports are ephemeral, never stored, gone when the
  person leaves. Boards will need positions in board units and selections as element
  ids, both already the document's terms.
- Identity is the signed-in account (docs/IMAGE_MARKUP_CONTRACT.md section 6, the
  author stamp: no account, no author). Who people are to each other in a share
  (nicknames and presence) was left as "a session of its own" on 2026-09-21.
- @mentions in discussions wait for presence (docs/DISCUSSIONS_CONTRACT.md "Not built").

Questions to put to Joe before designing (do not guess these; roles and what crosses the
network are his calls):

1. What shows: who has a note open (avatars on the pane, dots on tree rows), their caret
   and selection in text, their pointer and selection on a board, a "follow" mode?
2. Which tiers: local panes and windows of one person, other devices of the same person,
   members of a share through the hosted server and through the relay. Presence through
   an encrypted (vault) store must be encrypted too: the hosted server sees ciphertext
   only, so presence frames would ride like `VaultAppended` blobs but never be stored.
3. Agents (the MCP's agents): do they show as present while they edit?
4. Opt-out: may a person hide their presence?

Technical starting points: text positions must survive concurrent edits, so a caret is a
CRDT-relative position (yrs sticky index) inside the node's `content`, resolved to a
screen rect with rinch's `EditorHandle::caret_rect` and drawn in the editor's overlay
slot (how discussion margin markers are drawn, `discussions/margin.rs`). Remote carets
and selection highlights inside rinch's editor are probably a general rinch mechanism
(decorations for ranges the app names) — ask the Rinch session, never put a Pimble
concept into rinch. The transport is ephemeral relay of small frames beside
`subscribeNodeChanges` (`pimble-rpc` `methods.rs`), through `relay_face.rs`/the vault
link for shares; nothing persisted, nothing in `applyEdit`.

**2026-10-21, night: v0.12.1 released, deployed (jkbase v28) and installed here**
(release commit 15261f9; backup `bkp_1792617824741_399f9909320523ac`). It fixes the
explorer: rows clear the overlay scrollbar, long titles end in an ellipsis, and each row
is one stacking context (paint per hover repaint on the family store 8.0 -> 5.1 ms at
1200x800). The rest of the tree's cost is rinch's, filed by the Rinch session: #1719
(paint visits rows scrolled out of view; PR #1720 in review), #1718 (the GPU re-encodes
the whole scene on every hover), #1717 (positioned content over a scroller's bar). Take
each into a release when it merges. To measure the tree: a copy of the family store in a
scratch environment, `state.json` reset to only `open_stores` before every run (a
restored tree state changes what is measured), `RINCH_PERF=1`, the same folders opened.

**2026-10-21, evening: v0.12.0 released and deployed, with discussions** (Joe: "merge,
build, release and install please"). Branch `discussions` merged into `master`; release
commit afb4cfc, tag `v0.12.0`, rinch `main` 42e2d2df in both locks. Before it: 1061 tests
green, the Windows check of `pimble-app` and `pimble-mcp` (`llvm-lib` from
`/usr/lib/llvm-21/bin` on PATH), a backup of the production accounts database
(`bkp_1792608093274_32c993b10d7e6e96`; the release adds the `PersonalDoc` schema type).
After it: the Release run built Linux and Windows packages, CI passed, jkbase deployment
v27 is active (the site, `/app/`, health, JWKS and releases answer 200; `/rpc` and
`/api/v1/me/personal` 401; the hosted server opened its three stores), and v0.12.0 is
installed here with `tools/install-release.sh`. docs/DISCUSSIONS_CONTRACT.md is the
reference for what discussions are; its "Not built" lines are what is left: the marker
popover, a text context-menu item, a "displaced" marker, Safari's IME Enter guard, agents
as commenters.

**2026-10-20, end of session: sheets waves 1 to 3 built, plus sheet nodes embedded in
text.** Branch `sheets` (on `master`, 25 commits, nothing pushed); rinch at `main` fc14187
in both locks. docs/SHEETS_CONTRACT.md is the reference: "Built in wave 2", "Built in
wave 3" and "Built after wave 3" say what exists, how it was checked (release desktop
build on a scratch store over the debug port, and Chromium on the local stack in an
encrypted store) and the gaps.

What exists, in one breath: tables in a note's text on rinch node views (Insert Sheet,
the lost list, Move to a sheet node, which leaves an embed); sheet nodes embedded in text
and edited there (`sheets.rs` `Slot::Embed`, Insert > "Sheet from a Node..."); formulas
across notes, kept reading through moves (`formula::rehome`), with the notes they read
resolved, held and followed live (`sheets/reads.rs`); link-to-a-node columns ("Nodes
under", Create from a cell); node fields (Joe's decision 1: `node` root keys
`field:<name>`, the band in `fields.rs`, `[@link].field`); search over typed cells and
fields; MCP `create_table` in text, `move_table`, `rows_pointing_here`, `get_fields`,
`set_fields`.

**Start here next:**

1. Ask Joe which comes next: wave 4 (copy and paste with Excel and Google Sheets) or
   wave 6 (boards in text onto node views). Recommended: wave 4.
2. Small gaps worth a pass first or alongside: dropping a sheet node's tree row on the
   text and pasting its link to embed it (boards have both); a summary cannot be inserted
   in text; "From your offline copy of ..." for a read note; contract open decisions 2-5
   are still Joe's (hours vs day fractions, A1 references, per-cell formulas, GROUPBY
   totals).
3. Still true from 2026-10-19: local `master` has boards merged, unpushed. Pushing
   `master` ships boards (and is a release): ask Joe. `sheets` merges onto `master`.

How to check things on screen (all used this session):

- Desktop: `scripts/perf/README.md`; the session's scratch app ran on port 7495 with its
  own `XDG_*` dirs and a scratch store. Pick a free port (`ss -ltn | grep :74`), launch
  by pid, check `state.json` points at the copy. Drive it with `python3
  scripts/perf/rd.py <pid> <method> '<json>'`; `key_press` needs `"shift":false,
  "ctrl":false` or the port refuses it (and prints the error while the run goes on).
  The rinch MCP server does not start (its binary path is under the off-limits rinch
  checkout), so `rd.py` is the way.
- Browser: `scripts/local-stack/README.md` with `PIMBLE_STACK_DIR` in the scratchpad,
  the signup helper's made-up `alice@example.com`, `down.sh` after.
- MCP: `scripts/mcp/drive.py` with `PIMBLE_APP_ADDR` pointing at the scratch app; the
  column spec of `add_column` is flattened into its parameters.
- Disk: the root filesystem filled up once this session (old sessions' scratch dirs under
  `/tmp/claude-1000/-home-joe-dev-pimble/` held 18G); `df -h /` before long builds.

**2026-10-19: sheets wave 1, node views in rinch, boards merged locally.** Nothing is
pushed. Branches, newest first:

- `sheets` (on `master`): docs/SHEETS_CONTRACT.md (every decision Joe made on 2026-10-19
  is in its "Decisions"; five "Open decisions" are his: where node fields live, hours vs
  Excel day fractions, A1 references, per-cell formulas, GROUPBY totals); the
  `pimble-sheet` crate (document in `data["sheet:<id>"]`, the Excel formula engine,
  stored-by-id formulas, 80 tests incl. a 280-case conformance table); sheet nodes in
  the app (`sheets.rs`, `sheets/ui.rs`: New Sheet, typing, link picker, `=` makes a
  formula column, column settings, summaries, formula bar, Undo/Redo buttons); the MCP
  sheet tools (contract section 10). Checked in a release build on store copies: new
  sheet, typing (Enter/Tab/Escape), rows, rename, formula column, summary, restart.
  **Not yet seen on screen:** the link picker and `=` typed into a cell (the test
  window stopped repainting while hidden). Ctrl+Z does nothing in a sheet yet.
- `master` (local, 26 ahead of `origin/master`): `boards` fast-forwarded in (Joe,
  2026-10-19), plus boards in text stored as `data["board:<id>"]` (no map made on first
  use; boards never shipped, no migration) and the tree rename's `value:` fix for rinch
  #1600. **The next push of master ships boards**: release rule, and desktop, web and
  hosted together (rinch #1503). Ask Joe before pushing.
- `deb`: a .deb beside the Linux tar.gz (`tools/package-deb.sh`, `tools/linux/`, the
  download page, docs/DEPLOY.md). Joe wants every release installed on his machine from
  the published .deb. The icon is a placeholder (Pimble has none).

**Next, as agreed with Joe:** bump rinch to `main` (fc14187 or later: node views
merged as rinch #1565, and #1600, which makes unknown `on*` names and `*_fn:` on HTML
elements compile errors; Pimble's one offender is fixed). It is 36 commits past the pin:
`cargo update rinch rinch-tabler-icons rinch-editor-core` in the root and in `web/`,
full build and tests. Node views change the collab wire (every peer upgrades together)
and pasted pictures now get a new identity: check marked-up pictures survive copy/paste.
Then sheets wave 2 (sheets in text on node views), later wave 6 (boards in text onto
node views).

**Testing the app, lessons from 2026-10-19:** a store copy keeps its `sync.json` /
`vault-link.json` (remove them) and its mounts resolve by saved path to the *real*
source store (copy the mounted store too and open both copies). rinch: no HTML table
layout (CSS grid with `display: contents` rows); the keyboard interceptor hears key
releases (`KeyEventKind::Down`); `run_on_main_thread` needs `Send` (`set_timeout(0, ..)`).

**2026-10-10: boards, on branch `boards`** (24 commits on `master`, not merged, not
pushed), on rinch `main` 2ae3577. Contract: docs/IMAGE_MARKUP_CONTRACT.md (every decision
Joe made on 2026-10-09 is in its "Decisions" list; each wave's "Built in ..." section at
the end says what exists, how it was verified and its gaps).

- **What it is**: image nodes, whiteboards and markup on pictures in text are one thing,
  a board (`node_type = "board"`, `pimble-board` crate: the yrs board document in the
  node's `data`, a tiny-skia renderer, a raster cache drawn into incrementally like
  rinch's `paint` example). Infinite canvas; a board renders as its visible extent.
  Attribution from the signed-in account; layers for organization; markup show/hide is
  one shared setting on the node.
- **Built and verified** (isolated desktop app on 7473 and Chromium on the local stack;
  Firefox never run): waves 1-4. Board nodes made from the tree (New Whiteboard, New
  Image..., drop, paste); the board view in a pane; every tool of waves 2-3 (shapes,
  text, steps, highlighter, eraser, sticky notes, connectors, frames, groups, node cards,
  grid, navigator, layers panel, style panel, export to PNG/JPEG/SVG, Flatten); pen
  pressure, pinch, wheel pan, capture (rinch#1502); marked-up pictures in text
  (`data-board` on the image, the board in the host node's `data.boards`), board nodes
  embedded in text (`pimble-board:` URLs, live), Convert to Image Node, the floating
  controls.
- **rinch**: #1500 #1501 #1502 #1503 #1518 merged. #1503 is a collab format change:
  every device and the hosted server must run the new build together before anyone
  marks up a picture in text. Joe, 2026-10-10: no Pimble concepts in rinch (#1500's
  `board` attribute was replaced by a general `data-*` passthrough, #1518). Open rinch
  issues from the reviews: #1504, #1505 (wheel sign differs desktop/web), #1506 (desktop
  editor hover not cleared on window leave / wheel scroll).
- **Next, in the order proposed to Joe** (not yet confirmed): (1) the leftovers: Escape
  does not close a picture's "⋯" menu on the desktop and the open menu follows the
  pointer to another picture; undo after Convert leaves the new image node; board
  markup travels by copy/paste only within one window; a board dropped on text goes in
  at the caret; boards in text not HiDPI-sharp; smart guides; line/arrow end handles;
  the browser board picker's query is typed into the note; the toolbar wraps to two
  rows. (2) Wave 5: callout, spotlight, crop tools; the MCP reading boards and
  `render_board`. (3) Images waves 2 and 3 (pictures replicate), which Joe decided come
  before boards ship across devices. Then merge `boards` and release (bump, tag; desktop,
  web and hosted together because of #1503).

**2026-10-09: v0.9.0, File > Import and background colors**, on rinch `main` (3c9958c,
rinch#1481 `EditorHandle::blur` merged), with the keyboard following the pane focus.

- File > "Import RTF...", "Import Word Document..." (.docx only, Joe's choice), "Import
  Scrivener Project...", desktop and browser; a modal asks where: under the selected
  node, or a new store (docs/IMPORT_CONTRACT.md). Verified in an isolated desktop app:
  an RTF file and a copy of the Family Management project (634 notes, about 11 s).
  Not driven in a browser yet.
- Background colors: `custom_keys::BACKGROUND` tints a whole tree row; Appearance... has
  "Text" and "Background". Scrivener labels go where the project shows them; Trash and
  "Recovered Files" are skipped.
- Open: pictures in RTF/Word, Scrivener notes and synopses; a large import holds the
  command queue while it runs. `pimble-server --test vault_link` failed once in a loaded
  full-suite run and passed alone (15/15): watch for flakiness.

**2026-10-08, later: v0.8.1, one toolbar above the panes** for the focused pane (Joe's
call that day, docs/SPLIT_VIEW_CONTRACT.md "One toolbar"), desktop and browser. Known
gap kept: with an empty pane focused, typing still goes to the editor rinch last
focused, while the toolbar is dimmed.

**2026-10-08: v0.8.0, pictures (wave 1)**, on rinch `main` (5c83eb2): every rinch PR it
waited on merged overnight (#1429 #1431 #1433 #1435 #1436 image hooks; #1466 the Firefox
caret; #1472 the modal-focus panic; #1474 rinch CI runs the web tests in Firefox).
`images`, `images-ui` and `pictures-ui` are merged and retired.

- What a person can do: paste, drop or Edit > "Insert Image..." a picture in any pane;
  it is a blob beside the store (`putBlob`), shown in every pane and after a restart, on
  the desktop and, for a plain store, in the browser. Over 20 MiB it is scaled down with
  a sentence (`pimble-image`). An encrypted store in the browser refuses pictures with a
  sentence. Pasted HTML keeps no outside image address.
- Not yet (docs/IMAGES_CONTRACT.md waves 2 to 5): pictures do not replicate (sync link,
  vault link, shares); a share member is refused `getBlob`; no placeholder for a picture
  not yet arrived; Markdown/MCP images; importer pictures; search on `alt`.
- Checked for this release: the full workspace suite, the web tests, the Windows
  cross-check, and Insert Image in an isolated desktop app (both panes holding the note
  showed it). A real OS paste and drop were not driven (the agent's debug hook,
  `PIMBLE_DEBUG_PICTURE`, stands in for them).
- Firefox: rinch-web's whole browser suite passes in Firefox 157 and Chrome 153;
  Playwright's Firefox is installed in `~/.cache/ms-playwright`.

**2026-10-07, later: v0.7.1, rinch `main` (431bc67)**, which carries the list-delete fix
(joeleaver/rinch#1422: a selection whose ends are at different list depths now deletes).
Branch `rinch-1422` is retired. Open rinch PRs Pimble waits on: #1472 (a modal opening
while a browser editor holds the keyboard panicked the page: File > "New Store..." with a
note focused), #1466 (Firefox caret on a code block's last line), #1436 (image paste and
drop in the browser), #1474 (rinch CI runs the web tests in Firefox). rinch's
`pimble/images` (a4a11f6) carries them; Pimble's `pictures-ui` pins it. The v0.7.0
Release run built both packages but never started its publish job; the release was
published by hand from those packages (`gh run download`, `gh release create`).

**2026-10-07: v0.7.0, the split view and a resizable explorer** (Joe asked for both on
2026-10-06). `ui/panes` and `split-view` are merged into `master`, on rinch `main`
(51cb7c7).

- **Split view** (docs/SPLIT_VIEW_CONTRACT.md, "As built" notes inside): one to four tiled
  panes, each with a title strip, its own toolbar and its own editor and collaboration
  session; "Open in Split View" on a tree row; View > "Split Right", "Split Down", "Close
  Pane"; the same note in two panes; the layout remembered (`state.json` `panes`,
  `localStorage` in the browser). Four pane slots and three dividers are drawn once and
  positioned from the tiling, so an editor is never re-mounted. Verified by the agent on
  the desktop and in Chromium on the local stack, and by the PM in the app (split, same
  note in two panes, typing mirrored). Not run: a read-only document in the browser.
- **The explorer's width** is dragged at its right edge and remembered.
- **Known gaps:** the toolbar wraps to several rows in a narrow pane; pressing another
  pane's split or close button takes the keyboard from the editor; View > "Split ..." at
  four panes answers a sentence instead of being greyed out; closing a store does not
  empty panes holding its documents. rinch findings to file: `Drag::percent()` hands
  `on_end` raw pixels; `NodeHandle::bounds_signal` is never fed in the browser; a
  `RefCell already borrowed` when one editor's `collab_receive` runs inside another's
  outbound callback (worked around with a `set_timeout(0)` fan-out).
- **Joe's standing rule (2026-10-06): the browser matches the desktop** for every UI
  feature, from shared `pimble-app` code.

**In flight on 2026-10-07:**

- **Firefox.** Playwright's Firefox 155 is installed (`~/.cache/ms-playwright`); the runner
  is `scratchpad/ff/run.mjs` (wasm-bindgen-test-runner in `NO_HEADLESS` mode, a page per
  test file). At least ten of rinch-web's 62 browser test files fail in Firefox (caret at
  line ends and empty lines, paste, the right-click menu, read-only, Home/End). An agent
  is triaging and fixing upstream. joeleaver/rinch#1449 (caretPositionFromPoint fallback)
  only matters for older Firefox: Firefox 155 has `caretRangeFromPoint`.
- **Pictures, wave 1.** Storage and RPCs are done on branch `images` (blob store,
  `putBlob`/`getBlob`/`haveBlobs`, `blob_refs`, `pimble-image` scale-to-fit). rinch pull
  requests open: #1429 and #1435 (image schemes and reload, desktop and web), #1433 and
  #1436 (paste and drop), #1431 (collab tests). The integration branch is rinch
  `pimble/images`; Pimble branch `images-ui` = split view + `images`; an agent is building
  the app side on `pictures-ui`.
- **joeleaver/rinch#1422** (the list-delete bug) still waits for Joe's review; branch
  `rinch-1422` pins it. When it merges: both locks to `main`, a release.

**2026-10-06: v0.6.0, the MCP server, block quotes and tables.** `mcp` is merged into
`master` (Joe: "let's do all those things"). What ships:

- **`pimble-mcp`** in both packages (docs/MCP_CONTRACT.md; the Linux walk-through passed on
  2026-10-01, `scripts/mcp/`). **Joe's part: a run on Windows** from the v0.6.0 package
  (docs/DEPLOY.md, "pimble-mcp in the packages").
- **rinch `main` at 51cb7c7**: joeleaver/rinch#1229 (block quotes), #1233 (tables), #1239
  and #1242 (Markdown keeps every mark and tables, a strict reader) are merged.
  `pimble_crdt::Block` has `Blockquote` and `Table`; `markdown::check` is Pimble's own
  refusals (images, task lists, inline code inside a mark) and then rinch's strict parse;
  the RTF importer reads tables as tables; the toolbar has a quote button and table
  buttons. Checked in the app with `pimble-mcp` reading and writing beside the editor, and
  every document of the family store read with the new code (545 with content, none
  refused). 600 seeds of the Markdown convergence test with quotes and tables in the mix.
- No jkbase deploy yet: production is still the v0.4.0 code.

**Open, in order:**

1. **joeleaver/rinch#1422** (Joe's bug of 2026-10-06: two bullet items selected, the second
   nested under the first, Delete did nothing; any delete whose ends are at different
   depths failed silently). The fix is on Pimble branch `rinch-1422` (rinch pinned to the
   pull request's branch, checked in the app). When it merges: both lock files back to
   `main`, then v0.6.1. It is not in v0.6.0 because a release pins `main` only.
2. **Images** (docs/IMAGES_CONTRACT.md, Joe's go-ahead 2026-10-06), wave 1 in progress on
   branch `images`: the blob store and three RPCs; rinch pull requests for an app-installed
   image loader, an image paste/drop hook and a collab test of image attrs; then the
   desktop loader and inserting.
3. **A jkbase deploy** (links, MCP-era server, quotes and tables in the browser): Joe's
   call, with a backup first (docs/DEPLOY.md).

Seen and not fixed: Markdown writes an empty list item as nothing, so a rewrite through
`pimble-mcp` of a block holding one drops it; a table made with the toolbar has no header
row, so it reads through `pimble-mcp` as an HTML `<table>`; inserting a table leaves the
caret after it. A worktree from March (`typed-growing-shore`, an Automerge-era relay
sketch) was removed, its branch deleted with Joe's word.

**2026-10-01: v0.5.1** (rinch 63fee3a for #1108, the selection highlight on wrapped
lines). The MCP and images contracts were written that day; `pimble-mcp` was built on
branch `mcp` (`pimble_crdt::markdown`, `pimble_server::local`, 19 tools, then
`replace_block`, `remove_section`, `replace_content` after Joe's bug report).

**2026-09-28: links shipped as v0.5.0** (Joe: "merge links into master and cut a
release"). `links` fast-forwarded into `master`; release commit 50bb706, tag `v0.5.0`; the Release run built both packages and
/api/v1/releases serves them. No
jkbase deploy: the hosted web app and server are still the v0.4.0 code, so links in the
browser against production wait for a deploy (Joe's call). Nothing in a store changed
shape that an older client trips on: `became` is one more key a v0.4.0 client ignores.

Updated 2026-09-23, later. **Where things stand:** Joe moved off performance ("let's move
on from performance now and go back to core features"): the rinch perf follow-ups are being
done in rinch by another session (joeleaver/rinch#880, #881), not here. The next roadmap
item is **links**, contract `docs/LINKS_CONTRACT.md` (approved by Joe the same day). **Wave 1
is on branch `links`** (below); next is wave 2, the six rinch PRs of the contract's "rinch"
section, one at a time. v0.4.0 is the released version; `master` is untouched by `links`.
Unexplained: the test flakes in "A flake to watch" (one more today, in `pimble-cloud`).

## 2026-09-23, later: links, wave 1 (branch `links`, not merged)

Joe's decisions (the contract's first section): `[[` picker, Ctrl+K and "Copy Link" to make
a link; Ctrl/Cmd+click to follow one; deep links in the same wave; no backlinks view until a
metadata section is designed; a link follows a transplanted node through its tombstone's
`became`, and breaks with a sentence for a reader who cannot reach where it went.

- **`pimble_core::PimbleUrl`** (`link.rs`): `pimble:<store>/<node>[#p=<sticky>&q=<quote>]`,
  the one parser and printer. `Node.links`, `NodeLink`, `LinkTarget` and the
  `InvalidLinkTarget` error are gone (nothing ever wrote them). `Node.became` is new
  (skipped when `None`).
- **`pimble-crdt`** (`links.rs`): `NodeDoc::links()`/`links_of` read the `pimble:` link
  marks out of the content; `anchor_at(Spot)` and `resolve_anchor` make and find a deep
  link's spot (a yrs `StickyIndex` into a textblock's text plus a quote). The sticky index
  wins where the quote still reads, the quote where the words moved (a deleted character
  resolves to where it was), the sticky index where the words were edited in place.
- **`became`**: `Tree::plant` answers `Planted { root, ids }`; `Tree::remove_transplanted`
  tombstones and writes `became` in the same transaction; `transplant`/`move_or_transplant`
  take the tree's `StoreId`. Callers: `LocalStore` (`remove_transplanted`,
  `plant_cutting`), `StoreManager::transplant_node`, the web vault client.
- **The index's links** come from the text (`build_index_node`), same store only.
- Found for wave 3: `getNode` refuses a tombstone, so following a link needs the
  `resolveLink` RPC the contract's "Waves" now names.

Later the same day, on the same branch:
- **rinch `main` 4f7496f** in both locks (#880 to #887, all perf; pimble built unchanged),
  checked in the app. `scripts/perf/scenario.py` no longer parses `RINCH_PERF` (#877).
- **Joe's calls**: Ctrl+L links (Ctrl+K stays search); web links get the same experience
  as Pimble links (the contract's "One experience for both kinds").
- **Built without rinch** (wave 3's parts that need no new hook): `resolveLink` (server,
  `tests/links.rs`, mutant-checked), `ResolveLink`/`LinkResolved` in both apps with the
  vault client's `resolve_in`, `follow_resolution` (open, ask again, or the sentence),
  `follow_href` (Pimble link resolved, web link opened with `open`/`window.open`),
  `LinksPlugin` (a typed URL + space links it), link styling in both themes, "Copy Link"
  on every tree row (checked in the app with `wl-paste`).
- **rinch, the six PRs** (all open on joeleaver/rinch, none merged): #892 link click and
  hover; #916 caret rect, editor key hook, selection and caret-moved notices (the
  picker's needs); #915 paste hook; #900 collab sticky positions; #901 a non-inclusive
  link mark; PR 5 (programmatic focus and scroll-into-view) not started (it overlaps
  #916's code). Pimble's rinch deps point at the integration branch **`pimble/links`**
  (main 4f7496f + #892 + #900 + #901 + #915; #916 being merged in, its conflicts with
  #892 are in `handle.rs`). When they merge upstream, go back to `main`. Issues filed:
  #891 (`::after` in the editor misplaces the caret; the web-link arrow waits for it),
  #893 (a fixed box does not shrink to fit; the link tooltip is too wide).
- **Built in pimble on top of them**: hover tooltip and Ctrl/Cmd+click (`editor.rs`,
  `links::hover_link`, `follow_href`), Copy Link to Here (Ctrl+Shift+L), a followed deep
  link selecting its words (`place_anchor`), pasting a link (`LinksPlugin::handle_paste`),
  the picker's logic (`link_picker.rs`), `pimble-cli append-link`.
- **Not checked by hand**: a real Ctrl+click (the debug port cannot hold a modifier on a
  click) and a real paste (a window driven over the debug port reads nothing from the
  Wayland clipboard). Joe's own try in the app is the check.
- **The picker is built and checked in the app** (`[[` and Ctrl+L, Remove Link).
- **rinch now**: #892 and #900 are merged upstream. Pimble points at **`pimble/links-2`**
  (5cc77d8): main a53bec0 + #901, #915, #916, #922 (focus and scroll, stacked on #916) and
  #921 (debug `click`/`mouse_down`/`mouse_up` take `"modifiers": ["ctrl"]`). The old
  `pimble/links` is superseded. A real Ctrl+click on a Pimble link and on a deep link was
  checked in the app (the deep link scrolls to its words and selects them).
- **Joe said yes to both** (2026-09-23): a followed node is revealed in the tree (built,
  checked), and a deep link's words land a third of the way down (a follow-up commit on
  rinch #922 adds an alignment; then `place_anchor` uses it). Found on the way and fixed:
  the sidebar's tree and search results never scrolled (their panes grew with their
  content; `.pimble-sidebar__pane` with `min-height: 0`).
- **rinch now**: every links PR is merged upstream (#892 #900 #901 #915 #916 #921 #922).
  The editor's right-click menu ignored real clicks (a press was judged where the menu
  opened, so items never ran and a click elsewhere never closed it; found with real input,
  checked with `xdotool` on #1011) and is fixed on rinch main by joeleaver/rinch#1044,
  which superseded #1011. A list item's bullet dropped a line whenever its text ended in a
  space (a paragraph was measured without its trailing space, and parley 0.11.1 wraps a
  second trailing space onto a new line); fixed by joeleaver/rinch#1052, which superseded
  #1018. Pimble is back on rinch **`main`** (301cbbb). The `pimble/fixes` and
  `pimble/links*` integration branches are superseded. Left open upstream:
  joeleaver/rinch#1013 (flex baseline alignment uses the
  bottom edge, since Taffy 0.12 reports no baselines; a wrapping list item's bullet
  would sit at its last line).
- **Real input for testing**: `kwin_wayland --virtual --xwayland --socket <name>` plus a
  rootful `Xwayland :5` inside it, the app run with `DISPLAY=:5` and no `WAYLAND_DISPLAY`,
  driven with `DISPLAY=:5 xdotool` (never touches Joe's screen). Caution: starting and
  stopping that KWin removed `/tmp/.X11-unix/X0` and `X1` from Joe's session (his X
  display still answered through the abstract socket).
- **Wave 4, the walk-through, passed on 2026-09-28** (docs/LINKS_CONTRACT.md, "Waves",
  item 4; steps in `scripts/local-stack/README.md`, "The links walk-through"; data from
  `scripts/local-stack/links-setup.sh`), with three fixes it found: a note moved into a
  store the reader does not hold now reads as no access; revealing a followed note on a
  member's replica no longer asks for the store's root ("Node not found" in the badge);
  Copy Link to Here with words selected links to them. New CLI: `resolve-link <url>`.
- **Next**: Joe's call on merging `links` into `master` (and a release with it). Seen and
  not fixed: in the browser, opening a note keeps the previous note's scroll position (a
  short note opens blank until scrolled up; the desktop resets it); the `[[` picker ranks
  a note whose text mentions the query above one whose title has it; the hover underline
  does not show on the desktop (not yet filed).
- **Driving the app over the debug port**: `key_press` needs `"shift"` and `"ctrl"` in its
  JSON (`{"key":"ArrowDown","shift":false,"ctrl":false}`); without them the command is
  refused and `rd.py` prints nothing to say so. The scratchpad can vanish between
  sessions: every rinch branch lives on GitHub, clone again when needed.

## 2026-09-23: desktop performance, released as v0.4.0 (branch `perf/gpu-and-caret`)

**v0.4.0 is released** (release commit aa6354a, tag `v0.4.0`): the GitHub release has the
Linux and Windows packages and `/api/v1/releases` serves it. No jkbase deploy: nothing
server-side changed. CI on the release commit failed once on a crash at the exit of the
`vault_link` test process after all 15 tests passed ("A flake to watch"); the re-run passed.
Joe's part: install v0.4.0; `pimble --cpu` is there if the GPU misbehaves.

Joe reported the desktop "almost unusably slow". Profiled on a copy of the family store
(perf plus rinch's `RINCH_PERF`, driven over the rinch-debug port): pimble's own code was
about 1% of the UI thread; the time was rinch. As shipped, at 3840x2160, a keystroke cost
~175 ms in a short document and ~670 ms in a 9,500-word one; now ~12 ms and ~22 ms of
UI-thread CPU, and two frames per keystroke instead of four plus the blinks.

- **rinch PRs**, all merged upstream on 2026-09-23: joeleaver/rinch#857 (a text block laid
  out with no width constraint was reshaped on every layout pass: `(inf - inf).abs()` is
  NaN), #858 (the caret hid with `display`, a structural change that reshaped every text
  block in the window, twice per keystroke; now `visibility`), #869 (a `gpu` build keeps
  the software renderer, chooses at run time, falls back to it when the GPU will not
  start; `App::renderer`, `RINCH_RENDERER`), #871 (an identical attribute or style write
  restyles nothing). Upstream refined #869 as it merged it: an app that configured the GPU
  device itself ignores a software choice (pimble does not configure one). Every rinch
  dependency is back on `main`, both lock files at 4200dda (#869's merge); the interim
  `pimble/perf` branch is deleted. The web lock moved with it, so the browser build picks
  up rinch's web fixes since 651ecf7 (#862, #867) at the next jkbase deploy, which v0.4.0
  did not need (nothing server-side changed).
- **GPU again** (e061347): the desktop build turns `rinch/gpu` on (it was dropped on
  2026-09-12 without Joe's OK, which he says was the wrong call) and repeats rinch's wgpu and
  winit `[patch.crates-io]` in the root `Cargo.toml`. At 4K the software renderer spent
  ~100 ms repainting a frame; Vulkan 3-8 ms. `pimble --cpu` / `--renderer auto|gpu|cpu`
  (ea3d9ed) chooses; the default falls back to software with a warning when the GPU will
  not start (checked by forcing `WGPU_BACKEND=metal` on Linux).
- **Fewer redraws** (782d0ae): toolbar buttons restyle only when their own state flips
  (per-button `Signal<bool>` with `set_if_changed`; rinch's `Memo` does not filter equal
  values), tree rows watch only their own node's live label (per-node signals, leaked so
  they outlive the row that first asks), and an explicitly titled node's label no longer
  decodes its content.
- Checked on rinch `main`: `cargo test --workspace --release`, the Windows cross-check,
  the web crate's wasm32 check, and the app itself (Vulkan by default, `--cpu` software).
- **Next, in rinch, one at a time:** the caret's position as a paint-only offset (it still
  forces a second layout pass), keeping unchanged parts of the scene instead of repainting
  the whole window every frame (and on every blink), and not laying out a whole long
  document per keystroke. Also open: the search box costs ~70 ms per character; selecting
  text creates and deletes highlight elements.
- v0.4.0 is the first Windows package drawn on the GPU (DX12/Vulkan through the wgpu
  fork), with the software fallback if it will not start.

## Before that: v0.3.2 and v0.3.3

Updated 2026-09-22, night. **v0.3.2 and v0.3.3 are shipped** with Joe's word ("yes yes,
do it please"). v0.3.2 (release commit 2b604fe, deployment v22, backup before it
`bkp_1790107649039_3bc277db966e4da8`) is branch `rhypedb-pin` (the section below): the
rhypedb pin that makes Windows build, the accounts service waiting for RhypeDB, the mount
fix. **Its release is the first with a Windows package** (`pimble-0.3.2-windows-x86_64.zip`
beside the Linux one), and CI passed on the release commit. Its deployment showed the
RhypeDB wait working and a second dependency failing the same way (the hosted Pimble
server on 7462 was not listening yet), so the service still exited once; v0.3.3 (e2aeef3,
release commit 251ad26, backup `bkp_1790109106982_63cfd81d6a864353`) waits for that
connection too (a refusal, 401/403, is not waited out) and makes the Windows package a
required job. Verified on deployment v23: the site, `/app/`, health, JWKS and releases answer
200 and `/rpc` 401; the accounts service logged the one INFO wait for RhypeDB and was
listening 100 ms later with no exit (no `Error:` line after v22's); the hosted server
opened its three stores with no warning; CI passed on the release commit; the GitHub
release has both packages (Windows now a required job), and the download API was already
listing v0.3.2's Windows zip. Joe's part: install v0.3.3 where he wants it (Windows now
has a package); each store's search index rebuilds in the background at its first open
on the new version, and search says it is still building until then. Next: whatever Joe
reports; the `auth` test target flake ("A flake to watch") is the one unexplained item.

## 2026-09-22, night: branch `rhypedb-pin` (shipped as v0.3.2)

- **rhypedb on master, 48424ea** (8ebfc4a). joeleaver/rhypedb#23 (the Windows fix) was
  merged on 2026-09-17, but the pin stayed 17 commits behind it, so every Windows release
  job up to v0.3.1 failed on the same two errors. The commits in between are full-text
  hardening in the engine, query, storage and server crates; the wire protocol and client
  did not change. The analyzer changed, so a store's full-text index is rebuilt in the
  background at its first open after the upgrade (search answers `IndexBuilding` until it
  is done); an index written by the v0.3.1 CLI opened and answered at once under the new
  one (three notes, prefix search included). The Windows check can now run locally:
  `cargo xwin check -p pimble-app --release --target x86_64-pc-windows-msvc` with
  `llvm-lib` on PATH (`/usr/bin/llvm-lib-21` symlinked as `llvm-lib`). It fails on the old
  pin with CI's two errors and passes on this one. The Windows job built for the v0.3.2
  tag and is a required job from v0.3.3 on.
- **The accounts service waits for RhypeDB** (f1bcf4e): a refused dial is retried with
  backoff for up to 60 s and logged once at INFO, instead of exiting (the line in every
  deployment's log was `Error: ... connecting to rhypedb at 127.0.0.1:4201: connect
  failed: Connection refused`, then a restart five seconds later).
- **The remote-mounts flake, explained and fixed** (61e44ef). A replica is opened a moment
  before its link starts, and that moment read `Live` ("open, no link") over an empty
  replica. The test took that `Live`, stopped the remote, and the link, which had never
  synced, reported `Connecting` instead of the `Cached` the test waited for. A `sync.json`
  naming a plain link that is not running yet now counts as a link that has not synced.
  The new test `a_mount_is_not_live_before_its_source_replica_has_synced` failed 22 of 30
  runs before the fix and 0 of 30 after.
- Checked: `cargo check --workspace --all-targets` clean; `cargo test --workspace
  --release` (CI's step) on the branch's head exited 0: 636 passed, 49 targets.

## Before that: v0.3.1

Updated 2026-09-22, late. **v0.3.1 is shipped**: `follow-ups` fast-forwarded into `master`
with Joe's word, release commit 038f76e (tag `v0.3.1`), jkbase deployment v21 (verified:
site, `/app/`, health, JWKS and releases answer 200, `/rpc` 401 to the unauthenticated, the
hosted server opened every store, the accounts service up; backup before it:
`bkp_1790100112989_7578868ac966b8b0`, no migration), the GitHub release with the Linux
package (Windows still waits for rhypedb#23), the download page picking it up within its
ten-minute cache. Two things seen on the way: the accounts service logs one refused
connection to the managed RhypeDB at every deployment's start (v19, v20 and v21 each have
one line) and comes up five seconds later, so a startup retry would remove the line; and
CI on the release commit failed on the known flake
(`remote_mounts::a_mount_whose_source_link_is_down_is_cached_and_still_readable`, "A flake
to watch" below), which passed in the full local release run minutes earlier. The re-run of the failed job passed, and the download page offers v0.3.1.
Joe's part: install v0.3.1 where he wants the read-only switch; nothing breaks on a device
that stays on v0.3.0. Next: whatever Joe reports. Before it, **v0.3.0 was shipped**: the move contract (`docs/MOVE_CONTRACT.md`,
built, reviewed and verified that day; the first section below), plus three desktop fixes.
`master` is fast-forwarded from `node-document` and carries the release commit 3cf6521
(tag `v0.3.0`) and, after it, a test-only fix 01fd278 and these notes; jkbase's `main` is
at 3cf6521 (deployment v20, verified: every endpoint, the hosted server opening every
store, the accounts service up); the GitHub release has the Linux package and the download
page offers v0.3.0 (the Windows job still waits for rhypedb#23). CI failed once on the
release commit: the randomized test's floor for how often the share exception must fire
was too high for CI's eight seeds now that `placed_under` makes it rare; the floors are
lowered in 01fd278 (the convergence itself passed). Backup taken before the deploy:
`bkp_1790095295052_ea2d819bcc277fbd`. No migration this time. The section below was
written before the ship and still describes the work. Before it, **v0.2.0 was shipped**: `master` fast-forwarded to `node-document`
(Joe's go-ahead the same day), production is deployment v19 on jkbase, the desktop release
`v0.2.0` is on GitHub (Linux; the Windows job still waits for rhypedb#23). Read this, then
`CLAUDE.md` ("Current design", "Sharing on node documents"), then
`docs/NODE_DOCUMENT_CONTRACT.md`, `docs/RELAY_CONTRACT.md` and `docs/MOVE_CONTRACT.md`. To
see any of it run, `scripts/local-stack/README.md`.

## 2026-09-22, later: the follow-ups (branch `follow-ups` off `master`, verified, not merged)

Five commits, none pushed. Each was checked as it landed; the whole workspace was checked
(`cargo check --workspace --all-targets`, clean) and the suites it touches were run (crdt
121, store 47, share 17, share_upkeep 1, the web 60); the full release run is recorded at
the end of this section.

- **rinch is on `main` at 651ecf7** (67b9b0f), the one commit since c4845d3: joeleaver/rinch#832,
  the editor's runtime read-only switch. `editor::set_read_only` is driven by an effect
  in `app.rs` over the same judgement that swaps the toolbar for the sentence
  (`AppStore::node_access` of the active node), so a role that changes while a document
  is open flips it; the interim (a keystroke sent nothing and reopened the node from the
  server's copy 400 ms later) is gone, the outbound guard stays as the invariant and logs
  if anything reaches it, and the read-only line is the refusal sentence alone. Verified
  on the local stack on a reader's identity, desktop and browser: typing refused with the
  caret in the document while the owner's edit landed live; made an editor, the desktop
  unlocked at the next grant check (75 s) and its typing reached the owner; demoted with
  the note open, it locked again at the next check and the typing was refused; the
  browser the same both ways (focus in rinch-web's capture textarea with `readOnly` set),
  picking the new role up on a reload (a page learns of a role change at reconnect, not
  within two minutes as a desktop does). The wasm build with the new pin runs; both lock
  files agree on wasm-bindgen 0.2.128.
- **`tests/common`** (e940039): `share.rs` and `share_upkeep.rs` share one harness
  (`crates/pimble-server/tests/common/mod.rs`). `vault_link.rs` and `relay.rs` keep their
  own: an earlier stub shape and the relay's routes; folding them would be a rewrite of
  their tests, not an extraction, so they stay.
- **One node mapping** (54313d1): `NodeFields::into_node` and `parse_timestamp` in
  `pimble-crdt` (`Tree::live_fields` is the door to a live node's fields); `LocalStore`
  and the web vault client both use it, `get_node_any`/`node_of_any` included.
- **The web refuses a plain transplant across two servers** (ca19caf) with a sentence
  before anything is sent. Unreachable today (a store served from its owner's computer is
  always encrypted, so every plain store a page sees is the hosted server's); the move
  contract's "Between stores" paragraph says so.
- The signup helper's lock file (f29f4e8).

`cargo test --workspace --release` (CI's step) on the branch's head exited 0, every target
green, with the local stack down.

Not done: the partial-replica grouping limit (a follow-up only if it ever matters).

**Merged and shipped as v0.3.1 the same evening** (the top of this file).

## 2026-09-22: the move contract, built and being verified

- **Built** by four sonnet agents in parallel on disjoint files, from the seam the PM wrote
  first (3967585: `LeftShare`, `DeletedNode`, `MoveNodeResponse`, `transplantNode`,
  `listDeleted`, the app's `UndeleteNode`/`TransplantNode`/`ListDeleted` commands and
  `NodeTransplanted`/`DeletedListed` events): the server (00ada49), the share upkeep and
  CLI (9b51573), the web vault client (97799e8), the shared UI (ac0ddcc). The whole
  workspace passed (629 tests, 35 targets) and the web (59) with all four together.
  `CLAUDE.md` has the design summary ("Moves that leave a share").
- **The repair rule of wave 1 did not converge, and was narrowed** (cf1e1a1, 85a2d1e).
  The randomized convergence test could not replay a seed (yrs client ids were random),
  so one ten-minute run from the previous session could not be explained; with client
  ids seeded under test, a drain cap and an oracle that prints its facts, seeds 76 and 1
  showed two devices rewriting each other's `parent_id` rewrites for ever. Now every
  placement writes `placed_under` with `parent_id`; a `parent_id` that agrees with it (or
  whose named parent's list names the node) is honoured everywhere, and only one written
  on its own is judged, once. 600 seeds converge (`PIMBLE_CONVERGENCE_SEEDS=$(seq -s, 1
  600) cargo test --release -p pimble-crdt three_replicas_converge`). The contract's
  "Repair" section and `docs/NODE_DOCUMENT_CONTRACT.md` (the `node` root) say so.
- **A review of the combined diff** (nine findings) is being fixed by two agents as this
  is written: `moveNode`/`transplantNode` judged "the list the node leaves" by its
  `parent_id`'s owner instead of by the lists that name it (a member reading share F and
  editing P could move a note out of F when its `parent_id` had been pointed elsewhere);
  `listDeleted` shipped every tombstone's whole content; the "Recently Deleted..." modal
  took every error as its own. Deferred: a plain-to-plain transplant in the web assumes
  one endpoint serves both stores; the harness copied into `tests/share_upkeep.rs` should
  become a `tests/common` module; `get_node_any`/`node_of_any` duplicate the node mapping.
- **Known limits of the design as built**: on a member's replica holding two scopes,
  `repair_scopes` groups documents per scope by `parent_id`, so a tampered `parent_id`
  into the other scope is adopted there instead of corrected (the owner's devices hold
  the whole picture and decide right; a member can only reach shares they already write).
  A client that writes `placed_under` or appends to the destination's list too gets its
  move completed: the accepted residual (the node stays in scope, members put it back).
- **The review's fixes landed** (a13da3c server, ddb1f32 app): a move judges every list
  that names the node; `listDeleted` without content; the modal takes only its own
  errors; a test moves a two-node subtree between shares and the other share's member
  reads both planted documents.
- **Wave 4 passed on 2026-09-22** against the contract's "Verification (the bar)", on the
  local stack rebuilt from the committed state: headless with the CLI (a member moving a
  note between two shares, the owner moving a folder into a private one, a member moving
  a note into a store of his own: each an undoable delete for the share's other member,
  the text intact on the new node, nothing of the private copy on the member's disk);
  in the desktop app on bob's identity (the drag between stores, the notice word for
  word in the status bar, "Recently Deleted..." with "Put Back", the editor following an
  open note into the other share); in the browser on carol's (Put Back, a new encrypted
  store, the drag between stores). No typed word or title on the hosted disk. The steps
  are in `scripts/local-stack/README.md`, "The move walk-through".
- **Two desktop bugs Joe reported the same day, fixed** (d3cc539): documents did not
  scroll (`min-height: 0` on the editor's box let it shrink to the pane), and the
  maximize and minimize buttons did nothing (no callbacks wired). Joe then reported no
  scrollbar is drawn: fixed (1d5d9be), the editor pane is a stacking context of its own
  so its scrollbar paints last.
- **Shipped as v0.3.0 with Joe's go-ahead the same evening** (see the top of this file).
  `placed_under` is a new key a v0.2.0 client does not write, which the repair rule
  tolerates (judged by lists), so no migration and no lockstep update this time; a v0.2.0
  client's plain move out of a share is put back by the newer devices, which is the
  contract. Joe's part: install v0.3.0 where he wants the new behaviour; nothing breaks
  on a device that stays on v0.2.0.
- **Next**: the follow-ups above (a `tests/common` harness, the web plain-to-plain
  transplant across endpoints, the partial-replica grouping limit if it ever matters),
  and whatever Joe reports from using v0.3.0.

## The ship, 2026-09-21

- Before the push: a fresh backup of the production accounts database
  (`bkp_1790030572153_df62963df8ca5e70`; `jkbase db backups`, `jkbase db restore`), both
  lock files agreeing on wasm-bindgen 0.2.128 and rinch c4845d3, the whole workspace green
  (587 tests, web 53).
- After it: the site, `/app/`, `/api/v1/health`, the JWKS and the releases endpoint answer
  200; the relay's two routes and `/rpc` answer 401 to the unauthenticated; the accounts
  service came up on the new schema and reads users; the hosted server opened every store
  and migrated the one plain store it holds ("Live smoke", 2 nodes). `jkbase rollback
  --version 18` is the way back for the services; a migrated plain store would then need
  `store.yrs.migrated` renamed back by hand.
- **Joe's part**: back up his own stores, install v0.2.0 on every device before it syncs
  (0.1.1 cannot open or sync a migrated store), and let each desktop sync once so its
  hosted twin receives the node documents; until a store's desktop has done that, the new
  web app shows that store's tree empty.
- Not watched yet: a real account signing in on production after the deploy (the PM has
  none); `jkbase logs --service cloud` after Joe's first sign-in is the check that old
  grant and store rows read cleanly under the new schema.

## Where things stood before the ship (2026-09-21, branch `node-document`)

- **The redesign Joe approved on 2026-09-18 is built.** Every node is one co-authored yrs
  document; there is no store document; sharing is a scoped grant on the owner's own
  documents. `cloud/phase-2b` (the share mirror) is the rejected cut, kept as a record,
  never merged. `master` is still v0.1.1 with the old design.
- **Verified by the PM against the real local stack on 2026-09-21** (accounts service,
  hosted server in JWT mode, three desktops with their own keystores):
  - Headless, through the CLI: the unhosted refusal sentence with nothing uploaded; host,
    share, invite; members see the share's name and "shared by", never the owner's store
    name; **with every owner device off, two members create, move, delete and write in the
    shared folder and see each other's changes, a document one creates is readable by the
    other at once**; a reader's writes are refused with the sentence; no typed word, title
    or share name on the hosted disk; nothing of the owner's unshared folders on a member's
    disk; the owner's tree has everything on its return; a note moved into the share reaches
    members (keys included) and stops reaching them once moved out; a role change, a second
    and third share of the same store, a removal and a stopped share each reach a member's
    machine within two minutes.
  - In the desktop app (rinch's debug server built from the cargo checkout and driven by a
    script; the configured rinch MCP server binary is missing on this machine): the owner's
    share badges, the Share dialog against the real RPCs (members, invite), the unhosted
    refusal verbatim in the dialog, a member's replica with several shared roots under one
    store row, a member typing in the app and the owner's app receiving it.
- **The browser pass was run on 2026-09-21** (the built-in browser, two accounts side by
  side on `127.0.0.1` and `localhost`, test passwords typed by the PM: they are fixtures
  of the local stack, never a real account's). Passed: a share listed under a share's
  name with "shared by" and never the owner's store name; a member typing, creating and
  renaming with the owner's desktop off, arriving on the other member's desktop and in the
  owner's page; the owner's rename arriving live in the member's page; a reader's document
  taking no typing, its menu disabled, and **nothing sent** (the documents' heads on the
  hosted server did not move); the editable share still working right after a refusal; a
  reload asking for the password and recovering everything, the keys of documents the page
  itself created included; after a restart of the hosted server the open page reconnected,
  subscribed again and received a desktop edit live; no typed word or title readable on
  the hosted disk.
- **Found by the browser pass:**
  - *Fixed, 9b25614:* **repair treated "not held here" as "missing".** A member's new note
    was unlisted by the owner's page (which had no key for it yet) and listed again by
    every device that held it, six times a second, 1048 appends in three minutes. Repair
    now acts on knowledge only (tombstones it holds), never on absence; the mirror case
    (a node under a parent not held being moved to the root) is gone with it.
  - *Fixed, 83df753:* **the owner's page held only the store key**, so it could not read
    what a member created until one of the owner's desktops added the store key's wrap. It
    now fetches the key of every share whose marker it holds (at open, at every connect,
    and when a marker or an unopenable blob turns up). Checked in the browser: the owner's
    page shows folders and notes members made while every owner desktop was off.
  - *Fixed, 83df753:* **a document created by someone else did not appear in an open page
    until it reconnected** (a notification carries the blob and not the document's key
    wraps). Such a document is now read again once, which brings its wraps. Checked live.
  - *Fixed, bbdf75f:* a child that became readable a moment after its never-opened
    folder's own change left the folder without a chevron (the app refreshed a parent only
    when its list was loaded). Checked live.
  - *Fixed:* Enter in the password field signs in or unlocks (a9b29a3); the web logs at
    INFO, so the app's own warnings are readable in the console (0a3d2f7); with several
    shares of one store the web names the row "Shared by <owner>", as the desktop does.
  - **The bar was run in the browser** with the owner's desktop off: the owner's page, a
    member's page and a member's desktop renamed, created, moved and deleted in one shared
    folder close together; both desktops ended with identical lists, both pages showed
    them, and no document kept gaining appends afterwards. The owner's desktop, switched
    on again (a binary built from committed code only), converged to the same lists with
    no repair of its own to make, and added the store key's wrap to every document the
    members had made. No title or typed word of any of it is readable on the hosted disk.
- **Found and fixed by that verification** (all committed): a member never learns the
  owner's store name; a new document's wrapped key rides its first `vaultAppend` and is
  stored with it under one lock (a lost answer used to leave a blob nobody could open,
  stalling every reader); the vault link asks the accounts service every two minutes
  whether the grant changed and reconnects with a fresh token (a role change used to wait
  for the token to expire, up to an hour); a second share renames the replica; a root a
  member no longer holds takes no edits on their replica; **access is judged per node**
  (every `Node` an RPC returns carries `access`; a replica holding one share as an editor
  and another as a reader used to let the app's editor take typing in the read-only
  document, shown and saved nowhere), and a role change reaches the running app; a share's
  member gets a member's Share dialog instead of the owner's management dialog. Both were
  checked again in the running app after the fix.

## Decided on 2026-09-21

- **A token per relayed store** (6d95e38). The relay hands a member's token to the owner's
  machine; the account's general token would have been good for the member's other stores
  at the hosted server for an hour. `POST /token` now mints `stores[].token`, the account's
  token with `stores` cut down to that one store, and the relay refuses any token naming
  another. The general token is unchanged.

## Decided by Joe on 2026-09-21, after the verification

- **A removed member's machine**: the PM's recommendation. The folder leaves the explorer
  with a one-line notice ("<title>" is no longer shared with you.), nothing is deleted from
  disk until the replica is removed, and a replica whose every share has ended stays as a
  row that says so and offers "Remove Replica...". Built and tested
  (`manifest.ended_roots`, `Store.ended_roots`, `StoreChangeKind::SharesEnded`); not yet
  looked at in the running app or the browser. A desktop learns of a removal within the
  two-minute grant check, a browser page at its next token refresh or reconnect.
- **Members see each other's addresses**: yes, as today. Who people are to each other in a
  share (nicknames, presence and the rest) is a session of its own, later.
- **The store's name in the clear on the hosted manifest**: fine (it was decided on
  2026-09-16 in `docs/CRYPTO_CONTRACT.md`; a relayed store sends no name at all).

## Waiting for Joe (both answered on 2026-09-21: the go-ahead given and used, the move contract approved)

1. **The go-ahead to merge and deploy.** Not a design question, only "now or not yet":
   `node-document` replaces `master`'s store format, and the change is one way. The first
   time the new version opens a store it rewrites it as node documents (`store.yrs` is kept
   as `store.yrs.migrated`), after which the old version cannot open it; the same happens
   to every hosted store when the new hosted server starts. So shipping means, in this
   order: back up Joe's own stores and the production stores directory; push (hosted
   server, accounts service and web app deploy together; the accounts database gets the
   new optional `HostedStore.tier` field); cut the desktop release (the standing rule) and
   update every device of Joe's before opening a store that another device syncs, because
   a device still on v0.1.1 cannot sync with a migrated store. Nothing is merged until Joe
   says so.
2. **Moving a node out of a share** (Joe, 2026-09-21: "if someone moves a node out of the
   share, it needs to count as an undoable delete", and, correcting the PM: "both the
   desktop and the web app should allow for multiple stores to be open at once", so there
   IS somewhere outside a share on a member's screen). The facts, checked in the code:
   both apps show several stores at once; a drag from one store onto another is ignored
   with a log line and nothing on screen (`app.rs`, "cross-store move not supported yet");
   a member who holds two shares of one store can move a node from one into the other
   today (`moveNode` judges the three documents, all of which are theirs to write), and
   for the first share's other members it vanishes with no undo; the owner can do the
   same into their private part; and a tampered member's client can point a node's
   `parent_id` outside the share, which the owner's devices then complete.
   **The design that follows (the PM's reading B, taken as Joe's decision unless he says
   otherwise; not built):** a move that crosses a share's boundary, to another share, to
   the owner's private part or to another store, is an ordinary delete in the share it
   leaves (a tombstone, which stays in that share's scope and which any editor there can
   undo) and a new node where it lands, made once and never kept in step (so it is no
   mirror); inside one share a move stays a move. Nothing ever leaves a scope, so no
   data-key rotation is needed, and a `parent_id` pointing out of a share is never
   completed by repair. A move between stores cannot be anything else (different stores
   hold different documents), which also gives the cross-store drag its meaning. To
   build: the boundary-aware move in `Tree`/the store layer (subtree copied with new ids,
   content and `data` included), repair refusing to adopt across a boundary, the drag
   between stores in both apps, and somewhere to see and undo what was removed from a
   share (there is no app surface for `undeleteNode` at all yet).

## Known limits (none blocks the design; each is a follow-up)

- A tampered member's client can move a node out of the share by setting its `parent_id`
  to a node outside it (the hosted server sees ciphertext; the owner's devices complete
  the move). See "Waiting for Joe", item 2.
- No data-key rotation when a node or a member leaves a share (they keep what they had;
  the server stops serving them more). Two owner devices giving the same keyless document
  a data key at once need a compare-and-set on `vaultSetDocKeys`.
- A removed member's open connection is judged by its token until it expires (an hour at
  most) if their client does not ask; an honest client asks every two minutes.
- A co-owner is never handed a share's key. The accounts service cannot delete the owner's
  own scoped key grant.
- `derive_kinds`, `DocShape`, `merge_updates` and `document_root` exist in both the server
  and the web client and belong in `pimble-crdt`. Uninitialised orphan node files (481 in
  the family store) are synced as harmless documents and should be purged at migration.
- `docs/ARCHITECTURE.md` still describes the store document in several sections (it says
  so at its top).
- The store row's badge is cut off when the replica's name is long ("Shared by <address>").

## Next

1. **The relay tier is built and verified** (`docs/RELAY_CONTRACT.md`, status and
   "Verification"): headless, in the desktop app and with a member in the browser. What
   is left of it is small: `wss://` has never run locally; a browser refused for its
   origin reads `owner offline`; the twin holds the whole store, not only what is shared.
2. Joe's decisions, then merge, deploy (the accounts database needs `HostedStore.tier`
   applied, and the hosted server and accounts service go together) and release.
3. ~~When rinch #832 (read-only editor switch) merges: `cargo update` the rinch crates in
   the root and in `web/`, and replace the interim read-only handling in
   `crates/pimble-app/src/editor.rs` with `set_read_only`.~~ Done on 2026-09-22 (the
   section at the top).

## A flake to watch

One full `cargo test --workspace` run on 2026-09-21 (made while two local stacks, two app
windows and a browser were running) ended with the `pimble-server` `auth` test target
failing without naming a test or printing a result line. The target passed alone (20 of
20), the whole server suite passed twice, and a second full workspace run was clean. The
relay agent saw one like it in `remote_mounts::a_mount_whose_source_link_is_down...`.
Both look like load. On 2026-09-22 the remote-mounts one
fired on CI for the v0.3.1 release commit (a 10 s `wait_for_mount_state` for the
`Cached` notification after the source server stops; nothing in that release touches
mounts or links, and the full release run had passed locally minutes before). The re-run passed.
**The remote-mounts one is explained and fixed on branch `rhypedb-pin`** (a real race,
not load: the top of this file). The `auth` one is still unexplained.

On 2026-09-23 CI for the v0.4.0 release commit failed with the `pimble-server` `vault_link`
test process dying of SIGSEGV six seconds after printing `15 passed` (so in teardown, not
in a test); the re-run passed, and 25 local runs of that binary were clean. It may be the
`auth` one's cause too (a server test process dying without a test to blame). A guess, not
checked: `cargo test --workspace` unifies pimble-app's `onnx-download` onto
`pimble-server`, so its test binaries link the static ONNX runtime, whose global state is
known to crash when torn down while its threads still run. To check: `cargo tree -p
pimble-server -e features` under the workspace, and a core dump from a failing run.

Also on 2026-09-23, on branch `links` (which does not touch `pimble-cloud`), one full
release run failed `pimble-cloud`'s `a_later_tunnel_replaces_the_earlier_one`: the test
expected the replaced tunnel's close frame and read a binary frame first ("expected a
close frame with a code, got Some(Binary([0, 0, 0, 2, 3]))",
`crates/pimble-cloud/tests/integration.rs:3565`). It passed 3 of 3 on its own. It looks
like a race in the test: a frame already on its way to the old tunnel arrives before the
close. The fix would be to skip non-close frames until the close, with a deadline.
The next full run passed that and failed `pimble-server`'s
`share::two_members_edit_the_same_folder_with_the_owners_server_stopped` instead ("a move",
a 10 s wait for Bob to see Carol's move inside the share; the target took 17 s against
its usual 9.5 s, so the machine was loaded). It passed 5 of 5 alone and the whole `share`
target 3 of 3. Plain moves are unchanged on `links` (`move_or_transplant` only gained the
store id a transplant's tombstones name). Load, most likely; the 10 s wait is the
candidate if it comes back.

## Process notes that cost time before

- Agents from an earlier session cannot be resumed after a restart: continue from
  `git diff` with a fresh agent. No history-changing git while an agent works in the tree.
- `pimble-cli` defaults to the person's own app on 7462. Use the wrappers in
  `scripts/local-stack/env.sh`; never the bare binary, never a broad `pkill`.
- The scratchpad does not survive a session: anything a later verification needs goes in
  `scripts/`.

## Earlier: where things stood on 2026-09-16 (master, before node documents)

- **`cloud/phase-1` is merged into `master`** (fast-forward; `master` is at the workflow
  and release commits, the later commits below are on `cloud/phase-1` and fast-forward
  cleanly). CI on GitHub runs on `master` pushes and is green.
- **Tag `v0.1.0`** is pushed (at `master`'s head). Two CI facts learned the hard way: the
  static ONNX Runtime that `onnx-download` links (ort-sys 2.0.0-rc.12) references glibc
  2.38 symbols, so every Linux job runs on `ubuntu-24.04` and **the shipped Linux binary
  needs glibc 2.38 or newer** (Ubuntu 24.04, Debian 13, Fedora 39; the keyword-only build
  has no such floor). The **Windows build fails in `rhypedb-storage`** (memmap2's
  `Mmap::advise` is Unix-only): fixed upstream as joeleaver/rhypedb#23, not merged; until
  the pin moves past it the Windows job is `continue-on-error` and the release publishes
  with the Linux package alone (the download page hides a missing platform). Check the
  release run: `gh run list --workflow Release`; the GitHub release should exist with
  `pimble-0.1.0-linux-x86_64.tar.gz`.
- **Desktop account UI is done** (`docs/DESKTOP_ACCOUNT_CONTRACT.md`, one agent, PM
  verification in the GUI against the local stack with rinch's TCP debug protocol driven
  by a script, since the rinch MCP server binary is missing on this machine). The contract's
  verification list passed: sign-in, restart, "Add Hosted Store...", "Host on Pimble
  Cloud...", live edits landing on the hosted disk as `PB` ciphertext, sign-out and
  sign-in again.
- **Two server bugs found by that verification, fixed with a regression test**
  (`adopting_a_hosted_replica_starts_no_plain_link_beside_its_vault_link`): an adopted
  vault replica also got a plain sync link (flapping "refused the credentials"), and a
  vault replica's manifest kept its placeholder root so a reopened replica showed "Node
  not found" and no children. See the CLAUDE.md section.
- **Production (v15, 2026-09-16 21:25 UTC):** Joe reported the password-recovery mail
  never reaching Resend. The service never called the mailer (no warning in the log); the
  route has four silent no-send outcomes (unknown address, unverified, no key material,
  a repeat within a minute), most likely the first: the 03:09 UTC cleanup deleted seven
  legacy accounts, so an account from before phase 2a is gone. v15 logs which outcome a
  recovery request hits and trims the address in the lookup. **Open:** ask Joe which
  address and when the account was created; read `jkbase logs --service cloud` after the
  next attempt.
- **2026-09-17: edits made while a vault link is down were never pushed** (Joe: the web's
  typing reached the desktop, the desktop's never reached the web). A reconnect pulled and
  pushed only never-seen documents; the lost edit made every later one from that device
  pending everywhere else. Fixed in `vault_link.rs` (`Progress`, `vault-link.json`, push
  of the diff since the known state on every reconnect; a replica from before the file
  pushes each document's whole state once, which is what heals an already-broken one) and
  in the web vault client (`catch_up` on every connect, resend after a failed append).
  "Unlink from Remote" now also stops a vault link. Tests: a cuttable TCP relay in
  `tests/vault_link.rs` (`env.relay.cut()`/`restore()`), two new regression tests.
- **2026-09-17: a snapshot could destroy what it did not contain.** The hosted server
  deletes every log entry at or below a snapshot's number, and both clients stamped a
  snapshot with the number of their own latest append, whatever they had applied below it
  (another device's append still in flight, or a blob that would not decrypt). The same
  "highest number seen" was the fetch cursor, so an entry below an own append was never
  fetched after a drop. Fixed with `pimble_rpc::VaultCursor` (`applied_through`: the
  largest n with every entry 1..=n reflected locally; an unapplied entry holds it): the
  desktop link and the web client fetch from it and snapshot only when it equals their
  own append's number; `sync.json`'s `last_seq` now holds exactly that value, and a
  replica from before (`vault-link.json` `cursor_version` below 1) reads every log once
  from the start. The server keeps a held snapshot over one that is not newer, and
  **ignores (but acknowledges) a snapshot whose request lacks `covers_prefix`**, which is
  every client built before this change. Tests: `a_snapshot_never_covers_an_entry_this_
  device_did_not_apply` (fails on the old rule: "snapshot at 200, entry 2"), the store and
  RPC-level guards, the cursor's unit tests.
- **2026-09-17: rinch is back on `main`** (`c4845d3`, which carries joeleaver/rinch#831, the
  collaboration caret fix) in the root `Cargo.toml`, `crates/pimble-app/Cargo.toml` and
  `web/Cargo.toml`, both locks at that revision with one `wasm-bindgen` (0.2.128). Joe had
  reported that one client backspacing the line the other's caret was on left that caret
  out in space: a remote change is a block-level replace and a caret inside the replaced
  paragraph was mapped to the start of the *next* one, and rinch-web refreshed the caret
  only from its input handlers. The pull request's branch was deleted at merge, which would
  have failed any fresh-checkout build (CI, the release, jkbase) of the commit that pinned it.
- **2026-09-17: v0.1.1 and a standing rule.** The public download was still v0.1.0, ten
  commits behind production and without the account UI. Joe: update the desktop builds
  every time we push a version (`docs/DEPLOY.md`, "A desktop release with every version";
  also a rule in `CLAUDE.md`). v0.1.1 is `master` with the pins on `main`.
- **Local verification stack for the desktop** (`tools/dev-proxy.js` is the proxy, `tools/rinch-debug.py` drives the GUI):
  rhypedb-server, `pimble-cli server` on 7463 in JWT mode with a token file, `pimble-cloud`
  on 8080 with `PIMBLE_CLOUD_PUBLIC_URL=http://127.0.0.1:8090`, a 60-line node reverse
  proxy on 8090 (`/api/*` to 8080, `/rpc` to 7463 with WebSocket upgrade; the vault link
  connects to the `rpc_url` the token endpoint reports, so a one-origin proxy is
  required), the desktop app with `XDG_CONFIG_HOME`/`XDG_DATA_HOME` in temp dirs (embedded
  server on 7462, so the hosted server must not be on 7462). A signup body is built with a
  tiny scratch crate over `pimble-crypto` (copy `build_signup_body` from
  `crates/pimble-cloud/tests/integration.rs`) and POSTed with curl; the verification link
  is in the service log. rinch's debug protocol: `~/.rinch/debug/*.json` names the port;
  4-byte big-endian length-prefixed JSON frames; handshake `{"protocol":"rinch-debug",
  "version":1}`; then `{"id":n,"method":"screenshot"|"click"|"type_text"|"key_press"|
  "dom_tree"|"query_selector",...,"params":{...}}` (see
  `crates/rinch-mcp-server/src/client.rs` in the cargo checkout).

## Where things stood before (2026-09-16 morning)

- Branch `cloud/phase-1`, not merged to `master`. Every phase 1 and 2a commit is on it.
- **Live on pimble.app (deployment v9, 2026-09-16 02:31 UTC): phases 1 and 2a.** The PM
  verified on production: signup at `/app/signup` with the recovery code, the real
  verification mail (readable through Resend's API: `GET /emails/{id}` returns the body),
  login, an encrypted store from the explorer's `+`, a note typed in the browser, and the
  hosted server holding only vault documents while refusing plain RPCs on that store with
  `-32005`. The web menu bar (File, Edit, View) renders. Push-to-deploy with
  `git push jkbase` (force when the platform's `main` diverged); the build cache works
  with the exclude lists (a site-only change rebuilds nothing else; a changed Rust target
  still takes 4 to 12 minutes).
- **Incident 2026-09-16 02:40 UTC:** deployment v10 (the legacy-user fix) crash-looped the
  accounts service at startup because its cleanup read every user row and a phase 1 row has
  no `verified` field either; rolled back to v9 within two minutes (`jkbase rollback
  --version 9 --force`). Lesson, now a rule: a startup migration or cleanup must never be
  able to stop the service from serving (log and continue), and production holds rows of
  three generations (phase 1, phase 1b verification, phase 2a keys), so every row read must
  treat later fields as optional.
- **Fixed and deployed 2026-09-16 03:09 UTC:** the accounts service reads rows of every
  generation with later fields optional, its startup cleanup removed the seven keyless
  accounts (logged), a cleanup error can no longer stop the service, and `kdf` answers the
  decoy for an unknown or legacy address.
- **2026-09-16 afternoon:** rinch PR #791 merged and both workspaces are back on `main`
  (deployed as v11). A live two-tab bug (a concurrent typist's edits lost in one direction)
  traced to the server never attributing vault appends: `vaultAppend` now carries a client
  id stamped on `VaultAppended`, the web client applies everything not attributed to
  itself, the desktop link drops echoes by identity first (convergence test with two
  servers racing). Verified on production (v12) by the PM with two tabs typing alternately.
  The `TypeError ... reading 'length'` console errors (rinch-web's keydown/keyup
  listeners casting non-keyboard events, triggered by autofill) are fixed by rinch PR #810,
  merged and deployed as v14 2026-09-16 20:49 UTC: the same unlock-and-mount sequence now
  logs zero errors. Two lessons from that deploy: a target's `exclude` list must never name
  a workspace member crate (cargo cannot load the workspace without every member
  manifest; the excludes are `site`, `docs`, `*.md`, `jkbase.toml`, `web` for the servers),
  and the platform's monthly build-minute quota (200 minutes by default) silently drops
  pushes once exhausted; Joe raised it. Account recovery is built in the accounts service (`/recover/start`,
  `/recover/{token}`, `/recover/{token}/complete`, `/me/password`, `/me/recovery-code`,
  `/recover/{token}/delete-account`, 36 tests) and the web pages are built (`/app/forgot`, `/app/recover?token=`, change password and a
  new recovery code on `/app/account`), verified against the real service with logged
  links; deployed as v13 and verified on production by the PM (recovery link through
  Resend, old code accepted, new code issued, old password refused, new password signs in,
  the encrypted note still decrypts).
  The server targets' cache inputs now exclude `web/` as well.
- **Production test account** (the PM's, delete when there is a way): `pm-live-2a@resend.dev`
  with the encrypted store "Live vault".
- **Decided (Joe, 2026-09-16):** the store display name stays plaintext; it is listed as
  visible metadata in the crypto contract.
- **rinch PR #791 merged 2026-09-16**; both workspaces track `main` again (`a27ae8e`, which also carries PR #810 (the keydown guard)). It
  carried the web menu bar, native context-menu suppression, a stale-handler fix and the
  context-menu portal closing with its scope.
- Workspace compiles with zero warnings. `cargo test --workspace --release`: 312 passed
  (the accounts tests need `~/dev/rhypedb/target/debug/rhypedb-server`; the harness now
  retries port races and caps concurrent stacks).

## Verify in five minutes

```bash
cargo check --workspace --all-targets      # expect zero warnings
cargo test --workspace --release --no-fail-fast   # pimble-cloud tests need ~/dev/rhypedb/target/debug/rhypedb-server
cargo build -p pimble-app -p pimble-cli --release   # build together: see follow-up 8
cd web && trunk build --release && cd ..   # the browser build
```

Cloud, headless: `crates/pimble-cloud/README.md` and `web/README.md` have the four-process
local stack (accounts service on 8080 in development-signing mode, `pimble-cli server`
with `--jwks http://127.0.0.1:8080/api/v1/.well-known/jwks.json --issuer
http://127.0.0.1:8080/api/v1 --allow-origin http://127.0.0.1:8081 --stores-dir ...`, the
site from a static server, `trunk serve` for the web app). Sign up on the site, create a
store on the account page, open `/app/`, edit in two tabs.

Headless remote mount, three servers on one machine (the binary is `target/release/pimble`
for the app, `pimble-cli` for the CLI). Give every server its own `XDG_CONFIG_HOME` and
`XDG_DATA_HOME` so replicas and credentials stay out of the real ones:

```bash
B=target/release/pimble-cli
XDG_CONFIG_HOME=/tmp/R/c XDG_DATA_HOME=/tmp/R/d $B server --addr 127.0.0.1:7463 --token-file /tmp/t &
r() { PIMBLE_SERVER=http://127.0.0.1:7463 PIMBLE_TOKEN=$(cat /tmp/t) $B "$@"; }
r create-store /tmp/b.pimble B; r create-node <B> <B-root> document Doc; r set-node-text <B> <doc> hello
XDG_CONFIG_HOME=/tmp/L/c XDG_DATA_HOME=/tmp/L/d $B server --addr 127.0.0.1:7464 &
l() { PIMBLE_SERVER=http://127.0.0.1:7464 PIMBLE_TOKEN= $B "$@"; }
l create-store /tmp/a.pimble A
l mount-remote-store <A> <A-root> http://127.0.0.1:7463 <B> --token $(cat /tmp/t)   # replica + mount
l mount-state <A> <mount>            # Live; Source remote: http://127.0.0.1:7463/
l list-children <A> <mount>          # B's doc, addressed by B
kill %1; sleep 3; l mount-state <A> <mount>    # Cached (last synced ...); show-node still answers
```

Two servers on one filesystem resolve a mount through `source_path` before any remote, so
to exercise the remote path headlessly either move the resolving server's data directory
(the hint goes dead) or drop the hint as `tests/remote_mounts.rs` does.

GUI: store root or node context menu > "Mount Remote Store Here..." (URL, masked token,
"List stores", pick, "Mount"). Kill the remote: the mount reads "(offline copy)" and its
documents still open; restart it: back to normal within the link's backoff. Restart the
app with only the local store in `state.json`: the mount resolves the replica by itself
and the replica relinks. Test the app with `XDG_CONFIG_HOME`/`XDG_DATA_HOME` pointing at
temp directories (symlink `~/.local/share/pimble/models` into the temp data dir).

## What was verified on 2026-09-15

`tests/remote_mounts.rs` (ten tests over two or three real servers): `source_remote`
recorded; resolution through `source_remote` and through the mounting store's own remote
with `Connecting` then `Live` and a `MountStateChanged` notification; `Cached` with
children still answering and back to `Live` after relinking; `Unavailable` with the URL in
the reason and a retry on the next resolution; `last_sync` persisted across a restart;
saved credentials used, missing ones reported as "refused the credentials"; two mounts of
one source producing one replica; a deleted mount no longer notified; an implicitly
reopened replica starting its link. `tests/sync.rs` 6b: an edit at the far end of a
three-server chain reaches the origin exactly once.

Headless, three servers (R token-protected with B; L mounting B from R into a local A; M
adding A from L with L's data directory moved so the path hint is dead): M resolved the
mount `Connecting` then `Live`; because M had no credential for R it fell back to A's own
remote, L, and replicated B from L (a chain R → L → M); killing R made L's mount `Cached`
while M stayed `Live` through L; edits propagated R → L → M and M → L → R after the
forwarding fix; `credentials.json` 0600, `sync.json` with `auth: none` and `last_sync`.

GUI against a token-protected `pimble-cli server` on 7463, app isolated in temp dirs:
"Mount Remote Store Here..." listed the remote's store and mounted it in one action (modal
closed, replica appeared synced, mount expanded to the source's children); a document
opened through the mount and a `set-node-text` on the remote appeared live in the editor;
killing the remote gave "(offline copy)" and an "offline" badge with the document still
open; restarting it cleared both within 2 s; restarting the app with only the local store
saved resolved the mount from the replica on disk, discovered the store, and relinked it
(this last step is what found the implicit-open link gap). "Paste Mount Here" enables
after "Copy as Mount Source" again.

## How the sessions work (keep doing this)

- The PM writes a contract first (`docs/*_CONTRACT.md`, moved to `docs/history/` when done),
  lands the cross-crate interface itself and commits it, splits the work so no two agents
  own the same function, and reviews every diff before committing. This phase ran two Opus
  agents (server + CLI + docs; app).
- What review and the PM's own passes found that the agents' tests did not: the replica a
  mount resolves implicitly never started its link (the GUI restart step); a chain of
  servers dropped edits at the middle hop (the old "never forward a sync-link-sourced
  change" rule); `set-node-text` replaced the document instead of editing it, so a replica
  showed both texts; "Paste Mount Here" never enabled (row data must change for rinch to
  re-render a row, and the re-render must be deferred past the menu close or rinch #714
  orphans the menu). Do the headless chain and the GUI restart yourself.
- Agents' idle notices often arrive after the report and repeat it; check the code, not the
  notice. An agent's broad `pkill -f pimble` will kill your servers too: tell them to match
  their own ports.
- `pkill -f`/`pgrep -f` match the shell running them; use a `[p]attern`.
- Never touch `/home/joe/dev/rinch`. rinch bugs go up as issues (latest: #714).

## Follow-ups, in rough priority

0. Done today: `v0.1.0` tagged, `cloud/phase-1` merged, the desktop account UI, account
   recovery and password change. Next: merge joeleaver/rhypedb#23, move the rhypedb pin
   (`cargo update -p rhypedb-storage` and the other rhypedb crates), drop
   `continue-on-error` from the Windows job and re-tag or tag `v0.1.1`; the desktop
   "Account..." modal could offer signup (today it only signs in; signup is on the web);
   move the unwrapped keys from `keys.json` to the OS keychain; then phase 2b sharing
   (`docs/CRYPTO_CONTRACT.md`, `docs/CLOUD_CONTRACT.md` "Phase 2: sharing").
0a. **Hosted build time.** `pimble-cli` compiles about a thousand crates including
   wasmtime (the plugin skeleton, `pimble-plugins`), and jkbase keeps no compile cache
   between builds, so every push costs about 12 minutes. Make wasmtime optional in
   `pimble-plugins` (the hosted server loads no plugins) and ask jkbase for a per-project
   `target/` cache. The wasmtime half is done (2026-11-02, plugins wave 0): wasmtime is
   behind `pimble-plugins`' `wasm-host` feature, off by default, and nothing links it.
   The jkbase cache half stays.
0b. **jkbase issues found on the first deploys** (Joe's platform, fix there): the trunk
   buildpack reads the wasm-bindgen version from the build-context root `Cargo.lock`, not
   the workspace containing `source` (both locks must agree for now); `[hosting]` is
   silently ignored once any `[sites.*]` exists (the README's kitchen-sink example shows
   both); a failed trunk target's log tail ends at cargo's "Finished" line, hiding trunk's
   own error; `jkbase deploy` stops polling after 12 minutes.
0c. **Web app notes:** jsonrpsee's wasm client reports connected before the socket opens
   (the backend now waits for `listStores` to answer); the desktop store-row menu after
   the `CAN_ADMINISTER_STORES` gate was verified by build and inspection, not by
   right-clicking a desktop row (agent A's embedded server port was taken at the time).
1. TLS for a self-run `pimble-cli server` (`wss://`). Tokens go over plain `ws://`; fine on a trusted LAN, not beyond it. The hosted server on jkbase is behind the edge's TLS already.
2. Two servers on one machine opening the same store directory (a mount resolved through
   `source_path` while another server holds the source) share `nodes/*.yrs` and fight over
   the rhypedb lock. A lock file per store directory, or refusing to open a directory
   another server holds, would make the same-machine case safe.
3. The app's embedded server trusts every local process (no token on loopback). Fine for a
   single-user machine; a multi-user one would want the app to use the server token file.
4. `getChildren` returns every child's full content bytes, and tree labels decode a yrs
   snapshot per node. A label/preview field from the server before big stores make it
   noticeable.
5. Every `applyEdit` writes `modified_at` into `store.yrs` (one store-document change per
   keystroke). Coalesce it.
6. A content update yrs can only stash as pending reports "unchanged", so the server
   neither relays nor flushes it until the missing update lands. A reconcile closes the gap.
7. A down link flaps `Syncing`/`Offline` on every backoff tick, sending two
   `SyncStateChanged` and two identical `MountStateChanged` per tick; the app dedups the
   latter by kind. Suppressing the flap at the link would be cleaner.
8. `pimble-cli` built on its own compiles `pimble-search` without `semantic`, so the same
   store's index schema flips between that binary and one built with the app.
9. `removeReplica` on a replica a mount depends on makes the next expansion of that mount
   recreate the replica in the background. Intended, but worth a confirmation in the app.
10. `updateNodeContent` still exists for the importer and tests; it is wrong for any node a
    replica already holds. Consider making the importer seed through `applyEdit` too and
    removing the RPC.
11. rinch #714: a `DropdownMenuItem` inside a reactive block never closes its `ContextMenu`;
    portals leak on unmount. Worked around (items always rendered, `disabled` at render
    time, row data changes for re-renders, bumps deferred past the menu close).
12. rinch repaint artifacts seen earlier (a strip below a shrunk modal, a stray line across
    the tree), and once, right after View > "Toggle Dark Mode", the status bar's
    "Connected" badge drew without its text until the next restart. None isolated;
    reproduce and file.
13. The Scrivener importer (2026-09-15) keeps bold, italic, underline, strike, links,
    text colour, highlight, sub/superscript, monospace-as-code, nested bullet and ordered
    lists, alignment and indent, and stylesheet or bold-and-larger headings. It reduces
    what the content model cannot hold: tables become one tab-separated paragraph per
    row, pictures are skipped, a line break is a paragraph break. Scrivener's comments
    and footnotes (`\Scrv_` groups) are not in this project's RTF and are untested.
14. The collaboration scope rejects block quotes, tables, images and hard breaks; lists
    are in scope and their toolbar buttons are back.
15. Cross-store drag-and-drop is ignored with a warning.
16. `pimble-client::get_nodes` (and the `getNodes` RPC) are unused.
17. A CLI `show-node | head` panics on a broken pipe; harmless, cosmetic.
18. Tree appearance (2026-09-15): per-node and per-store icon and colour, a picker with
    search over every Tabler icon and a tags field, Scrivener labels and icons imported,
    and a runtime dark/light toggle (View menu, persisted). Tags are editable in the
    picker but not shown in the tree (Joe: the label chips were noise).
19. A search hit for a node the tree has not loaded now opens the editor pane (it used
    to start the session with the pane hidden); worth a look at whether the tree should
    also expand to and select that node.

## Then the roadmap: links UI and backlinks, then plugins

`docs/RESTART_PLAN.md` §6 and `docs/ARCHITECTURE.md` "Phase 7: Linking & Navigation".
The index already stores backlinks (rhypedb relationships); the app has no link insertion
or backlink panel yet. Remote mounts are complete apart from replicating only the mounted
subtree, which needs partial replication first.
