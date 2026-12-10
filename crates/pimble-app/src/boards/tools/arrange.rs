//! Frames and groups, and arranging the selection: delete, duplicate, order,
//! lock, align and distribute, nudge, select.

use super::*;

// ── Frames and groups ───────────────────────────────────────────────────────

/// A frame's own rectangle on the board (without its name label).
fn frame_rect(e: &pimble_board::Element) -> Rect {
    let r = e.pivot_bounds;
    Rect::new(r.x + e.world.tx, r.y + e.world.ty, r.w * e.world.sx, r.h * e.world.sy)
}

/// After elements moved: each one whose center is now in a frame belongs to
/// it, and one that left its frame belongs to none (contract section 3,
/// `parent`: "moving a frame moves what is in it"). Members of groups are
/// left to their group.
pub(super) fn frame_membership(store: AppStore, pane: PaneId, ids: &[String]) {
    let changes: Vec<(String, Option<String>, Transform)> = with_session(pane, |s| {
        let snapshot = s.snapshot();
        let frames: Vec<&pimble_board::Element> = snapshot.frames();
        let mut out = Vec::new();
        for id in ids {
            let Some(e) = snapshot.get(id) else { continue };
            if matches!(e.raw.kind, Kind::Frame | Kind::Connector) {
                continue;
            }
            let current = e.parent.clone();
            if current.as_ref().and_then(|p| snapshot.get(p)).is_some_and(|p| p.raw.kind == Kind::Group) {
                continue;
            }
            let c = e.hard_bounds().center();
            let next = frames.iter().rev().find(|f| f.raw.id != *id && frame_rect(f).contains(c)).map(|f| f.raw.id.clone());
            if next == current {
                continue;
            }
            let old = current.as_ref().and_then(|p| snapshot.get(p)).map(|p| (p.world.tx, p.world.ty)).unwrap_or((0.0, 0.0));
            let new = next.as_ref().and_then(|p| snapshot.get(p)).map(|p| (p.world.tx, p.world.ty)).unwrap_or((0.0, 0.0));
            let t = e.raw.transform;
            out.push((id.clone(), next, Transform { tx: t.tx + old.0 - new.0, ty: t.ty + old.1 - new.1, ..t }));
        }
        out
    })
    .unwrap_or_default();
    if changes.is_empty() {
        return;
    }
    local_edit(store, pane, |t| {
        for (id, parent, transform) in &changes {
            t.set_parent(id, parent.as_deref())?;
            t.set_transform(id, transform)?;
        }
        Ok(())
    });
}

/// A frame just drawn takes in every element wholly inside it that belongs
/// to no frame or group yet.
pub(super) fn adopt_into_frame(store: AppStore, pane: PaneId, frame: &str) {
    let members: Vec<(String, Transform)> = with_session(pane, |s| {
        let snapshot = s.snapshot();
        let Some(f) = snapshot.get(frame) else { return Vec::new() };
        let rect = frame_rect(f);
        let offset = (f.world.tx, f.world.ty);
        snapshot
            .within(&rect)
            .into_iter()
            .filter(|e| e.raw.id != frame && e.parent.is_none() && e.raw.kind != Kind::Frame && e.layer == f.layer)
            // A locked element is not taken in: its membership is an edit the lock guards.
            .filter(|e| snapshot.editable(&e.raw.id))
            .map(|e| {
                let t = e.raw.transform;
                (e.raw.id.clone(), Transform { tx: t.tx - offset.0, ty: t.ty - offset.1, ..t })
            })
            .collect()
    })
    .unwrap_or_default();
    if members.is_empty() {
        return;
    }
    local_edit(store, pane, |t| {
        for (id, transform) in &members {
            t.set_parent(id, Some(frame))?;
            t.set_transform(id, transform)?;
        }
        Ok(())
    });
}

/// Ctrl+G: the selection becomes one group (a `group` element they all name
/// as their parent), picked and moved as one.
pub(in crate::boards) fn group(store: AppStore, pane: PaneId) {
    let plan = with_session(pane, |s| {
        let bases = bases_of(s, &s.selected.clone());
        if bases.len() < 2 {
            return None;
        }
        let snapshot = s.snapshot();
        let parents: HashSet<Option<String>> = bases.iter().map(|b| snapshot.get(&b.id).and_then(|e| e.parent.clone())).collect();
        let common = if parents.len() == 1 { parents.into_iter().next().flatten() } else { None };
        let offset = common.as_ref().and_then(|p| snapshot.get(p)).map(|p| (p.world.tx, p.world.ty)).unwrap_or((0.0, 0.0));
        let layer = snapshot.get(&bases[0].id).map(|e| e.layer.clone())?;
        let members: Vec<(String, Transform)> = bases
            .iter()
            .map(|b| {
                let t = b.transform;
                (b.id.clone(), Transform { tx: t.tx + b.parent_offset.0 - offset.0, ty: t.ty + b.parent_offset.1 - offset.1, ..t })
            })
            .collect();
        Some((common, layer, members))
    })
    .flatten();
    let Some((common, layer, members)) = plan else { return };
    new_undo_step(pane);
    let group = local_edit(store, pane, |t| {
        let mut element = NewElement::new(Kind::Group, Geom::None).in_layer(layer.clone());
        element.parent = common.clone();
        let g = t.add_element(element)?;
        for (id, transform) in &members {
            t.set_parent(id, Some(&g))?;
            t.set_transform(id, transform)?;
        }
        Ok(g)
    });
    if let Some(g) = group {
        select(store, pane, vec![g]);
    }
}

/// Ctrl+Shift+G: every selected group lets go of its members, which keep
/// where they are.
pub(in crate::boards) fn ungroup(store: AppStore, pane: PaneId) {
    let plan: Vec<(String, Option<String>, Vec<(String, Transform)>)> = with_session(pane, |s| {
        let snapshot = s.snapshot();
        s.selected
            .iter()
            .filter(|id| s.editable(id))
            .filter_map(|id| snapshot.get(id))
            .filter(|g| g.raw.kind == Kind::Group)
            .map(|g| {
                let gt = g.raw.transform;
                let members = snapshot
                    .elements
                    .iter()
                    .filter(|e| e.parent.as_deref() == Some(g.raw.id.as_str()))
                    .map(|e| {
                        let t = e.raw.transform;
                        // The group's own move goes to each member (a turned
                        // or scaled group keeps its members' offsets only).
                        (e.raw.id.clone(), Transform { tx: t.tx + gt.tx, ty: t.ty + gt.ty, ..t })
                    })
                    .collect();
                (g.raw.id.clone(), g.parent.clone(), members)
            })
            .collect()
    })
    .unwrap_or_default();
    if plan.is_empty() {
        return;
    }
    new_undo_step(pane);
    let freed: Vec<String> = plan.iter().flat_map(|(_, _, m)| m.iter().map(|(id, _)| id.clone())).collect();
    local_edit(store, pane, |t| {
        for (group, parent, members) in &plan {
            for (id, transform) in members {
                t.set_parent(id, parent.as_deref())?;
                t.set_transform(id, transform)?;
            }
            t.delete_element(group)?;
        }
        Ok(())
    });
    select(store, pane, freed);
}

// ── Arranging ───────────────────────────────────────────────────────────────

/// Delete the selection (a group with its members). Locked elements stay,
/// and the notice says how many (`BoardTxn::delete_elements`, docs/API_CONTRACT.md
/// open decision 5); a locked group keeps its members too.
pub(crate) fn delete_selected(store: AppStore, pane: PaneId) {
    let ids: Vec<String> = with_session(pane, |s| {
        let snapshot = s.snapshot();
        let mut out: Vec<String> = Vec::new();
        for id in s.selected.iter().filter(|id| snapshot.get(id).is_some()) {
            if s.editable(id) {
                collect_with_members(snapshot, id, &mut out);
            } else if !out.contains(id) {
                out.push(id.clone());
            }
        }
        out
    })
    .unwrap_or_default();
    if ids.is_empty() {
        return;
    }
    if with_session(pane, |s| ids.iter().all(|id| !s.editable(id))) == Some(true) {
        crate::events::show_notice(store, LOCKED.to_string());
        return;
    }
    new_undo_step(pane);
    let deleted = local_edit(store, pane, |t| t.delete_elements(&ids));
    if let Some(sentence) = deleted.and_then(|d| d.kept_sentence()) {
        crate::events::show_notice(store, sentence);
    }
}

/// `id` and, for a group, everything in it.
fn collect_with_members(snapshot: &BoardSnapshot, id: &str, out: &mut Vec<String>) {
    if out.iter().any(|x| x == id) {
        return;
    }
    out.push(id.to_string());
    if snapshot.get(id).is_some_and(|e| e.raw.kind == Kind::Group) {
        for e in &snapshot.elements {
            if e.parent.as_deref() == Some(id) {
                collect_with_members(snapshot, &e.raw.id, out);
            }
        }
    }
}

/// Ctrl+D: a copy of the selection (a group with its members), a little
/// below and to the right, selected.
pub(in crate::boards) fn duplicate(store: AppStore, pane: PaneId) {
    let plan: Vec<(pimble_board::RawElement, Vec<pimble_board::RawElement>)> = with_session(pane, |s| {
        let snapshot = s.snapshot();
        s.selected
            .iter()
            .filter_map(|id| snapshot.get(id))
            .map(|e| {
                let mut members = Vec::new();
                let mut ids = Vec::new();
                collect_with_members(snapshot, &e.raw.id, &mut ids);
                for id in ids.iter().skip(1) {
                    if let Some(m) = snapshot.get(id) {
                        members.push(m.raw.clone());
                    }
                }
                (e.raw.clone(), members)
            })
            .collect()
    })
    .unwrap_or_default();
    if plan.is_empty() {
        return;
    }
    if !writable_or_say(store, pane) {
        return;
    }
    new_undo_step(pane);
    let copies = local_edit(store, pane, |t| {
        let mut out = Vec::new();
        // Every copy by its original, for text on a path duplicated with
        // its path (it follows the copy).
        let mut all: HashMap<String, String> = HashMap::new();
        for (top, members) in &plan {
            let mut map: HashMap<String, String> = HashMap::new();
            let first = copy_element(t, top, top.parent.clone(), DUPLICATE_OFFSET)?;
            map.insert(top.id.clone(), first.clone());
            // Members after their parents (collected parents first).
            for m in members {
                let parent = m.parent.as_ref().and_then(|p| map.get(p)).cloned();
                let id = copy_element(t, m, parent, 0.0)?;
                map.insert(m.id.clone(), id);
            }
            all.extend(map);
            out.push(first);
        }
        for e in plan.iter().flat_map(|(top, members)| std::iter::once(top).chain(members)) {
            if let (Some(copy), Some(line)) = (all.get(&e.id), e.style.along.as_ref().and_then(|a| all.get(a))) {
                t.set_style(copy, &Style { along: Some(line.clone()), ..Style::default() })?;
            }
        }
        Ok(out)
    });
    if let Some(copies) = copies {
        select(store, pane, copies);
    }
}

/// One element written again as a new one, `offset` board units down and
/// right.
fn copy_element(t: &mut BoardTxn<'_, '_>, e: &pimble_board::RawElement, parent: Option<String>, offset: f32) -> pimble_board::doc::Result<String> {
    let mut element = NewElement::new(e.kind.clone(), e.geom.clone()).in_layer(e.layer.clone()).with_style(e.style.clone());
    element.parent = parent;
    element.text = e.text.clone();
    element.points = e.points.clone();
    let mut transform = e.transform;
    if let Geom::Connector { from, to } = &e.geom {
        let shift = |end: &End| match end {
            End::Point(p) => End::Point(Point::new(p.x + offset, p.y + offset)),
            other => other.clone(),
        };
        element.geom = Geom::Connector { from: shift(from), to: shift(to) };
    } else {
        transform.tx += offset;
        transform.ty += offset;
    }
    element.transform = Some(transform);
    t.add_element(element)
}

/// Which way an element goes in its layer's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::boards) enum Order {
    Forward,
    Backward,
    Front,
    Back,
}

/// Bring forward / send back (writes `order`, contract section 4), within
/// each element's layer.
pub(in crate::boards) fn reorder(store: AppStore, pane: PaneId, order: Order) {
    let plan: Vec<(String, Placement)> = with_session(pane, |s| {
        let snapshot = s.snapshot();
        let mut ids: Vec<&String> = s.selected.iter().filter(|id| s.editable(id)).collect();
        // Forward from the top down, backward from the bottom up, so
        // neighbours in the selection do not trade places.
        let z = |id: &String| snapshot.elements.iter().position(|e| &e.raw.id == id).unwrap_or(0);
        ids.sort_by_key(|id| z(id));
        if matches!(order, Order::Forward | Order::Front) {
            ids.reverse();
        }
        ids.into_iter()
            .filter_map(|id| {
                let e = snapshot.get(id)?;
                let same: Vec<&pimble_board::Element> = snapshot.elements.iter().filter(|x| x.layer == e.layer).collect();
                let i = same.iter().position(|x| x.raw.id == *id)?;
                let placement = match order {
                    Order::Front => Placement::Top,
                    Order::Back => Placement::Bottom,
                    Order::Forward => Placement::Above(same.get(i + 1)?.raw.id.clone()),
                    Order::Backward => Placement::Below(same.get(i.checked_sub(1)?)?.raw.id.clone()),
                };
                Some((id.clone(), placement))
            })
            .collect()
    })
    .unwrap_or_default();
    if plan.is_empty() {
        return;
    }
    new_undo_step(pane);
    local_edit(store, pane, |t| {
        for (id, placement) in &plan {
            t.move_element(id, placement.clone())?;
        }
        Ok(())
    });
}

/// Lock or unlock the selection (a guard against accidents, for everyone).
pub(in crate::boards) fn toggle_lock(store: AppStore, pane: PaneId) {
    let plan = with_session(pane, |s| {
        let snapshot = s.snapshot();
        let any_unlocked = s.selected.iter().filter_map(|id| snapshot.get(id)).any(|e| !e.raw.locked);
        (s.selected.clone(), any_unlocked)
    });
    let Some((ids, lock)) = plan else { return };
    if ids.is_empty() {
        return;
    }
    new_undo_step(pane);
    local_edit(store, pane, |t| {
        for id in &ids {
            t.set_locked(id, lock)?;
        }
        Ok(())
    });
}

/// How a selection lines up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::boards) enum Align2 {
    Left,
    Center,
    Right,
    Top,
    Middle,
    Bottom,
    /// Equal gaps across, or down.
    SpreadAcross,
    SpreadDown,
}

/// Align or distribute the selection (contract section 4, "Arranging").
pub(in crate::boards) fn align(store: AppStore, pane: PaneId, how: Align2) {
    let writes = with_session(pane, |s| {
        let bases = bases_of(s, &s.selected.clone());
        if bases.len() < 2 {
            return Vec::new();
        }
        let all = bases.iter().map(|b| b.bounds).reduce(|a, b| a.union(&b)).unwrap_or_default();
        let mut deltas: Vec<(usize, f32, f32)> = Vec::new();
        match how {
            Align2::SpreadAcross | Align2::SpreadDown => {
                if bases.len() < 3 {
                    return Vec::new();
                }
                let across = how == Align2::SpreadAcross;
                let mut order: Vec<usize> = (0..bases.len()).collect();
                let key = |i: &usize| if across { bases[*i].bounds.center().x } else { bases[*i].bounds.center().y };
                order.sort_by(|a, b| key(a).partial_cmp(&key(b)).unwrap_or(std::cmp::Ordering::Equal));
                let size: f32 = bases.iter().map(|b| if across { b.bounds.w } else { b.bounds.h }).sum();
                let span = if across { all.w } else { all.h };
                let gap = (span - size) / (bases.len() - 1) as f32;
                let mut at = if across { all.x } else { all.y };
                for i in order {
                    let b = bases[i].bounds;
                    if across {
                        deltas.push((i, at - b.x, 0.0));
                        at += b.w + gap;
                    } else {
                        deltas.push((i, 0.0, at - b.y));
                        at += b.h + gap;
                    }
                }
            }
            _ => {
                for (i, b) in bases.iter().enumerate() {
                    let r = b.bounds;
                    let (dx, dy) = match how {
                        Align2::Left => (all.x - r.x, 0.0),
                        Align2::Center => (all.center().x - r.center().x, 0.0),
                        Align2::Right => (all.right() - r.right(), 0.0),
                        Align2::Top => (0.0, all.y - r.y),
                        Align2::Middle => (0.0, all.center().y - r.center().y),
                        Align2::Bottom => (0.0, all.bottom() - r.bottom()),
                        _ => (0.0, 0.0),
                    };
                    deltas.push((i, dx, dy));
                }
            }
        }
        deltas.into_iter().filter(|(_, dx, dy)| dx.abs() > 1e-4 || dy.abs() > 1e-4).filter_map(|(i, dx, dy)| translated(&bases[i], dx, dy)).collect()
    })
    .unwrap_or_default();
    if writes.is_empty() {
        return;
    }
    new_undo_step(pane);
    write_elements(store, pane, &writes);
}

/// Arrow keys: the selection moves by a unit (shift: ten; a grid step while
/// snapping).
pub(super) fn nudge(store: AppStore, pane: PaneId, dx: f32, dy: f32) {
    let writes = with_session(pane, |s| {
        let bases = bases_of(s, &s.selected.clone());
        bases.iter().filter_map(|b| translated(b, dx, dy)).collect::<Vec<_>>()
    })
    .unwrap_or_default();
    write_elements(store, pane, &writes);
}

/// Ctrl+A: every element that can be picked.
pub(super) fn select_all(store: AppStore, pane: PaneId) {
    let ids = with_session(pane, |s| {
        let snapshot = s.snapshot();
        let mut out: Vec<String> = Vec::new();
        for e in &snapshot.elements {
            if !e.visible || snapshot.in_locked_layer(e) {
                continue;
            }
            let id = select_target(snapshot, e);
            if !out.contains(&id) {
                out.push(id);
            }
        }
        out
    })
    .unwrap_or_default();
    select(store, pane, ids);
}

/// Replace the selection.
pub(in crate::boards) fn select(store: AppStore, pane: PaneId, ids: Vec<String>) {
    with_session(pane, |s| s.selected = ids);
    load_selection_style(store, pane);
    after_change(store, pane);
}
