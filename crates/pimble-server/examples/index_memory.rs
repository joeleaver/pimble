//! The measurements of docs/STRUCTURE_INDEX_CONTRACT.md section 10 on one
//! store folder, given by path. Run it on a COPY: opening a store may migrate
//! it, repair it and write its search index.
//!
//!   cargo run -p pimble-server --release --example index_memory -- <store.pimble>
//!
//! Heap figures are live bytes requested from the allocator (a counting
//! global allocator, as the efficiency study's harness counted), not RSS.
//! It prints:
//! - the structure index's bytes: what `Tree::from_docs` adds over the
//!   documents it is handed, which is the index alone;
//! - `LocalStore::open_in` time, three opens of the same folder;
//! - the index refresh per merge, over a replayed edit stream: every live
//!   note gets a typed line with a hashtag, a rename and a tag set, each
//!   merged as an update into the tree (merge plus refresh) and into a
//!   twin document (merge alone); the refresh is the difference. A whole
//!   derivation (`DocMut` dropped, `Entry::of` over every part) is timed
//!   directly per document too, the upper bound of a refresh;
//! - the client heap a `Pimble` over `RpcBackend` holds after `tags_in`,
//!   `walk` and one metanode's source, against an in-process server;
//! - the encoded size of `listEntries` (and of `getChildren`, for the
//!   before) on the folder holding `edabbfd5`, or on the folder with the
//!   most children when that node is not in the store.

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use pimble_api::rpc::RpcBackend;
use pimble_api::{Addr, Pimble};
use pimble_client::PimbleClient;
use pimble_core::{node_types, NodeId};
use pimble_crdt::{NodeDoc, Tree};
use pimble_server::{PimbleServer, ServerConfig};
use pimble_store::LocalStore;

struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size(), Ordering::Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size(), Ordering::Relaxed);
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) };
        LIVE.fetch_sub(l.size(), Ordering::Relaxed);
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        let q = unsafe { System.realloc(p, l, new) };
        if !q.is_null() {
            if new > l.size() {
                LIVE.fetch_add(new - l.size(), Ordering::Relaxed);
            } else {
                LIVE.fetch_sub(l.size() - new, Ordering::Relaxed);
            }
        }
        q
    }
}

#[global_allocator]
static A: Counting = Counting;

fn live() -> isize {
    LIVE.load(Ordering::Relaxed) as isize
}

fn mb(n: isize) -> String {
    format!("{:.3} MB", n as f64 / 1_048_576.0)
}

fn kb(n: usize) -> String {
    format!("{:.1} KB", n as f64 / 1024.0)
}

fn us(d: Duration) -> f64 {
    d.as_secs_f64() * 1e6
}

/// The median, p95 and max of `samples`, in microseconds.
fn spread(mut samples: Vec<f64>) -> String {
    if samples.is_empty() {
        return "no samples".into();
    }
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let at = |q: f64| samples[((samples.len() - 1) as f64 * q).round() as usize];
    format!("n {}, median {:.1} µs, p95 {:.1} µs, max {:.1} µs", samples.len(), at(0.5), at(0.95), at(1.0))
}

/// Wait until the heap stops moving (the server's background work after an
/// open: the search index catching up), at most a minute.
async fn settle() -> isize {
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut last = live();
    let mut still = 0;
    while Instant::now() < deadline && still < 4 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let now = live();
        still = if (now - last).abs() < 64 * 1024 { still + 1 } else { 0 };
        last = now;
    }
    last
}

const NOW: &str = "2026-12-09T12:00:00.000Z";

#[tokio::main]
async fn main() {
    let path: PathBuf = std::env::args().nth(1).expect("usage: index_memory <store.pimble> (a copy)").into();
    let scratch = tempfile::tempdir().expect("a scratch directory");
    println!("store copy: {}", path.display());

    // ── Open time ────────────────────────────────────────────────────────
    let mut times = Vec::new();
    let mut opened = None;
    for _ in 0..3 {
        let started = Instant::now();
        let store = LocalStore::open_in(&path, Some(&scratch.path().join("state"))).await.expect("the store opens");
        times.push(started.elapsed());
        opened = Some(store);
    }
    let store = opened.unwrap();
    let times: Vec<String> = times.iter().map(|t| format!("{:.0} ms", t.as_secs_f64() * 1e3)).collect();
    println!("open_in: {}", times.join(", "));

    // ── Index bytes ──────────────────────────────────────────────────────
    // Every document decoded, read from its file when it is at rest, so the
    // tree built below holds them all as the index did before Step 2.
    let root = store.tree().root();
    let mut docs: HashMap<NodeId, NodeDoc> = HashMap::new();
    for id in store.tree().ids() {
        docs.insert(id, NodeDoc::load(&store.node_doc_bytes(id).await.unwrap()).unwrap());
    }
    let documents = docs.len();
    drop(store);
    let before = live();
    let mut tree = Tree::from_docs(root, docs);
    let index_bytes = live() - before;
    println!("documents: {documents}; index: {} ({} B per document)", mb(index_bytes), index_bytes / documents.max(1) as isize);

    // ── Refresh per merge ────────────────────────────────────────────────
    let mut whole = Vec::new();
    for id in tree.ids() {
        let guard = tree.resident_mut(id).unwrap();
        let started = Instant::now();
        drop(guard);
        whole.push(us(started.elapsed()));
    }
    let total: f64 = whole.iter().sum();
    println!("whole derivation per document (Entry::of): {}; all {} documents {:.0} ms", spread(whole.clone()), whole.len(), total / 1e3);

    let notes: Vec<NodeId> = tree.ids().into_iter().filter(|id| tree.entry(*id).and_then(|e| e.node_entry(*id)).is_some_and(|e| e.is_live() && e.node_type == node_types::DOCUMENT)).collect();
    let (mut with, mut alone, mut refresh) = (Vec::new(), Vec::new(), Vec::new());
    let mut by_kind: [Vec<f64>; 3] = Default::default();
    for (n, id) in notes.iter().enumerate() {
        let mut writer = NodeDoc::load(&tree.resident(*id).unwrap().save()).unwrap();
        let mut twin = NodeDoc::load(&writer.save()).unwrap();
        let mut updates = vec![writer.append_markdown(&format!("One more line #measured{n}")).unwrap()];
        for edit in [0, 1] {
            let sv = writer.state_vector();
            match edit {
                0 => writer.set_title(&format!("Renamed {n}"), NOW).unwrap(),
                _ => writer.set_tags(&[format!("tag{}", n % 7)], NOW).unwrap(),
            }
            updates.push(writer.diff_since(&sv).unwrap());
        }
        for (kind, update) in updates.into_iter().enumerate() {
            let started = Instant::now();
            twin.apply_update(&update).unwrap();
            let merge = started.elapsed();
            let started = Instant::now();
            tree.apply_update(*id, &update).unwrap();
            let both = started.elapsed();
            alone.push(us(merge));
            with.push(us(both));
            refresh.push((us(both) - us(merge)).max(0.0));
            by_kind[kind].push((us(both) - us(merge)).max(0.0));
        }
    }
    println!("replayed edit stream over {} notes, 3 edits each (typed line with a hashtag, rename, tags):", notes.len());
    println!("  merge into a twin document (merge alone): {}", spread(alone));
    println!("  merge into the tree (merge plus refresh): {}", spread(with));
    println!("  refresh (the difference, per merge):      {}", spread(refresh));
    for (name, samples) in ["typed line", "rename", "tags"].iter().zip(by_kind) {
        println!("    {name:>10}: {}", spread(samples));
    }
    drop(tree);

    // ── Against an in-process server ─────────────────────────────────────
    let mut server = PimbleServer::with_config(ServerConfig::in_dir(scratch.path()));
    server.start().await.expect("the server starts");
    let url = format!("http://{}", server.addr());
    let service = PimbleClient::connect(&url).await.unwrap();
    let opened = service.open_store(&path).await.expect("the server opens the store");
    let store_id = opened.id;
    settle().await;

    // The folder to list.
    let all = service.all_entries(store_id).await.unwrap().entries;
    let named = all.iter().find(|e| e.id.to_string().starts_with("edabbfd5"));
    let folder = match named {
        Some(e) => {
            println!("listing: edabbfd5 is in this store; its folder is {}", e.parent_id.map(|p| p.to_string()).unwrap_or_default());
            e.parent_id.unwrap_or(e.id)
        }
        None => {
            let most = all.iter().filter(|e| e.is_live()).max_by_key(|e| e.stored_children.len()).unwrap();
            println!("listing: edabbfd5 is not in this store; the folder with the most children is {} ({} listed)", most.id, most.stored_children.len());
            most.id
        }
    };
    let entries = service.list_entries(store_id, folder).await.unwrap();
    let entries_len = serde_json::to_vec(&entries).unwrap().len();
    let (_, children) = service.get_children(store_id, folder).await.unwrap();
    let children_len = serde_json::to_vec(&children).unwrap().len();
    println!("listEntries: {} children, {} encoded; getChildren of the same folder: {} encoded", entries.entries.len(), kb(entries_len), kb(children_len));
    drop((all, entries, children));

    // The client's heap.
    let metanode = {
        let all = service.all_entries(store_id).await.unwrap().entries;
        let metanodes: Vec<_> = all.iter().filter(|e| e.is_live() && e.metadata.metanode.is_some()).collect();
        let query = metanodes.iter().find(|e| e.metadata.metanode.as_ref().is_some_and(|m| m.is_query()));
        match query.or(metanodes.first()) {
            Some(e) => {
                let kind = if e.metadata.metanode.as_ref().unwrap().is_query() { "a query metanode" } else { "a metanode (no query metanode in this store)" };
                println!("metanode: {} ({kind}, {:?})", e.id, e.metadata.title);
                Some(e.id)
            }
            None => {
                println!("metanode: none in this store");
                None
            }
        }
    };
    let idle = settle().await;
    let api = Pimble::new(RpcBackend::over(PimbleClient::connect(&url).await.unwrap()), "index-memory");
    let stores = api.stores().await.unwrap();
    let store = stores.iter().find(|s| s.id == store_id).unwrap().clone();
    let tags = api.tags_in(store_id).await.unwrap();
    let walked = api.walk(&store).await.unwrap();
    let forest = match metanode {
        Some(m) => Some(api.metanode_source(Addr::new(store_id, m)).await.unwrap().entries.len()),
        None => None,
    };
    let held = settle().await;
    println!("tags_in: {} tags; walk: {} nodes; metanode source: {:?} entries", tags.len(), walked.len(), forest);
    drop((tags, walked, stores, store));
    let kept = settle().await;
    drop(api);
    let freed = settle().await;
    println!("client heap: {} over idle after the three reads ({} with their answers still alive); {} freed when the Pimble was dropped", mb(kept - idle), mb(held - idle), mb(kept - freed));

    let _ = server.stop().await;
}
