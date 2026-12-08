//! The edits of a node's content: each an edit of the content's existing
//! history, answering the yrs delta it wrote, which the caller applies.
//!
//! # One writer per document, not one per edit
//!
//! An edit is recorded through a `rinch-editor-collab` session loaded from the
//! document's bytes. A session loaded fresh for each edit is a new yrs client for
//! each edit, and yrs squashes the runs one client writes in sequence but never
//! across clients: 200 edits of a 10,000-character note made it 85% heavier in
//! memory and 32% larger on disk than the same edits from one client
//! (docs/EFFICIENCY_STUDY.md, measured 2026-12-07). So every edit here takes the
//! document's **editor**, an `Option<Parked>` the caller keeps beside the
//! document (`NodeDoc` keeps its own): it resumes the parked session's identity,
//! and parks it again once the edit is recorded, so the edits a document gets
//! while it is held are one client's. Only the identity is kept between edits (a
//! client id and a clock), never a second copy of the document.
//!
//! Resuming is refused when the bytes do not hold exactly what the parked
//! client wrote (an edit whose delta never reached them, or a second writer with
//! the same identity; a lost edit that only deleted does not move the clock, so
//! it is not noticed, which is safe as no insertion is missing); the edit then
//! runs as a new client, which is always safe,
//! and parks that one. An edit that fails leaves no identity behind, so the next
//! one starts fresh too. Nothing else differs: the delta is the one a fresh
//! session would record, from another client id.

use std::rc::Rc;

use rinch_editor_collab::{CollabError, CollabSession, Parked};
use rinch_editor_core::{default_plugins, EditorState, Node, Schema};

use crate::blocks::{blocks_from_plain_text, build_doc, Block};
use crate::error::{CrdtError, Result};

fn collab(e: CollabError) -> CrdtError {
    CrdtError::Collab(e.to_string())
}

/// The session an edit of `current` (a document's whole state) records into: the
/// parked `editor` resumed, or a new client when there is none or it may not resume
/// from `current`. `editor` is empty afterwards, until [`park`] fills it.
pub(crate) fn editing_session(current: &[u8], editor: &mut Option<Parked>) -> Result<CollabSession> {
    if let Some(parked) = editor.take() {
        match parked.resume(current) {
            Ok(session) => return Ok(session),
            Err(refused) => tracing::debug!("edit as a new client: {refused}"),
        }
    }
    CollabSession::from_bytes(current).map_err(collab)
}

/// Keep `session`'s identity in `editor` for the next edit.
pub(crate) fn park(session: CollabSession, editor: &mut Option<Parked>) {
    *editor = Some(session.park());
}

/// The snapshot of a fresh projection of `model`, whose session's identity is parked
/// in `editor`.
fn seed_snapshot(schema: &Rc<Schema>, model: Node, editor: &mut Option<Parked>) -> Result<Vec<u8>> {
    let state = EditorState::create(schema.clone(), model, default_plugins());
    let session = CollabSession::new(&state).map_err(collab)?;
    let snapshot = session.snapshot();
    park(session, editor);
    Ok(snapshot)
}

/// The snapshot of a fresh projection of `blocks` (one empty paragraph when
/// there are none): the `content` blocks plus the format tag in `meta`, from a
/// new client id, which is parked in `editor`.
pub(crate) fn snapshot_from_blocks(blocks: &[Block], editor: &mut Option<Parked>) -> Result<Vec<u8>> {
    let schema = Rc::new(Schema::starter_kit());
    let model = build_doc(&schema, blocks)?;
    seed_snapshot(&schema, model, editor)
}

/// The delta that replaces the content in `current` (a document's whole state)
/// with one paragraph per line of `text`, as an edit of that content's history.
/// With `seed`, the document holds no projection yet and the delta is a fresh
/// snapshot instead (see [`crate::ContentDoc::replace_plain_text`]).
pub(crate) fn replacement_delta(
    current: &[u8],
    seed: bool,
    text: &str,
    editor: &mut Option<Parked>,
) -> Result<Vec<u8>> {
    let schema = Rc::new(Schema::starter_kit());
    let after = build_doc(&schema, &blocks_from_plain_text(text))?;
    if seed {
        return seed_snapshot(&schema, after, editor);
    }
    let mut session = editing_session(current, editor)?;
    let before = session.projected_doc(&schema).map_err(collab)?;
    session.record_local(&schema, &before, &after).map_err(collab)?;
    let delta = session.save_incremental().map_err(collab)?;
    park(session, editor);
    Ok(delta)
}

/// The delta that appends `blocks` after the content in `current` (a
/// document's whole state), as an edit of that content's history. With
/// `seed`, the document holds no projection yet and the delta is a fresh
/// snapshot of `blocks` alone.
pub(crate) fn append_delta(
    current: &[u8],
    seed: bool,
    blocks: &[Block],
    editor: &mut Option<Parked>,
) -> Result<Vec<u8>> {
    if seed {
        return snapshot_from_blocks(blocks, editor);
    }
    model_edit_delta(current, false, editor, |schema, before| {
        let added = build_doc(schema, blocks)?;
        let children: Vec<Node> = before.content().iter().chain(added.content().iter()).cloned().collect();
        Ok(before.copy_with_content(rinch_editor_core::Fragment::from_children(children)))
    })
}

/// The delta of `edit`, a function from the editor model of the content in
/// `current` (a document's whole state) to the model after, as an edit of that
/// content's history. With `seed`, the document holds no projection yet: `edit` is
/// given a blank document (one empty paragraph) and the delta is a fresh snapshot of
/// what it answers.
///
/// What `edit` leaves the same node is not touched: the projection's diff skips
/// blocks by identity and splices only the changed text inside a changed block, so a
/// concurrent edit anywhere else, or in the same paragraph outside the splice,
/// survives the merge.
pub(crate) fn model_edit_delta(
    current: &[u8],
    seed: bool,
    editor: &mut Option<Parked>,
    edit: impl FnOnce(&Rc<Schema>, &Node) -> Result<Node>,
) -> Result<Vec<u8>> {
    model_edit_steps(current, seed, editor, |schema, before| Ok(vec![edit(schema, before)?]))
}

/// [`model_edit_delta`] for an edit made of several steps: `edit` answers the
/// successive models after the one it is given, and each step is recorded against the
/// one before it, so an edit of several separate stretches (a whole-content rewrite
/// that keeps the blocks it did not change) records each stretch on its own and never
/// re-projects an unchanged block that sits between two changed ones.
pub(crate) fn model_edit_steps(
    current: &[u8],
    seed: bool,
    editor: &mut Option<Parked>,
    edit: impl FnOnce(&Rc<Schema>, &Node) -> Result<Vec<Node>>,
) -> Result<Vec<u8>> {
    let schema = Rc::new(Schema::starter_kit());
    if seed {
        let blank = build_doc(&schema, &[])?;
        let after = edit(&schema, &blank)?.pop().unwrap_or(blank);
        return seed_snapshot(&schema, after, editor);
    }
    let mut session = editing_session(current, editor)?;
    let mut before = session.projected_doc(&schema).map_err(collab)?;
    // A refusal from `edit` comes before anything is recorded: the session wrote
    // nothing, so its identity is kept for the next edit.
    let steps = match edit(&schema, &before) {
        Ok(steps) => steps,
        Err(refusal) => {
            park(session, editor);
            return Err(refusal);
        }
    };
    for after in steps {
        session.record_local(&schema, &before, &after).map_err(collab)?;
        before = after;
    }
    let delta = session.save_incremental().map_err(collab)?;
    park(session, editor);
    Ok(delta)
}
