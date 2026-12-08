//! One writer per document (`crate::content_edits`): the content edits a
//! document gets while it is held are one yrs client's, whether it is edited in
//! place or through a fresh copy per edit, and they still merge with whatever
//! anyone else wrote meanwhile.

use yrs::updates::decoder::Decode;

use super::*;
use crate::markdown::{MarkdownEdit, Quote};

const T0: &str = "2026-12-07T00:00:00Z";

fn note(md: &str) -> NodeDoc {
    let mut doc = NodeDoc::new();
    doc.init("document", "Note", None, T0).unwrap();
    doc.write_markdown(md).unwrap();
    doc
}

/// How many yrs clients wrote `doc`.
fn clients(doc: &NodeDoc) -> usize {
    yrs::Update::decode_v1(&doc.save()).unwrap().state_vector().len()
}

/// Every kind of content edit, once each, on `doc`.
fn every_kind_of_edit(doc: &mut NodeDoc, round: usize) {
    doc.append_markdown(&format!("Paragraph {round}.")).unwrap();
    doc.replace_text(&format!("Paragraph {round}."), &format!("Paragraph {round}, edited.")).unwrap();
    doc.edit_markdown(MarkdownEdit::ReplaceText { quote: Quote::alone("edited"), text: "changed" }).unwrap();
    doc.insert_markdown_after(&format!("Paragraph {round}, changed."), false, &format!("After {round}.")).unwrap();
    doc.append_blocks(&[crate::blocks::Block::plain(format!("Block {round}."))]).unwrap();
    let other = NodeDoc::from_plain_text(&format!("Joined {round}.")).unwrap();
    doc.append_content_of(&other).unwrap();
}

/// What a fresh session per edit cost before (pinned so the test below means
/// something): every edit was another client.
#[test]
fn a_fresh_copy_without_the_editor_writes_as_a_new_client() {
    let mut doc = note("Start.");
    let before = clients(&doc);
    for round in 0..3 {
        let mut copy = NodeDoc::load(&doc.save()).unwrap();
        let delta = copy.append_markdown(&format!("Paragraph {round}.")).unwrap();
        doc.apply_update(&delta).unwrap();
    }
    assert_eq!(clients(&doc), before + 3);
}

/// A document's content edits reuse its one editor: however many edits, of
/// whatever kind, the document gains no client. Fails if a new client per edit
/// comes back on any edit path.
#[test]
fn every_content_edit_reuses_the_documents_editor() {
    let mut doc = note("Start.");
    let before = clients(&doc);
    for round in 0..4 {
        every_kind_of_edit(&mut doc, round);
    }
    doc.replace_plain_text("All new.\nTwo lines.").unwrap();
    let at = doc.sticky_at_quote("lines").unwrap();
    doc.split_off(&at).unwrap();
    assert_eq!(clients(&doc), before, "{}", doc.markdown().unwrap());
    assert_eq!(doc.markdown().unwrap().trim(), "All new.\n\nTwo");
}

/// A refused edit writes nothing and keeps the editor.
#[test]
fn a_refused_edit_keeps_the_editor() {
    let mut doc = note("Start.");
    let before = clients(&doc);
    assert!(doc.replace_text("not in the note", "x").is_err());
    let at = doc.sticky_at_quote("Start").unwrap();
    assert!(doc.split_off(&at).is_err());
    doc.append_markdown("Next.").unwrap();
    assert_eq!(clients(&doc), before);
}

/// Edited through a fresh copy per edit, as `pimble_api` edits, with the
/// editor handed from the held document to the copy and back: one client.
#[test]
fn edits_through_a_copy_per_edit_reuse_the_lent_editor() {
    let mut held = note("Start.");
    let before = clients(&held);
    for round in 0..4 {
        let mut copy = NodeDoc::load(&held.save()).unwrap();
        if let Some(editor) = held.take_editor() {
            copy.lend_editor(editor);
        }
        let sv = copy.state_vector();
        every_kind_of_edit(&mut copy, round);
        held.apply_update(&copy.diff_since(&sv).unwrap()).unwrap();
        held.lend_editor(copy.take_editor().expect("the copy parks its editor"));
    }
    assert_eq!(clients(&held), before);
}

/// An editor whose last edit never reached the document it is lent to is not
/// used (its next writes would reuse ids the document lacks): the edit writes
/// as a new client, and everything still merges.
#[test]
fn an_editor_whose_edit_was_lost_is_not_resumed() {
    let mut held = note("Start.");
    let before = clients(&held);
    let mut copy = NodeDoc::load(&held.save()).unwrap();
    copy.lend_editor(held.take_editor().unwrap());
    let _lost = copy.append_markdown("Lost on the way.").unwrap();

    let mut next = NodeDoc::load(&held.save()).unwrap();
    next.lend_editor(copy.take_editor().unwrap());
    let delta = next.append_markdown("Arrives.").unwrap();
    held.apply_update(&delta).unwrap();
    assert_eq!(clients(&held), before + 1);
    assert_eq!(held.markdown().unwrap().trim(), "Start.\n\nArrives.");
}

/// A document edited by its parked editor and a peer editing the same note at
/// the same time, each edit crossing the other's: both converge on every edit,
/// as two live editors do.
#[test]
fn concurrent_edits_with_a_peer_still_merge() {
    let mut mine = note("Shared one.\n\nShared two.");
    let mut theirs = NodeDoc::load(&mine.save()).unwrap();
    let before = clients(&mine);
    for round in 0..4 {
        let was = if round == 0 { "Shared one.".to_string() } else { format!("Shared one {}.", round - 1) };
        let from_me = mine.replace_text(&was, &format!("Shared one {round}.")).unwrap();
        let from_them = theirs.append_markdown(&format!("Theirs {round}.")).unwrap();
        // Each edit was made before the other arrived.
        mine.apply_update(&from_them).unwrap();
        theirs.apply_update(&from_me).unwrap();
        // The text of the other's edit is the next quote: the editor resumes
        // over the peer's edits.
        let from_me = mine.replace_text(&format!("Theirs {round}."), &format!("Theirs {round}, seen.")).unwrap();
        theirs.apply_update(&from_me).unwrap();
    }
    assert_eq!(mine.markdown().unwrap(), theirs.markdown().unwrap());
    let md = mine.markdown().unwrap();
    assert!(md.starts_with("Shared one 3.\n\nShared two."), "{md}");
    for round in 0..4 {
        assert!(md.contains(&format!("Theirs {round}, seen.")), "{md}");
    }
    // The peer wrote as one more client (its own editor); mine as none.
    assert_eq!(clients(&mine), before + 1);
}
