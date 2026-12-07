//! Typing, grouping, duplicating, and locked layers.

use super::*;

pub(super) fn rect_element(x: f32) -> NewElement {
    NewElement::new(Kind::Rect, Geom::Rect(Rect::new(x, 0.0, 50.0, 50.0)))
}

pub(super) fn element_count(pane: PaneId) -> usize {
    with_session(pane, |s| s.snapshot().elements.len()).unwrap()
}

/// Text is typed into a real input (contract section 4): the first
/// character makes the element, later ones edit its yrs Text, and a text
/// left empty goes when the typing ends.
#[test]
fn typing_makes_and_edits_a_text_element() {
    let (store, _commands) = store_with_commands();
    let (store_id, node_id) = (StoreId::new(), NodeId::new());
    start(store, P[0], store_id, node_id, &whiteboard_bytes());
    tools::begin_text_new_for_test(store, P[0], Point::new(10.0, 10.0));
    assert_eq!(element_count(P[0]), 0, "nothing until a character is typed");
    tools::text_input(store, P[0], "Hi".to_string());
    tools::text_input(store, P[0], "Hi there".to_string());
    let text = with_session(P[0], |s| s.snapshot().elements[0].raw.text.clone()).unwrap();
    assert_eq!(text.as_deref(), Some("Hi there"));
    tools::text_input(store, P[0], String::new());
    tools::end_text(store, P[0]);
    assert_eq!(element_count(P[0]), 0, "an emptied text goes");
    stop(store, P[0]);
}

/// Groups (contract section 4): grouping makes one element the members
/// name as parent; a duplicate copies the members too; ungrouping lets
/// them go where they were; deleting a group deletes its members.
#[test]
fn grouping_duplicating_and_ungrouping() {
    let (store, _commands) = store_with_commands();
    let (store_id, node_id) = (StoreId::new(), NodeId::new());
    start(store, P[0], store_id, node_id, &whiteboard_bytes());
    let a = local_edit(store, P[0], |t| t.add_element(rect_element(0.0))).unwrap();
    let b = local_edit(store, P[0], |t| t.add_element(rect_element(100.0))).unwrap();
    tools::select(store, P[0], vec![a.clone(), b.clone()]);
    tools::group(store, P[0]);
    let group = with_session(P[0], |s| s.selected.clone()).unwrap();
    assert_eq!(group.len(), 1);
    let parents = with_session(P[0], |s| [s.snapshot().get(&a).unwrap().parent.clone(), s.snapshot().get(&b).unwrap().parent.clone()]).unwrap();
    assert_eq!(parents, [Some(group[0].clone()), Some(group[0].clone())]);

    tools::duplicate(store, P[0]);
    assert_eq!(element_count(P[0]), 6, "a group and two members, twice");
    let copy = with_session(P[0], |s| s.selected.clone()).unwrap();
    assert_ne!(copy, group);
    tools::delete_selected(store, P[0]);
    assert_eq!(element_count(P[0]), 3, "the copy went with its members");

    tools::select(store, P[0], group.clone());
    tools::ungroup(store, P[0]);
    assert_eq!(element_count(P[0]), 2);
    let (pa, bounds) = with_session(P[0], |s| (s.snapshot().get(&a).unwrap().parent.clone(), s.snapshot().get(&b).unwrap().bounds)).unwrap();
    assert_eq!(pa, None);
    assert_eq!(bounds.x, 98.0, "it stayed where it was (its outline included)");
    stop(store, P[0]);
}

/// New elements go into the picked layer, and a locked one refuses them.
#[test]
fn a_locked_layer_takes_no_new_elements() {
    let (store, _commands) = store_with_commands();
    let (store_id, node_id) = (StoreId::new(), NodeId::new());
    start(store, P[0], store_id, node_id, &whiteboard_bytes());
    let layer = with_session(P[0], |s| s.snapshot().layers[0].id.clone()).unwrap();
    local_edit(store, P[0], |t| t.set_layer_locked(&layer, true));
    tools::begin_text_new_for_test(store, P[0], Point::new(0.0, 0.0));
    tools::text_input(store, P[0], "x".to_string());
    assert_eq!(element_count(P[0]), 0);
    stop(store, P[0]);
}
