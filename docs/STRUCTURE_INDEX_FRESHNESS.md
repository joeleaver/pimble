# Structure index freshness: how a client's entries stay current

Part of `docs/STRUCTURE_INDEX_CONTRACT.md` (Step 1 of the efficiency plan), split out so
each file stays readable. That contract's section 2.1 defines the server's counter
(`EntryVersion { epoch, seq }`, taken for document-part changes and for judgement-input
changes), section 2.2 the two parts of a `NodeEntry` (the document part with its `version`,
the judgement with its `as_of`), section 6.1 what the server sends, and section 9 the
tests that pin every rule here. Line numbers are at `develop` `cf41328`.

Why two clocks: an entry's document part is a function of one node document, the same for
every principal, and changes only when that document does. Its judgement (`access`,
`attachments`) is per principal and changes with no document changing: a role, a
read-only root, an attachment elsewhere. Earlier drafts stamped the entry with one
version that left the judgement out and refused an equal one, so a `Rejudge` answer for a
node whose document had not changed was dropped and a pane never locked; and a rule that
dropped "the old epoch" on resubscribe could drop the resubscribe's own answer on a plain
reconnect. The rules below hold each part to its own clock and say exactly when an epoch
is adopted.

## 1. The rule

The goal: a held entry is never older than the server's, in either part, whatever order
answers and notifications arrive in, across reconnects, server restarts and a new leader
worker in the browser. Answers (`allEntries`, `getEntries`, `listEntries`, `matchNodes`)
are read under the read lock and can arrive after a notification that carried a newer
entry, and after a change that made their judgement wrong, so nothing is taken because it
arrived last. `HeldStore` keeps, per store:

- `session`: a number from one process-wide counter, taken at the subscription's ack:
  when `backend.subscribe` returns (`api/subscriptions.rs:164`), the server has
  registered the stream's sink, so every change made after that is on the stream, and in
  that same step the store is marked live. `None` while it is not live (`lost`, never
  subscribed, or subscribing and not yet acked). Every request takes the next value of the
  same counter when it is sent (`asked_at`), so no two values are equal: a request sent in
  the gap between asking to subscribe and the ack has `asked_at < session`, and its answer
  is never taken (rule 1), however late it arrives.
- `epoch`: the epoch of the current session, adopted from the first message of the
  session that carries one (an answer's `epoch`, a notification's `at`).
- `floor` per held node (`Judged.needed`, with a store-wide floor beside it): the lowest
  `as_of` a judgement must have to be current, raised by what the client hears (rule 6).

and per held entry, its `version`, its judgement and the `session` the judgement was
taken in. The rules:

1. **Only the current session's messages are taken.** An answer is taken into store S
   only when S is live and S's session began before the request was sent
   (`session < asked_at`); a notification only from S's current subscription stream (each
   stream's events are tagged with the session that made it, so an ended stream's tail is
   dropped). A call whose answer is not taken asks again, once per new session; it never
   hands its caller, or the app's rows, an answer that was not taken.
2. **One epoch per session.** Every message taken in a session has the session's epoch.
   A message of another epoch in a live session means the store was reopened under the
   subscription, which `closeStore` rules out (contract 6.1); the client treats it as
   `lost` and resubscribes, so it is never compared.
3. **The document part** of an incoming entry (an answer's or a notification's) replaces
   the held one when the held `version.epoch` is not the session's epoch (held from before
   a restart), or when the incoming `version.seq` is greater. An equal `seq` in one epoch
   is the same document part and is kept. This compares document parts only: an answer
   whose document part is refused still offers its judgement to rule 4.
4. **The judgement** comes only from answers (a notification's entry has none, and its
   arrival leaves the held judgement as it is). It replaces the held one when the held
   one was taken in an earlier session, or when the incoming `as_of.seq` is at least the
   held one's. Equal replaces: in one session two answers with the same `as_of` read the
   same state (contract 2.1), so replacing changes nothing, and a stale answer can never
   match a newer one's `as_of` without having read the same state.
5. **A judgement is current** when it was taken in this session and its `as_of.seq` is at
   least the node's floor. `HeldStore::fresh` answers this, and a read of a node whose
   judgement is not current asks `getEntries` for it (as `fresh` makes reads fetch today).
6. **What raises a floor**, each to the notification's `at.seq`: `AccessChanged` and
   `SharesEnded` raise the store-wide floor; `AttachmentChanged` raises the host's;
   `NodeMoved` raises the moved node's subtree as held. For a move, `HeldStore::inherit`
   (`held.rs:158`) derives the held subtree's access from its new parent, as today, and
   stamps that judgement `as_of = at` when the parent's own judgement is current at or
   after `at`; a node it cannot derive keeps the raised floor and is asked. The client
   learns of a change only after the server made it, so a request sent after hearing it is
   answered with `as_of` at or above the floor (contract 2.1).
7. **Entries that are no longer answered go.** The resubscribe's refresh (section 2)
   answers every held id the principal may still read, as of its `as_of`. A held id it
   covers (one it named, or any for `allEntries`, which answers tombstones too, as
   `getEntries` with `include_deleted` does) and does not answer is removed and marked
   `absent`, as an id asked for and not handed over is today, unless the held entry is of
   the session's epoch with a `version.seq` above the answer's `as_of.seq`: that node was
   heard of on the stream after the answer was read (made, or put back), and stays.

## 2. Resubscribing and `Rejudge`

**Resubscribing.** When the subscription is remade (`api/subscriptions.rs:140-196`), the
new session starts with every judgement not current (rule 5), and both kinds of held
state are brought up to date:
- entries: a `complete` store asks `allEntries` again, any other asks `getEntries` (with
  `include_deleted`) for the ids it holds, after the subscription is live, so that a
  change made between the two is in the answer or on the stream;
- documents in the `DocCache`: reconciled by state vector, exactly as held documents are
  today (`backend.sync` with their state vectors, `subscriptions.rs:184-196`, the diffs
  merged and `Change::Resynced` kept). Without it a cached document would miss the edits
  made while nothing was heard, every later update to it would park as missing, and a
  caller such as an MCP agent would edit stale text.

**`Rejudge`.** `Pimble::rejudge` (`view.rs:226`) asks `getEntries` for the named nodes; the
answers arrive judged, nothing whole is fetched, and rule 4 takes their judgements whatever
their document parts' `seq`. The app sends it when a store's access changes
(`events/stores.rs:50,224`, `events/sync.rs:89`); `pimble_api` also queues
`Change::AccessChanged { store }` when it hears `AccessChanged`, so that every client of the
API (the app, MCP agents, plugins) learns it from its own subscription, and the app sends
`Rejudge` for that too. `held_now` (`view.rs:143`) answers the held entry and its
judgement; it never fetches.

## 3. Walked through

- **A role drops from editor to reader** on a member's desktop. `grant::refresh` writes
  `sync.json` and takes `seq` 41 under the write lock; the server broadcasts
  `AccessChanged { at: (e, 41) }`. The client raises the store's floor to 41: every held
  judgement (`as_of` 40 or lower) is no longer current. The app's `Rejudge` answer is read
  after the change, so `as_of >= 41` and access `Read`; the document parts are unchanged
  (equal `seq`, kept by rule 3) and the judgements are replaced by rule 4. The pane locks
  (`pane_view/pane.rs` reads `node_access`). A `getEntries` read at 40 (still `Edit`) that
  arrives after the `Rejudge` answer is refused by rule 4 (40 < 41); one that arrives
  before it is taken but not current (40 < floor 41), so nothing reads it as current.
- **A grant changes while the client is disconnected** (from the app's own server, or the
  member's link connects again with a fresh token). Nothing is heard, but the reconnect is
  a new session: no judgement is current (rule 5), the refresh's answers replace every
  judgement whatever their `as_of` (rule 4, earlier session), and that holds even when the
  counter did not move, as when a JWT principal's grant changed on the hosted server.
- **A reconnect to the same, still running server.** The epoch is unchanged and is adopted
  again by the new session. Nothing is dropped for its epoch: the refresh's entries replace
  held ones whose `seq` they pass (a rename made while disconnected) and leave the rest,
  and their judgements replace all held ones. An answer to a request sent before the
  reconnect is not taken (rule 1).
- **A server restart.** A new connection, so a new session, and a new epoch, adopted from
  the session's first message. Every held entry is of the old epoch, so the first entry of
  the new epoch for each node replaces it whatever its `seq` (rule 3; `seq` started again
  at 0), notification or answer; within the new epoch `seq` orders them. Held ids the
  refresh does not answer go (rule 7).
- **A different leader worker in the browser.** When the leader tab goes, the page's
  `MessagePort` to its worker closes and the page reaches the new leader's worker, which
  runs its own server and opened the stores itself: a new connection and new epochs, so
  exactly a server restart. A message from the old port belongs to an ended session and is
  dropped (rule 1).
- **A store closed and opened again** on a running server. Closing ended the subscription
  (contract 6.1): the store is `lost`, the next read resubscribes, and the reopened
  store's epoch is new: a server restart for that store alone.
- **Mounts.** `listEntries` through a mount answers the source store's entries under the
  source's `store_id`, with the source's `epoch` and `as_of`; they are held in the source
  store's `HeldStore` and judged by the rules with the source's session. Rule 1 is why
  `asked_at` is a process-wide counter: the client learns which store answered only from
  the answer, and takes it only if that store's session began before the request. If the
  source is not live yet, the client subscribes to it (`ensure_live`) and asks
  `getEntries` of the source for those ids. The source's `AccessChanged` raises the
  source's floor; the mount node itself is the mounting store's.
