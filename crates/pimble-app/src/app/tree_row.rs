//! One explorer row, drawn for rinch's Tree.

use rinch::prelude::*;
use rinch_tabler_icons::{TablerIcon, TablerIconStyle, render_tabler_icon};

use crate::appearance::{display_color, icon_by_name, row_background, IconGlyph};
use crate::state::{entry_label, mount_is_dimmed, mount_label_suffix, parse_tree_value, AppStore, RowEntry};
use pimble_ui::presence::PersonDot;
use super::explorer::{commit_rename, mark_fresh, start_rename};
use super::row_marks;
use super::row_menu::ExplorerMenu;
use super::rows::{REVEAL_ROW, TREE_ROWS};

/// The row of a saved store still opening, or one that did not open
/// (docs/STARTUP_CONTRACT.md "Each saved store has its row at once"): the
/// store row's look, a spinner while it opens, and why not once it did not.
fn opening_row_view(__scope: &mut RenderScope, store: AppStore, opening: &crate::state::OpeningStore) -> NodeHandle {
    let icon_el = render_tabler_icon(__scope, if opening.error.is_some() { TablerIcon::DatabaseX } else { TablerIcon::Database }, TablerIconStyle::Outline);
    let failed = opening.error.is_some();
    let words = opening.row_words();
    let tooltip = opening.row_tooltip();
    let name = opening.name.clone();
    // A store a newer Pimble wrote offers the update that opens it
    // (docs/FORMAT_GATE_CONTRACT.md section 5).
    let update_required = opening.update_required;
    rsx! {
        span {
            class: "rinch-tree__label",
            style: "flex: 1; min-width: 0; display: inline-flex; align-items: center;",
            title: tooltip,
            span { class: "rinch-tree__icon", {icon_el} }
            span {
                style: "cursor: default; font-weight: 600; text-transform: uppercase; font-size: 11px; letter-spacing: 0.03em; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; opacity: 0.7;",
                {name}
            }
            span {
                class: "pimble-tree__opening-spinner",
                style: if failed { "display: none;" } else { "" },
                Loader { size: "xs" }
            }
            span {
                class: if failed { "pimble-tree__opening pimble-tree__opening--failed" } else { "pimble-tree__opening" },
                {words}
            }
            span {
                class: "pimble-tree__update-action",
                style: {move || if update_required && crate::update_required::action(store).enabled() { "" } else { "display: none;" }},
                onclick: move || crate::update_required::act(store),
                {move || crate::update_required::action(store).label()}
            }
        }
    }
}

/// One explorer row: the Tree's `render_node`, with per-node reactive
/// effects for its label, icon and mount state.
pub(super) fn render_tree_row(__scope: &mut RenderScope, store: AppStore, tree_state: UseTreeReturn, menu: ExplorerMenu, payload: &RenderTreeNodePayload) -> NodeHandle {
    let node_value = payload.node.value.clone();
    // A saved store still opening (docs/STARTUP_CONTRACT.md): its
    // name from the saved list, a spinner and "opening...", or why
    // it did not open. A snapshot: its data carries the error.
    if let Some(opening) = store.opening_row(&node_value) {
        return opening_row_view(__scope, store, &opening);
    }
    // A grouping row over shown internal nodes ("Themes"): no node.
    if let Some(group) = crate::state::internal_group(&node_value) {
        return super::internal_row::internal_group_view(__scope, store, tree_state, menu, &node_value, &group);
    }
    let is_store_root = node_value.starts_with("store_");
    let has_children = payload.has_children;

    // Parse once for reuse
    let parsed = parse_tree_value(&node_value);
    // A row a query metanode found (docs/QUERY_METANODES_CONTRACT.md
    // section 4): the real node, shown where it does not live. Its
    // place is not changed from here (`FoundRowAction`), and the
    // menu's top line says why. A snapshot: the row's data carries
    // it, so the row re-renders when it changes.
    let found = crate::state::found_row(&node_value);
    let found_on = found.is_some();
    let level = payload.level;

    // Determine if this node is a mount point (static — mount status is structural)
    let is_mount = if !is_store_root {
        if let Some((s_id, Some(n_id))) = parsed {
            store.is_mount(s_id, n_id)
        } else {
            false
        }
    } else {
        false
    };

    // Capture per-entity signals for reactive label/icon Effects.
    // These are looked up once (untracked) and the inner Signal is captured.
    let node_sig = if !is_store_root {
        if let Some((s_id, Some(n_id))) = parsed {
            store.get_node_signal(s_id, n_id)
        } else {
            None
        }
    } else {
        None
    };

    let store_sig = if is_store_root {
        parsed.and_then(|(s_id, _)| store.get_store_signal(s_id))
    } else {
        None
    };

    let mount_sig = if is_mount {
        if let Some((s_id, Some(n_id))) = parsed {
            store.get_mount_signal(s_id, n_id)
        } else {
            None
        }
    } else {
        None
    };

    // Whether the row's node carries a share marker (a store row takes
    // its root's), for the badge. What the menu may do with a row is
    // judged when the menu opens on it (`RowMenu::of`).
    let caps = parsed
        .map(|(s_id, n_id)| pimble_core::plan::capabilities(&store.view(), s_id, n_id))
        .unwrap_or_default();
    let is_shared_now = caps.shared_root;

    // Choose icon (static — changes only on structural rebuild). Folders
    // are folders even when empty; documents are documents even with
    // children, so the icon follows node_type, not has_children.
    let is_folder = node_sig
        .map(|sig| sig.with(|n| n.node_type == pimble_core::node_types::FOLDER))
        .unwrap_or(has_children);
    // A custom icon or colour from the node's metadata (the "Appearance..."
    // picker, or an import); a store row takes its root node's, and a
    // partial replica's row has none. Snapshotted here like the type
    // icon: the row's `TreeNodeData` carries both, so a change
    // re-renders the row.
    let appearance_sig = if is_store_root {
        parsed.and_then(|(s_id, _)| store.store_row_node(s_id).and_then(|root| store.get_node_signal(s_id, root)))
    } else {
        node_sig
    };
    // A query metanode, a query metanode: violet, its own icon unless
    // the person chose one (section 6).
    let is_query = !is_store_root && node_sig.is_some_and(|sig| sig.with(crate::metanodes::is_query));
    // A metanode with no icon of its own shows its viewer's, and a node a
    // child viewer shows (a kanban's column) that viewer's.
    let viewer_icon = if is_store_root {
        None
    } else {
        let child_icon = |n: &pimble_core::NodeEntry| parsed.and_then(|(s_id, _)| store.child_viewer(s_id, n)).and_then(|c| c.icon);
        node_sig
            .and_then(|sig| sig.with(|n| match n.metadata.metanode.as_ref() {
                Some(m) => store.viewer_icon(&m.viewer),
                None => child_icon(n),
            }))
            .and_then(|name| icon_by_name(&name))
    };
    let (custom_icon, node_color, row_color) = appearance_sig
        .map(|sig| {
            sig.with(|n| {
                (
                    n.metadata.icon().and_then(icon_by_name),
                    n.metadata.color().map(String::from),
                    n.metadata.background().map(String::from),
                )
            })
        })
        .unwrap_or((None, None, None));
    // An internal node shown (View > "Show Internal", docs/THEMES_CONTRACT.md
    // section 3.1a) is dimmed and marked with its kind's icon.
    let internal = if is_store_root { None } else { node_sig.and_then(|sig| sig.with(|n| pimble_core::internal::internal_kind(&n.node_type))) };
    let icon = if let Some(custom) = custom_icon {
        custom
    } else if let Some(kind) = internal {
        icon_by_name(kind.icon()).unwrap_or(TablerIcon::File)
    } else if is_store_root {
        TablerIcon::Database
    } else if is_mount {
        TablerIcon::Link
    } else if is_query {
        TablerIcon::FilterSearch
    } else if let Some(icon) = viewer_icon {
        icon
    } else if is_folder {
        TablerIcon::Folder
    } else {
        TablerIcon::File
    };
    // The CSS for the node's colour on the current theme; reactive on the
    // theme so a toggle recolours rows in place. One clone per closure
    // (rinch: two closures cannot share one moved String).
    let color_css = move |color: &Option<String>| -> String {
        color.as_ref().map(|c| format!(" color: {};", display_color(c, store.dark_mode.get()))).unwrap_or_default()
    };
    // A query metanode's icon is violet unless the person colored
    // the node; then a small violet mark on the icon says it still
    // gathers.
    let query_mark = is_query && node_color.is_some();
    let query_violet = is_query && node_color.is_none();
    let icon_color = node_color.clone();
    let label_color = node_color;

    let icon_class = if is_mount {
        "rinch-tree__icon rinch-tree__icon--mount"
    } else {
        "rinch-tree__icon"
    };

    let base_label_style = if is_store_root {
        "cursor: default; font-weight: 600; text-transform: uppercase; font-size: 11px; letter-spacing: 0.03em; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;"
    } else {
        // A long title ends in an ellipsis at the row's end, rather
        // than running on under the scrollbar and past the explorer.
        "cursor: default; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;"
    };

    let icon_el = render_tabler_icon(__scope, icon, TablerIconStyle::Outline);

    // This row's own locally-computed label (see `AppStore::live_label`):
    // the label below subscribes to it and not to any other row's.
    let live_label = if is_store_root {
        None
    } else {
        parsed.and_then(|(s_id, n_id)| Some(store.live_label_signal((s_id, n_id?))))
    };

    // Whether THIS node is being renamed. (A rinch `Memo` re-notifies
    // its readers whenever `renaming_node` changes, equal result or
    // not, so every row's rename-dependent closures re-run on a
    // rename; renames are rare enough for that to be fine.)
    let is_renaming = {
        let nv = node_value.clone();
        Memo::new(move || store.renaming_node.get().as_deref() == Some(&nv))
    };

    // The row color: a band across the whole row, the indent and chevron
    // included, behind the icon and title (the row is its stacking
    // context, `APP_CSS`). Only a row with a color has one.
    let band = row_color.map(|hex| {
        rsx! {
            span {
                class: "pimble-row-band",
                style: {|| format!("background: {};", row_background(&hex, store.dark_mode.get()))},
            }
        }
    });

    // Beside a found row, its metanode's guide line drawn violet: the
    // finds read as one group after its own children (section 6). Over
    // the Tree's own guide, which is one line for every child alike.
    let found_guide = found_on.then(|| {
        let left = level.saturating_sub(1);
        rsx! {
            span {
                class: "pimble-found-guide",
                style: {
                    move || format!(
                        "left: calc(var(--tree-level-offset) * {left} + var(--tree-guide-offset)); background: {};",
                        crate::appearance::gathered_violet(store.dark_mode.get())
                    )
                },
            }
        }
    });

    let icon_box = rsx! {
        span {
            class: icon_class,
            style: {
                // Reactive icon opacity: a mount whose source is
                // out of reach or not reachable yet renders dimmed.
                || {
                    let dimmed = mount_sig.is_some_and(|ms| {
                        ms.with(|m| m.mount_state.as_ref().is_some_and(mount_is_dimmed))
                    });
                    let color = if query_violet {
                        format!(" color: {};", crate::appearance::gathered_violet(store.dark_mode.get()))
                    } else {
                        color_css(&icon_color)
                    };
                    if dimmed {
                        format!("width: 1rem; height: 1rem; margin-right: 4px; opacity: 0.4;{color}")
                    } else if internal.is_some() {
                        format!("opacity: 0.55;{color}")
                    } else {
                        color
                    }
                }
            },
            {icon_el}
        }
    };
    // A query metanode the person colored keeps a small violet mark on
    // its icon, to say it still gathers.
    if query_mark {
        let mark = rsx! {
            span {
                class: "pimble-query-mark",
                style: {move || format!("background: {};", crate::appearance::gathered_violet(store.dark_mode.get()))},
            }
        };
        icon_box.append_child(&mark);
    }

    let label = rsx! {
        span {
            style: {
                // Reactive label style — hides during rename, dims
                // a mount whose source is out of reach or not
                // reachable yet.
                || {
                    if is_renaming.get() {
                        return "display: none;".to_string();
                    }
                    let dimmed = mount_sig.is_some_and(|ms| {
                        ms.with(|m| m.mount_state.as_ref().is_some_and(mount_is_dimmed))
                    });
                    let color = color_css(&label_color);
                    if dimmed {
                        format!("cursor: default; opacity: 0.4;{color}")
                    } else if internal.is_some() {
                        format!("{base_label_style} opacity: 0.55;{color}")
                    } else {
                        format!("{base_label_style}{color}")
                    }
                }
            },
            // A store row says how many internal nodes it hides.
            title: {move || match parsed {
                Some((s_id, None)) => crate::state::hidden_count_text(store, s_id),
                _ => String::new(),
            }},

            // Reactive label text — subscribes to per-node/per-store signal
            // (and, for a node under active local edit, `live_label`).
            {move || {
                let label = if is_store_root {
                    store_sig.map(|s| s.with(|st| st.name.clone()))
                        .unwrap_or_default()
                } else {
                    let live = live_label.and_then(|sig| sig.get());
                    live.or_else(|| node_sig.map(|s| s.with(entry_label)))
                        .unwrap_or_else(|| "Untitled".to_string())
                };

                if let Some(ms) = mount_sig {
                    let suffix = ms.with(|m| {
                        m.mount_state.as_ref().map_or("", mount_label_suffix)
                    });
                    if suffix.is_empty() { label } else { format!("{label}{suffix}") }
                } else {
                    label
                }
            }}
        }
    };

    // The marks after the title, each only where the row shows it
    // (`row_marks`).
    let node_pair = match parsed {
        Some((s_id, Some(n_id))) if !is_store_root => Some((s_id, n_id)),
        _ => None,
    };
    let loading_children = match parsed {
        Some((s_id, Some(n_id))) => store.children_loading(s_id, n_id),
        Some((s_id, None)) => store.store_row_node(s_id).is_some_and(|root| store.children_loading(s_id, root)) && store.get_store_signal(s_id).is_some_and(|sig| untracked(|| sig.with(|s| s.roots.is_empty()))),
        None => false,
    };
    let (shared_by, indexing, sync) = match parsed {
        Some((s_id, None)) => {
            let [shared_by, indexing, sync] = row_marks::store_notes(__scope, store, s_id);
            (Some(shared_by), Some(indexing), Some(sync))
        }
        _ => (None, None, None),
    };
    let lead: Vec<NodeHandle> = [
        band,
        found_guide,
        Some(icon_box),
        Some(label),
        row_marks::children_spinner(__scope, loading_children && !has_children, level),
        row_marks::share_badge(__scope, is_shared_now),
        row_marks::out_of_step_mark(__scope, store, node_pair),
        shared_by,
        indexing,
        row_marks::found_arrow(__scope, store, found.as_ref()),
        sync,
    ]
    .into_iter()
    .flatten()
    .collect();

    // Who else has the note open (docs/PRESENCE_CONTRACT.md section 6): a
    // dot each, up to three, from the presence signal, so it follows
    // without a tree rebuild.
    let people = move || match node_pair {
        Some((s_id, n_id)) => crate::presence::people_in(store, s_id, n_id).into_iter().take(3).collect::<Vec<_>>(),
        None => Vec::new(),
    };
    // How many discussions are on the node (docs/DISCUSSIONS_CONTRACT.md
    // section 1): read from its signal, so it follows without a tree
    // rebuild.
    let discussions = move || node_sig.map_or(0, |s| s.with(|n| n.attachments()));
    // The 4px the people box puts before what follows it, kept while it is
    // absent: an empty one was on every row until 2026-12-07, so the
    // discussions count and the rename box sit where they always have.
    let alone_gap = move || if people().is_empty() { "margin-left: 4px;" } else { "" };
    let nv_submit = node_value.clone();
    let row_for_menu = node_value.clone();

    // The row: one element is the label, the hit area of the row's right
    // press and its drop target, holding what the row shows. What a row
    // rarely shows (people, discussions, the rename box) is built only
    // while it shows it.
    let row = rsx! {
        div {
            class: "rinch-tree__label",
            // `min-width: 0`: a flex item never narrower than its content
            // pushed a long title out past the row (and the scrollbar).
            style: "flex: 1; min-width: 0; display: flex; align-items: center; border-radius: 2px;",
            // The explorer has ONE context menu (`explorer_menu`), built
            // once for the whole tree: a right press on a row only names
            // the row it is for, so a row carries no menu of its own
            // (2026-11-12: each row built its full menu, about 500 DOM
            // nodes, and every change to the tree's shape rebuilt them all).
            onmousedown: move || {
                if rinch::core::get_click_context().button == rinch::core::MouseButton::Right {
                    menu.aim(store, tree_state, Some(row_for_menu.clone()));
                }
            },

            if !people().is_empty() {
                span {
                    class: "pimble-tree-people",
                    for person in people() {
                        PersonDot { key: person.key.clone(), person: person.clone() }
                    }
                }
            }

            if discussions() > 0 {
                span {
                    class: "pimble-tree-discussions",
                    style: {move || alone_gap()},
                    title: "Discussions on this node",
                    span { class: "pimble-tree-discussions__icon", IconGlyph { name: "messages".to_string() } }
                    {move || discussions().to_string()}
                    // Something unread in them (docs/DISCUSSIONS_CONTRACT.md section 8).
                    span {
                        class: "pimble-tree-discussions__unread",
                        style: {move || match node_pair {
                            Some((s_id, n_id)) if crate::discussions::host_unread(store, s_id, n_id) > 0 => "",
                            _ => "display: none;",
                        }},
                    }
                }
            }

            if is_renaming.get() {
                {rename_box(__scope, store, tree_state, nv_submit.clone(), alone_gap)}
            }
        }
    };
    // The parts every row has go before the conditional ones, in order.
    // Appended as they are, not embedded as `{Option<NodeHandle>}`: rinch
    // wraps each embedded option in a `display: contents` element, even
    // an empty one, and that was six elements a row.
    let first_conditional = row.children().into_iter().next();
    for part in &lead {
        match &first_conditional {
            Some(first) => row.insert_before(part, first),
            None => row.append_child(part),
        }
    }

    // A node the keyboard just made is named as soon as its row is
    // drawn (docs/TREE_CONTRACT.md "The keyboard").
    if crate::state::take_pending_rename(&node_value) {
        let value = node_value.clone();
        run_on_main_thread(move || {
            if start_rename(store, tree_state, &value) {
                // Typed from nothing, not after the name it was made
                // with.
                mark_fresh(&value);
                store.rename_text.set(String::new());
            }
        });
    }

    // Remember this row for `reveal_row`, and scroll to it now if it
    // is the one a followed link revealed.
    TREE_ROWS.with(|rows| rows.borrow_mut().insert(node_value.clone(), row.clone()));
    if REVEAL_ROW.with(|pending| pending.borrow().as_deref() == Some(node_value.as_str())) {
        REVEAL_ROW.with(|pending| pending.borrow_mut().take());
        row.scroll_into_view();
    }

    // Image files dropped on the row from the OS become image nodes
    // under it, one per file, in order (docs/IMAGE_MARKUP_CONTRACT.md
    // section 1). The browser finds the row by this attribute
    // (`boards::install_browser_handlers`).
    row.set_attribute("data-pimble-row", &node_value);
    #[cfg(feature = "native")]
    {
        let nv = node_value.clone();
        let handler = __scope.register_file_drop_handler(move |paths: Vec<std::path::PathBuf>| {
            if let Some((s_id, parent)) = crate::tree_view::create_parent_of_row(store, &nv) {
                crate::boards::add_image_files(store, crate::boards::Dest::Under(s_id, parent), paths);
            }
        });
        row.set_attribute("data-onfiledrop", &handler.0.to_string());
    }
    row
}

/// The rename box of the row of `value`, built while that row is renamed
/// (`AppStore::renaming_node`) and gone when the rename ends: a row that is
/// not being renamed has none. It takes the keyboard once it is in the
/// document, with the caret after the name. Enter commits (here and in
/// `start_rename`'s interceptor alike); Escape is the interceptor's.
fn rename_box(
    __scope: &mut RenderScope,
    store: AppStore,
    tree_state: UseTreeReturn,
    value: String,
    gap: impl Fn() -> &'static str + 'static,
) -> NodeHandle {
    let input = rsx! {
        input {
            r#type: "text",
            class: "rinch-text-input__input",
            style: {|| format!("width: 100%; {} font-size: inherit; padding: 0 2px; height: 22px; line-height: 22px;", gap())},
            value: {move || store.rename_text.get()},
            oninput: move |value: String| {
                store.rename_text.set(value);
            },
            onsubmit: move || commit_rename(store, tree_state, &value),
        }
    };
    // A moment later: the branch that holds the box puts it in the
    // document after this returns, and neither backend focuses an element
    // that is not there yet.
    let focus = input.clone();
    let _ = set_timeout(0, move || focus.focus());
    input
}
