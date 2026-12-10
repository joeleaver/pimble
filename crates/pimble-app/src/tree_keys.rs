//! The explorer's keyboard (docs/TREE_CONTRACT.md "The keyboard"). rinch's
//! Tree moves the cursor (the arrows, Home, End, `*`, type-ahead) and offers
//! every key here first; this binds Pimble's own: opening, renaming, making
//! nodes, moving them (Alt+Shift+arrows, judged and sent exactly as a drop
//! is, by `tree_drop::plan_drop`), deleting, cut and paste, handing the
//! keyboard back to the document, and the two the Tree leaves to the app
//! since rinch #3062 (`tree_pages`): PageUp and PageDown (a page of rows,
//! the document following the cursor) and Ctrl+A (the cursor row's
//! siblings).

use pimble_core::Place;
use rinch::prelude::{untracked, DropZone, TreeDrop, TreeKey, TreeMove, TreeSlot, UseTreeReturn};

use crate::protocol::BackendCommand;
use crate::state::{parse_tree_value, AppStore};
use crate::tree_drop::{plan_drop, send_plan, DropHint, DropPlan};
use pimble_core::plan::BESIDE_A_STORE;

/// What a key does, before anything is done: pure, so the map is tested on
/// its own.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Action {
    /// Give the cursor row's document the keyboard (opening it first).
    Enter,
    OpenInSplit,
    Rename,
    NewSibling,
    NewChild,
    Move(TreeMove),
    Delete,
    Cut,
    /// Paste the cut row after the cursor row, or (`into`) inside it, last.
    Paste { into: bool },
    CopyLink,
    /// Give up the keyboard (or drop a cut first).
    Escape,
    /// The cursor a page of rows down (or up).
    Page { down: bool },
    /// Select every row at the cursor's level under its parent.
    SelectSiblings,
}

/// The binding of `key` with these modifiers, or `None` for a key that is
/// the Tree's own or nobody's.
pub(crate) fn action(key: &str, ctrl: bool, shift: bool, alt: bool) -> Option<Action> {
    Some(match (key, ctrl, shift, alt) {
        ("Enter", false, false, false) => Action::Enter,
        ("Enter", true, false, false) | ("Enter", false, false, true) => Action::OpenInSplit,
        ("Enter", true, true, false) | ("Insert", false, false, false) => Action::NewSibling,
        ("Enter", true, false, true) => Action::NewChild,
        ("F2", false, false, false) => Action::Rename,
        ("ArrowRight", false, true, true) => Action::Move(TreeMove::Indent),
        ("ArrowLeft", false, true, true) => Action::Move(TreeMove::Outdent),
        ("ArrowUp", false, true, true) => Action::Move(TreeMove::Up),
        ("ArrowDown", false, true, true) => Action::Move(TreeMove::Down),
        ("Delete", false, false, false) => Action::Delete,
        ("x" | "X", true, false, false) => Action::Cut,
        ("v" | "V", true, shift, false) => Action::Paste { into: shift },
        ("c" | "C", true, false, false) => Action::CopyLink,
        ("Escape", false, false, false) => Action::Escape,
        ("PageDown", false, false, false) => Action::Page { down: true },
        ("PageUp", false, false, false) => Action::Page { down: false },
        ("a" | "A", true, false, false) => Action::SelectSiblings,
        _ => return None,
    })
}

thread_local! {
    /// The rows cut with Ctrl+X (the selection, or the cursor row), waiting
    /// for Ctrl+V.
    static CUT: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) fn cut_rows() -> Vec<String> {
    CUT.with(|c| c.borrow().clone())
}

pub(crate) fn set_cut(store: AppStore, values: Vec<String>) {
    // A found row's place is not changed from where it was found
    // (docs/QUERY_METANODES_CONTRACT.md section 4).
    if let Some(found) = crate::state::first_found(&values).filter(|_| !pimble_core::plan::FoundRowAction::Cut.allowed()) {
        crate::events::show_notice(store, found.refusal);
        return;
    }
    let hint = match values.as_slice() {
        [] => None,
        [one] => Some(format!("Cut {}. Ctrl+V puts it after a row, Ctrl+Shift+V into one.", label_of(store, one))),
        many => Some(format!("Cut {} items. Ctrl+V puts them after a row, Ctrl+Shift+V into one.", many.len())),
    }
    .map(|line| DropHint { line, warning: None, refused: false });
    CUT.with(|c| *c.borrow_mut() = values);
    store.drop_hint.set(hint);
}

/// The text a row is found by when typing its first letters, and named by.
pub(crate) fn label_of(store: AppStore, value: &str) -> String {
    match parse_tree_value(value) {
        Some((s, Some(n))) => store.display_label(s, n),
        Some((s, None)) => store
            .get_store_signal(s)
            .map(|sig| untracked(|| sig.with(|st| st.name.clone())))
            .unwrap_or_default(),
        None => String::new(),
    }
}

/// The mount-path suffix of a tree value (what follows the node's own
/// address), which a sibling at the same level shares.
fn suffix(value: &str) -> String {
    value.find('/').map(|at| value[at..].to_string()).unwrap_or_default()
}

/// Paste the cut rows inside `row`, last: a row menu's Paste
/// (docs/MENUS_CONTRACT.md section 3.1), judged as a drop is.
pub(crate) fn move_cut_into(store: AppStore, row: &str) {
    let cut = cut_rows();
    if cut.is_empty() {
        return;
    }
    let drop = TreeDrop {
        dragged: cut,
        parent: Some(row.to_string()),
        slot: TreeSlot::Last,
        over: row.to_string(),
        zone: DropZone::Inside,
    };
    set_cut(store, Vec::new());
    deliver(store, &drop);
}

/// Send what a drop-shaped move plans, or say why not. A key that would put
/// a node beside a store (outdenting the top level) does nothing.
fn deliver(store: AppStore, drop: &TreeDrop) {
    match plan_drop(store, drop) {
        DropPlan::Refused(hint) if hint.line == BESIDE_A_STORE || hint.line == crate::tree_drop::STORES_SIDE_BY_SIDE => {}
        DropPlan::Refused(hint) => crate::events::show_notice(store, hint.line),
        plan => {
            send_plan(store, plan);
        }
    }
}

/// The Tree's `onkey`: `true` when the key was Pimble's.
pub(crate) fn on_key(store: AppStore, tree_state: UseTreeReturn, key: &TreeKey) -> bool {
    let Some(action) = action(&key.key, key.ctrl, key.shift, key.alt) else { return false };
    if key.meta {
        return false;
    }
    let cursor = key.cursor.clone();
    // On a grouping row ("Themes") Enter opens or closes it; what
    // acts on a node acts on none there (docs/THEMES_CONTRACT.md 3.1a).
    if crate::state::is_internal_group(&cursor) {
        match action {
            Action::Enter => {
                crate::app::toggle_group(store, tree_state, &cursor);
                return true;
            }
            // Not a node: nothing to rename, split, make in, move or link.
            Action::Rename | Action::OpenInSplit | Action::NewChild | Action::Move(_) | Action::CopyLink => return true,
            _ => {}
        }
    }
    match action {
        Action::Enter => {
            let pane = store.focused();
            if untracked(|| store.pane(pane).selected.get()).as_deref() != Some(cursor.as_str()) {
                crate::app::open_node(store, tree_state, cursor.clone());
            }
            keyboard_to_document(store, pane, cursor, 40);
        }
        Action::OpenInSplit => crate::app::open_in_split(store, tree_state, cursor),
        Action::Rename => {
            crate::app::start_rename(store, tree_state, &cursor);
        }
        Action::NewSibling | Action::NewChild => new_node(store, key, action == Action::NewChild),
        Action::Move(movement) => {
            if let Some(drop) = key.drop_for(movement) {
                deliver(store, &drop);
            }
        }
        Action::Delete => {
            // The selection, or the cursor row; nodes only, all or none.
            let Some(nodes) = crate::tree_view::deletable(store, key.carried()) else { return true };
            // The cursor goes on to the row below what is deleted (or
            // above) before it is gone, so the keyboard stays in the tree.
            if let Some(next) = key.below.clone().or_else(|| key.above.clone()) {
                tree_state.controller.set_cursor(&next);
                tree_state.controller.set_selection([next.clone()]);
                tree_state.controller.focus();
            }
            for (s, n) in nodes {
                store.send(BackendCommand::DeleteNode { store_id: s, node_id: n });
            }
        }
        Action::Cut => {
            let rows: Vec<String> = key.carried().iter().filter(|v| matches!(parse_tree_value(v), Some((_, Some(_))))).cloned().collect();
            if !rows.is_empty() {
                set_cut(store, rows);
            }
        }
        Action::Paste { into } => {
            let cut = cut_rows();
            if cut.is_empty() {
                // Nothing cut: a straight paste into the cursor row.
                crate::pasting::paste_straight(store, &cursor);
                return true;
            }
            let drop = TreeDrop {
                dragged: cut,
                parent: if into { Some(cursor.clone()) } else { key.parent.clone() },
                slot: if into { TreeSlot::Last } else { TreeSlot::After(cursor.clone()) },
                over: cursor,
                zone: if into { DropZone::Inside } else { DropZone::After },
            };
            set_cut(store, Vec::new());
            deliver(store, &drop);
        }
        Action::CopyLink => crate::app::copy_rows(store, key.carried()),
        Action::Escape => {
            let several = untracked(|| tree_state.selected.with(|s| s.len() > 1));
            if !cut_rows().is_empty() {
                set_cut(store, Vec::new());
            } else if several {
                // Back to the one row the keyboard is on.
                tree_state.controller.set_selection([cursor]);
            } else {
                crate::pane_view::give_keyboard_to(store, store.focused());
            }
        }
        Action::Page { down } => crate::tree_pages::page(store, tree_state, &cursor, down),
        Action::SelectSiblings => crate::tree_pages::select_siblings(store, tree_state, &cursor),
    }
    true
}

/// Give pane `pane`'s editor the keyboard once it shows `value` (a node the
/// cursor had not rested on long enough to open yet loads first), looking
/// again every 50 ms, `tries` more times; a folder, which opens no editor,
/// leaves the keyboard in the tree.
pub(crate) fn keyboard_to_document(store: AppStore, pane: crate::panes::PaneId, value: String, tries: u32) {
    let state = store.pane(pane);
    let showing = untracked(|| state.selected.get()).as_deref() == Some(value.as_str());
    if !showing {
        return;
    }
    // A pane still waiting for its document shows the text it showed
    // before, which is not where the keyboard is meant to go.
    if untracked(|| state.show_editor.get()) && crate::pane_view::opening::waiting(store, pane).is_none() {
        crate::pane_view::give_keyboard_to(store, pane);
    } else if tries > 0 {
        let _ = rinch::core::set_timeout(50, move || keyboard_to_document(store, pane, value, tries - 1));
    }
}

/// A new node after the cursor row (or inside it, last), named at once and
/// opened in the focused pane.
fn new_node(store: AppStore, key: &TreeKey, child: bool) {
    // Beside a found row: one of its metanode's own children, after them
    // (nothing is put at a found row's place, section 4).
    if let (false, Some(found)) = (child, crate::state::found_row(&key.cursor)) {
        let Some((s, parent)) = crate::tree_view::create_parent_of_row(store, &found.metanode_row) else { return };
        crate::state::set_pending_create(s, parent, suffix(&found.metanode_row));
        store.send(BackendCommand::CreateNode { store_id: s, parent_id: Some(parent), title: String::new(), init: None, place: Place::Last });
        return;
    }
    let target = if child { Some(key.cursor.clone()) } else { key.parent.clone() };
    let Some(parent_value) = target else { return };
    // Under a store row: its root. Under a mount: the node it mounts, as a
    // drop into one does.
    let Some((s, parent)) = crate::tree_view::create_parent_of_row(store, &parent_value) else { return };
    let place = if child {
        Place::Last
    } else {
        match parse_tree_value(&key.cursor) {
            Some((_, Some(anchor))) => Place::After(anchor),
            _ => Place::Last,
        }
    };
    // Its tree value: a sibling sits at the cursor row's mount level; a child
    // of a mount row one level deeper, under that mount.
    let level_suffix = match parse_tree_value(&key.cursor) {
        Some((ms, Some(mn))) if child && store.is_mount(ms, mn) => format!("{}/{ms}_{mn}", suffix(&key.cursor)),
        _ => suffix(&key.cursor),
    };
    crate::state::set_pending_create(s, parent, level_suffix);
    store.send(BackendCommand::CreateNode { store_id: s, parent_id: Some(parent), title: String::new(), init: None, place });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_map() {
        assert_eq!(action("Enter", false, false, false), Some(Action::Enter));
        assert_eq!(action("Enter", true, false, false), Some(Action::OpenInSplit));
        assert_eq!(action("Enter", false, false, true), Some(Action::OpenInSplit));
        assert_eq!(action("Enter", true, true, false), Some(Action::NewSibling));
        assert_eq!(action("Insert", false, false, false), Some(Action::NewSibling));
        assert_eq!(action("Enter", true, false, true), Some(Action::NewChild));
        assert_eq!(action("F2", false, false, false), Some(Action::Rename));
        assert_eq!(action("ArrowRight", false, true, true), Some(Action::Move(TreeMove::Indent)));
        assert_eq!(action("ArrowLeft", false, true, true), Some(Action::Move(TreeMove::Outdent)));
        assert_eq!(action("ArrowUp", false, true, true), Some(Action::Move(TreeMove::Up)));
        assert_eq!(action("ArrowDown", false, true, true), Some(Action::Move(TreeMove::Down)));
        assert_eq!(action("Delete", false, false, false), Some(Action::Delete));
        assert_eq!(action("x", true, false, false), Some(Action::Cut));
        assert_eq!(action("v", true, false, false), Some(Action::Paste { into: false }));
        assert_eq!(action("V", true, true, false), Some(Action::Paste { into: true }));
        assert_eq!(action("c", true, false, false), Some(Action::CopyLink));
        assert_eq!(action("Escape", false, false, false), Some(Action::Escape));
        assert_eq!(action("PageDown", false, false, false), Some(Action::Page { down: true }));
        assert_eq!(action("PageUp", false, false, false), Some(Action::Page { down: false }));
        assert_eq!(action("a", true, false, false), Some(Action::SelectSiblings));
        assert_eq!(action("A", true, false, false), Some(Action::SelectSiblings));
    }

    /// The Tree's own keys, and the ones nobody binds, are not taken here.
    #[test]
    fn the_trees_keys_pass_through() {
        for key in ["ArrowDown", "ArrowUp", "ArrowLeft", "ArrowRight", "Home", "End", "*", "a"] {
            assert_eq!(action(key, false, false, false), None, "{key}");
        }
        assert_eq!(action("Tab", false, false, false), None, "Tab is left alone");
        assert_eq!(action("ArrowDown", false, true, false), None, "Shift+arrows are wave 3's");
        assert_eq!(action("PageDown", false, true, false), None, "Shift+PageDown is nobody's");
        assert_eq!(action("a", true, true, false), None, "Ctrl+Shift+A is nobody's");
    }

    #[test]
    fn a_sibling_shares_the_rows_mount_suffix() {
        assert_eq!(suffix("node_a_b"), "");
        assert_eq!(suffix("node_a_b/c_d"), "/c_d");
    }
}
