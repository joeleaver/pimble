//! What the bundled viewers' own work costs on the desktop engine
//! (docs/EFFICIENCY_STUDY.md, "Plugins compiled by Winch"): each viewer over a
//! real in-process server with a realistic amount of data (about 300 nodes),
//! timing only the time spent in the plugin (its mount with the module's load,
//! every answer handed to it, and the synchronous part of a click on an item,
//! with the ops it writes before returning applied to the document), not the
//! server's. Run it twice with the same `PIMBLE_PLUGIN_CACHE`:
//! the first run compiles the viewers, and its first render includes that.
//!
//! ```text
//! PIMBLE_PLUGIN_CACHE=<dir> cargo test --release -p pimble-plugin-host --features wasm-host \
//!     --test viewer_runtime -- --ignored --nocapture --test-threads 1
//! ```
#![cfg(feature = "wasm-host")]

mod common;

use std::time::{Duration, Instant};

use common::{built_plugin, fire_due_timers, fixture, mount, Fixture, Running};
use futures::StreamExt;
use pimble_api::Addr;
use pimble_core::NodeId;
use pimble_plugin_abi::api::{ApiCall, ApiReply};
use pimble_plugin_host::bridge::{execute, subscribe};
use pimble_plugin_host::{Approval, Approved};
use rinch_core::dom::{DomContent, DomTree, NodeId as DomId};
use rinch_core::events::{dispatch_event, EventHandlerId};

/// Time spent in the plugin while [`pump`] makes its calls until `done`.
fn pump(r: &Running, f: &Fixture, done: impl Fn(&Running) -> bool) -> Duration {
    let mut inside = Duration::ZERO;
    let deadline = Instant::now() + Duration::from_secs(60);
    while !done(r) {
        assert!(Instant::now() < deadline, "timed out; the plugin shows: {}", r.text());
        let started = Instant::now();
        fire_due_timers();
        inside += started.elapsed();
        loop {
            let next = r.calls.borrow_mut().pop_front();
            let Some((id, call)) = next else { break };
            let approval = r.approval.borrow().clone();
            match call {
                ApiCall::Subscribe { store } => {
                    let (app, tx, name) = (f.app.clone(), r.answers.0.clone(), r.plugin.1.clone());
                    f.rt.spawn(async move {
                        match subscribe(app.backend(), &name, &approval, store).await {
                            Ok(mut changes) => {
                                let _ = tx.send((id, ApiReply::Subscribed));
                                while let Some(change) = changes.next().await {
                                    let _ = tx.send((id, ApiReply::Change { change: change.into() }));
                                }
                                let _ = tx.send((id, ApiReply::Ended));
                            }
                            Err(e) => {
                                let _ = tx.send((id, ApiReply::error(e)));
                            }
                        }
                    });
                }
                call => {
                    let (reply, _) = f.rt.block_on(execute(f.app.backend(), &r.plugin.0, &r.plugin.1, &approval, call));
                    let started = Instant::now();
                    r.instance.resolve(id, reply);
                    inside += started.elapsed();
                }
            }
        }
        while let Ok((id, reply)) = r.answers.1.try_recv() {
            let started = Instant::now();
            r.instance.resolve(id, reply);
            inside += started.elapsed();
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    inside
}

fn has_class(d: &rinch_core::dom::mock::MockDomDocument, n: DomId, class: &str) -> bool {
    d.get_attribute(n, "class").is_some_and(|c| c.split_whitespace().any(|w| w == class))
}

fn all(r: &Running, class: &str) -> Vec<DomId> {
    fn walk(d: &rinch_core::dom::mock::MockDomDocument, n: DomId, class: &str, out: &mut Vec<DomId>) {
        if has_class(d, n, class) && d.get_attribute(n, "data-rid").is_some() {
            out.push(n);
        }
        for c in d.get_children(n) {
            walk(d, c, class, out);
        }
    }
    let mut out = Vec::new();
    walk(&r.doc.borrow(), r.container, class, &mut out);
    out
}

/// Mount `file` showing `viewer`, wait for `last` to show, then click `clicks`
/// items of class `class` in turn, and print what the plugin's side cost.
fn measure(f: &Fixture, file: &str, viewer: &str, last: &str, class: &str) {
    let started = Instant::now();
    let running = mount(f, Approval { stores: Approved::All, write: true }, file, viewer);
    let mounted = started.elapsed();
    let r = &running;
    let inside = mounted + pump(r, f, |r| r.text().contains(last));
    let wall = started.elapsed();
    let items = all(r, class);
    assert!(items.len() >= 100, "{} items of {class}", items.len());
    let mut clicks = Vec::new();
    for &item in items.iter().step_by(items.len() / 40).take(40) {
        let rid = r.handler(item, "data-rid");
        let started = Instant::now();
        assert!(dispatch_event(EventHandlerId(rid)));
        clicks.push(started.elapsed());
        // Let it settle (focus requests, anything it asks) before the next.
        pump(r, f, |r| r.calls.borrow().is_empty());
    }
    clicks.sort();
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    println!(
        "{viewer:<9} {} items: first render {:7.1} ms in the plugin, loading it included ({:7.1} ms wall); click median {:6.2} ms, max {:6.2} ms",
        items.len(),
        ms(inside),
        ms(wall),
        ms(clicks[clicks.len() / 2]),
        ms(*clicks.last().unwrap()),
    );
}

/// Columns of cards: `columns` children of the board, `per` cards each, every
/// fifth card with two subtasks.
fn columns(f: &Fixture, columns: usize, per: usize) -> Vec<NodeId> {
    f.rt.block_on(async {
        let mut made = Vec::new();
        for c in 0..columns {
            let column = match c {
                0 => f.plan,
                1 => f.write,
                _ => f.service.create_node(f.store, Some(f.board), "document", &format!("Column {c}")).await.unwrap(),
            };
            for i in 0..per {
                let card = f.service.create_node(f.store, Some(column), "document", &format!("Card {c}-{i}")).await.unwrap();
                if i % 5 == 0 {
                    for s in 0..2 {
                        f.service.create_node(f.store, Some(card), "document", &format!("Step {c}-{i}-{s}")).await.unwrap();
                    }
                }
                made.push(card);
            }
        }
        made
    })
}

#[test]
#[ignore = "a measurement: run with --ignored --nocapture"]
fn kanban_runtime() {
    if built_plugin("kanban_viewer").is_none() {
        return;
    }
    let f = fixture("kanban");
    columns(&f, 6, 50);
    measure(&f, "kanban_viewer", "kanban", "Card 5-49", "kanban__card");
}

#[test]
#[ignore = "a measurement: run with --ignored --nocapture"]
fn todo_runtime() {
    if built_plugin("todo_viewer").is_none() {
        return;
    }
    let f = fixture("todo");
    columns(&f, 6, 40);
    measure(&f, "todo_viewer", "todo", "Card 5-39", "todo__item");
}

#[test]
#[ignore = "a measurement: run with --ignored --nocapture"]
fn timeline_runtime() {
    if built_plugin("timeline_viewer").is_none() {
        return;
    }
    let f = fixture("timeline");
    let cards = columns(&f, 6, 50);
    for (i, card) in cards.iter().enumerate() {
        let (start, end) = (format!("2026-{:02}-{:02}", 1 + i % 12, 1 + i % 20), format!("2026-{:02}-{:02}", 1 + i % 12, 5 + i % 20));
        f.rt.block_on(f.app.edit(Addr::new(f.store, *card), move |doc, now| -> Result<(), pimble_api::ApiError> {
            doc.set_field("start", Some(&start), now)?;
            if i % 3 != 0 {
                doc.set_field("end", Some(&end), now)?;
            }
            Ok(())
        }))
        .unwrap();
    }
    measure(&f, "timeline_viewer", "timeline", "Card 5-49", "timeline__item");
}
