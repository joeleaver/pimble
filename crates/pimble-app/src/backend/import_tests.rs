//! Imports on the desktop's own path.

use super::line::{line, Host};
use super::*;
use crate::commands::{process_command, Context};
use pimble_import::{Files, Format};
use pimble_server::{PimbleServer, ServerConfig};

/// `process_command`, as `crate::import` asks it.
struct Desktop<'a, 'b> {
    ctx: &'a Context<'b>,
}

impl crate::import::Runner for Desktop<'_, '_> {
    async fn run(&mut self, cmd: BackendCommand) -> Option<BackendEvent> {
        process_command(self.ctx, cmd).await
    }
}

/// File > Import end to end on the desktop's own path: a real server, the
/// runner over `process_command`, an RTF file and a Scrivener project
/// written under a node of an open store.
#[tokio::test]
async fn imports_land_under_the_chosen_node() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = PimbleServer::with_config(ServerConfig {
        ..ServerConfig::in_dir(dir.path())
    });
    server.start().await.unwrap();
    let c = std::sync::Arc::new(PimbleClient::connect(format!("http://{}", server.addr())).await.unwrap());
    let (store_id, root) = c.create_store(dir.path().join("t.pimble"), "T").await.unwrap();
    let parent = c.create_node(store_id, Some(root), "document", "Inbox").await.unwrap();

    let (_ui, BackendSide { events: event_tx, .. }) = channels();
    let signal: std::sync::Arc<dyn Fn() + Send + Sync> = std::sync::Arc::new(|| {});
    let api = Arc::new(Pimble::new(RpcBackend::over(PimbleClient::connect(format!("http://{}", server.addr())).await.unwrap()), "test"));
    let ctx = Context { api: &api, host: Some(c.clone()), event_tx: &event_tx, signal_ui: &signal, client_id: "test" };
    let mut runner = Desktop { ctx: &ctx };

    let rtf = Files::from([("Letter.rtf".to_string(), br"{\rtf1\ansi Dear {\b Sam},\par}".to_vec())]);
    let event = crate::import::import(&mut runner, store_id, Some(parent), Format::Rtf, "Letter.rtf", &rtf).await;
    let BackendEvent::Imported { node_id, count: 1, .. } = event else { panic!("{event:?}") };
    let letter = c.get_node(store_id, node_id).await.unwrap();
    assert_eq!(letter.metadata.title, "Letter");
    assert_eq!(letter.parent_id, Some(parent));
    assert_eq!(pimble_crdt::NodeDoc::text_of(&letter.content).trim(), "Dear Sam,");

    let scrivx = r#"<ScrivenerProject><Binder>
        <BinderItem UUID="A" Type="DraftFolder"><Title>Draft</Title>
          <MetaData><LabelID>1</LabelID></MetaData>
          <Children>
            <BinderItem UUID="B" Type="Text"><Title>One</Title></BinderItem>
            <BinderItem UUID="C" Type="Text"><Title>Two</Title></BinderItem>
          </Children>
        </BinderItem>
      </Binder>
      <LabelSettings><Labels><Label ID="1" Color="1 0 0">Hot</Label></Labels></LabelSettings>
    </ScrivenerProject>"#;
    let scriv = Files::from([
        ("Novel.scrivx".to_string(), scrivx.as_bytes().to_vec()),
        ("Files/Data/B/content.rtf".to_string(), br"{\rtf1\ansi First.\par}".to_vec()),
    ]);
    let event = crate::import::import(&mut runner, store_id, Some(parent), Format::Scrivener, "Novel.scriv", &scriv).await;
    let BackendEvent::Imported { node_id: novel, count: 4, title, .. } = event else { panic!("{event:?}") };
    assert_eq!(title, "Novel");

    let (_, under_parent) = c.get_children(store_id, parent).await.unwrap();
    assert_eq!(under_parent.iter().map(|n| n.metadata.title.as_str()).collect::<Vec<_>>(), ["Letter", "Novel"]);
    let (_, binder) = c.get_children(store_id, novel).await.unwrap();
    let draft = &binder[0];
    assert_eq!(draft.node_type, "folder");
    assert_eq!(draft.metadata.color(), Some("#ff0000"));
    assert_eq!(draft.metadata.tags, ["Hot"]);
    let (_, chapters) = c.get_children(store_id, draft.id).await.unwrap();
    assert_eq!(chapters.iter().map(|n| n.metadata.title.as_str()).collect::<Vec<_>>(), ["One", "Two"]);
    let one = c.get_node(store_id, chapters[0].id).await.unwrap();
    assert_eq!(pimble_crdt::NodeDoc::text_of(&one.content).trim(), "First.");

    // A picture in the RTF becomes a canvas in the text holding it, its
    // bytes a blob of the store (docs/IMAGES_CONTRACT.md wave 5).
    let mut png = Vec::new();
    ::image::RgbImage::from_pixel(40, 30, ::image::Rgb([200, 120, 40]))
        .write_to(&mut std::io::Cursor::new(&mut png), ::image::ImageFormat::Png)
        .unwrap();
    let hex: String = png.iter().map(|b| format!("{b:02x}")).collect();
    let rtf = format!(r"{{\rtf1\ansi Before {{\*\shppict{{\pict\pngblip {hex}}}}} after\par}}");
    let pictured = Files::from([("Pictured.rtf".to_string(), rtf.into_bytes())]);
    let event = crate::import::import(&mut runner, store_id, Some(parent), Format::Rtf, "Pictured.rtf", &pictured).await;
    let BackendEvent::Imported { node_id: pictured, .. } = event else { panic!("{event:?}") };
    let node = c.get_node(store_id, pictured).await.unwrap();
    let doc = pimble_crdt::NodeDoc::load(&node.content).unwrap();
    let named = doc.pictures();
    assert_eq!(named.len(), 1, "one picture, named by the atom and its canvas");
    assert_eq!(named[0].store, store_id);
    assert_eq!(c.get_blob(store_id, named[0].blob).await.unwrap(), ("image/png".to_string(), png));
    assert_eq!(doc.held_canvases().len(), 1, "a canvas in the text");
    let md = doc.markdown().unwrap();
    assert!(md.contains(&format!("{}#canvas=", named[0])) && md.contains("Before") && md.contains("after"), "{md}");

    // Something that is not what it says is refused before anything is made.
    let bad = Files::from([("x.rtf".to_string(), b"hello".to_vec())]);
    let event = crate::import::import(&mut runner, store_id, Some(parent), Format::Rtf, "x.rtf", &bad).await;
    assert!(matches!(event, BackendEvent::ImportFailed { .. }), "{event:?}");
    assert_eq!(c.get_children(store_id, parent).await.unwrap().1.len(), 3);
}
/// A store folder that stops taking writes part way: what was made
/// stands and is said to be unsaved, the rest is named as left out, and
/// the store is written once the folder takes it.
#[tokio::test]
async fn an_import_says_what_a_held_folder_left_out() {
    use pimble_host::disk::faulty::{Faulted, FaultyDisk};

    let dir = tempfile::tempdir().unwrap();
    let (disk, faults) = FaultyDisk::over(pimble_host::Disk::default());
    let mut server = PimbleServer::with_config(ServerConfig { disk, ..ServerConfig::in_dir(dir.path()) });
    server.start().await.unwrap();
    let c = Arc::new(PimbleClient::connect(format!("http://{}", server.addr())).await.unwrap());
    let (store_id, root) = c.create_store(dir.path().join("t.pimble"), "T").await.unwrap();
    let (_ui, crate::protocol::BackendSide { events: event_tx, .. }) = crate::protocol::channels();
    let signal: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
    let api = Arc::new(Pimble::new(RpcBackend::over(PimbleClient::connect(format!("http://{}", server.addr())).await.unwrap()), "test"));
    let ctx = Context { api: &api, host: Some(c.clone()), event_tx: &event_tx, signal_ui: &signal, client_id: "test" };
    let mut runner = Desktop { ctx: &ctx };

    let scrivx = r#"<ScrivenerProject><Binder>
        <BinderItem UUID="A" Type="Text"><Title>One</Title></BinderItem>
        <BinderItem UUID="B" Type="Text"><Title>Two</Title></BinderItem>
        <BinderItem UUID="C" Type="Text"><Title>Three</Title></BinderItem>
    </Binder></ScrivenerProject>"#;
    let files = Files::from([
        ("Novel.scrivx".to_string(), scrivx.as_bytes().to_vec()),
        ("Files/Data/A/content.rtf".to_string(), br"{\rtf1\ansi First.\par}".to_vec()),
    ]);
    faults.fail(Faulted::Rename, "/nodes/", usize::MAX);
    let event = crate::import::import(&mut runner, store_id, Some(root), Format::Scrivener, "Novel.scriv", &files).await;
    let BackendEvent::Imported { node_id: novel, count, left_out, .. } = event else { panic!("{event:?}") };
    assert_eq!((count, left_out.unsaved), (3, 3), "{left_out:?}");
    assert_eq!((left_out.notes.as_slice(), left_out.texts.len()), (&["Three".to_string()][..], 0));
    assert!(left_out.reason.as_ref().is_some_and(|r| r.contains("Access is denied")), "{left_out:?}");
    let (_, chapters) = c.get_children(store_id, novel).await.unwrap();
    assert_eq!(chapters.iter().map(|n| n.metadata.title.as_str()).collect::<Vec<_>>(), ["One", "Two"], "each made once");

    faults.clear();
    assert!(c.save_store(store_id).await.unwrap().unsaved.is_empty());
    let one = std::fs::read(dir.path().join("t.pimble/nodes").join(format!("{}.yrs", chapters[0].id))).unwrap();
    assert_eq!(pimble_crdt::NodeDoc::text_of(&one).trim(), "First.");
}

/// The test's own server, as the line's host: a client of it, and its
/// stores, written as `save_owned` writes those of the server the app owns.
struct Fixed(Arc<PimbleClient>, Arc<tokio::sync::RwLock<pimble_store::StoreManager>>);

impl Host for Fixed {
    async fn host(&self) -> Option<Arc<PimbleClient>> {
        Some(self.0.clone())
    }
    async fn save_all(&self) -> Vec<pimble_core::UnsavedStore> {
        self.1.write().await.flush_all().await
    }
}

/// Run the line as the app does: blocking on the queue on a thread of its
/// own, the tasks it starts on the runtime's workers. (Run as a task, it
/// would block a worker, and a task it started could wait on that worker for
/// good.)
fn run_line(commands: crossbeam_channel::Receiver<BackendCommand>, host: Fixed, api: Arc<Pimble>, events: EventSender, signal: Arc<dyn Fn() + Send + Sync>) -> std::thread::JoinHandle<()> {
    let runtime = tokio::runtime::Handle::current();
    std::thread::spawn(move || runtime.block_on(async move { line(&commands, &host, &api, &events, &signal, "test").await }))
}

/// A Scrivener project of `n` notes, each with a line of text; with
/// `folder`, in a folder "Draft" followed by a note "Afterword".
fn project(n: usize, folder: bool) -> Files {
    let items: String = (0..n).map(|i| format!(r#"<BinderItem UUID="N{i}" Type="Text"><Title>Note {i}</Title></BinderItem>"#)).collect();
    let items = if folder {
        format!(r#"<BinderItem UUID="D" Type="DraftFolder"><Title>Draft</Title><Children>{items}</Children></BinderItem><BinderItem UUID="A" Type="Text"><Title>Afterword</Title></BinderItem>"#)
    } else {
        items
    };
    let mut files = Files::from([("Big.scrivx".to_string(), format!("<ScrivenerProject><Binder>{items}</Binder></ScrivenerProject>").into_bytes())]);
    for i in 0..n {
        files.insert(format!("Files/Data/N{i}/content.rtf"), format!(r"{{\rtf1\ansi Line {i}.\par}}").into_bytes());
    }
    files
}

/// Typing while a long import runs reaches the server as it is typed, and
/// what is asked after it (a save, as quitting asks for one) is answered in
/// its turn, not once the import is done: until 2026-12-17 the import held
/// the line for its whole run, so an edit typed meanwhile sat in the queue,
/// on no server, and was lost if Pimble quit first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn typing_during_an_import_is_not_held_behind_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = PimbleServer::with_config(ServerConfig::in_dir(dir.path()));
    server.start().await.unwrap();
    let url = format!("http://{}", server.addr());
    let c = Arc::new(PimbleClient::connect(url.clone()).await.unwrap());
    let (store_id, root) = c.create_store(dir.path().join("t.pimble"), "T").await.unwrap();
    let typed_in = c.create_node(store_id, Some(root), "document", "Typed in").await.unwrap();
    let mut doc = pimble_crdt::NodeDoc::load(&c.get_node(store_id, typed_in).await.unwrap().content).unwrap();
    let update = doc.replace_plain_text("typed during the import").unwrap();

    let (ui, BackendSide { commands, events }) = channels();
    let signal: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
    let api = Arc::new(Pimble::new(RpcBackend::over(PimbleClient::connect(url.clone()).await.unwrap()), "test"));
    let running = run_line(commands, Fixed(c.clone(), server.store_manager()), api, events, signal);

    const NOTES: usize = 300;
    ui.send(BackendCommand::Import { store_id, parent_id: Some(root), format: Format::Scrivener, name: "Big.scriv".into(), files: project(NOTES, false) });
    ui.send(BackendCommand::BroadcastChanges { store_id, node_id: typed_in, update });
    ui.send(BackendCommand::SaveStore { store_id });

    // The save answers once the edit is in, and before the import is done.
    let mut heard = Vec::new();
    let saved = tokio::time::timeout(std::time::Duration::from_secs(120), async {
        loop {
            match ui.try_recv() {
                Some(BackendEvent::StoreSaved { .. }) => return,
                Some(event) => heard.push(crate::protocol::variant_name(&event)),
                None => tokio::time::sleep(std::time::Duration::from_millis(5)).await,
            }
        }
    })
    .await;
    assert!(saved.is_ok(), "no StoreSaved");
    assert!(!heard.iter().any(|n| n == "Imported"), "the save waited for the import: {heard:?}");
    let file = std::fs::read(dir.path().join("t.pimble/nodes").join(format!("{typed_in}.yrs"))).unwrap();
    assert_eq!(pimble_crdt::NodeDoc::text_of(&file).trim(), "typed during the import", "the edit is on disk");

    // The import still finishes, every note made once.
    let imported = tokio::time::timeout(std::time::Duration::from_secs(300), async {
        loop {
            match ui.try_recv() {
                Some(BackendEvent::Imported { count, node_id, .. }) => return (count, node_id),
                Some(_) => {}
                None => tokio::time::sleep(std::time::Duration::from_millis(20)).await,
            }
        }
    })
    .await
    .expect("the import ends");
    assert_eq!(imported.0, NOTES + 1);
    assert_eq!(c.get_children(store_id, imported.1).await.unwrap().1.len(), NOTES);

    drop(ui);
    running.join().unwrap();
}

/// Leaving during an import (#66's quit path): the save asked as the app is
/// left is answered once what was typed before it is on disk, not after the
/// import, and `Stop` ends the line while the import still runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn leaving_during_an_import_saves_what_was_typed_and_stops() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = PimbleServer::with_config(ServerConfig::in_dir(dir.path()));
    server.start().await.unwrap();
    let url = format!("http://{}", server.addr());
    let c = Arc::new(PimbleClient::connect(url.clone()).await.unwrap());
    let (store_id, root) = c.create_store(dir.path().join("t.pimble"), "T").await.unwrap();
    let typed_in = c.create_node(store_id, Some(root), "document", "Typed in").await.unwrap();
    let mut doc = pimble_crdt::NodeDoc::load(&c.get_node(store_id, typed_in).await.unwrap().content).unwrap();
    let update = doc.replace_plain_text("typed before leaving").unwrap();

    let (ui, BackendSide { commands, events }) = channels();
    let signal: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
    let api = Arc::new(Pimble::new(RpcBackend::over(PimbleClient::connect(url.clone()).await.unwrap()), "test"));
    let running = run_line(commands, Fixed(c.clone(), server.store_manager()), api, events, signal);

    ui.send(BackendCommand::Import { store_id, parent_id: Some(root), format: Format::Scrivener, name: "Big.scriv".into(), files: project(1000, false) });
    ui.send(BackendCommand::BroadcastChanges { store_id, node_id: typed_in, update });
    ui.send(BackendCommand::SaveAll { ask: 7 });

    let mut heard = Vec::new();
    let unsaved = tokio::time::timeout(std::time::Duration::from_secs(120), async {
        loop {
            match ui.try_recv() {
                Some(BackendEvent::AllSaved { ask: 7, unsaved }) => return unsaved,
                Some(event) => heard.push(crate::protocol::variant_name(&event)),
                None => tokio::time::sleep(std::time::Duration::from_millis(5)).await,
            }
        }
    })
    .await
    .expect("SaveAll is answered");
    assert!(unsaved.is_empty(), "{unsaved:?}");
    assert!(!heard.iter().any(|n| n == "Imported"), "the save waited for the import: {heard:?}");
    let file = std::fs::read(dir.path().join("t.pimble/nodes").join(format!("{typed_in}.yrs"))).unwrap();
    assert_eq!(pimble_crdt::NodeDoc::text_of(&file).trim(), "typed before leaving", "the edit is on disk");

    // `Stop` ends the line in its turn, without waiting for the import (still
    // running, or this proves nothing). `ui` stays open, so only `Stop` can.
    while let Some(event) = ui.try_recv() {
        assert!(!matches!(event, BackendEvent::Imported { .. }), "the import ended before Stop: the test proves nothing");
    }
    ui.send(BackendCommand::Stop);
    let ended = tokio::task::spawn_blocking(move || running.join());
    tokio::time::timeout(std::time::Duration::from_secs(10), ended)
        .await
        .expect("Stop ended the line")
        .unwrap()
        .unwrap();
}

/// What the person does to an import's notes while it runs stands, and the
/// import goes on around it: a folder renamed and moved keeps its new name
/// and place and the notes made after the move still go in it; once it is
/// deleted, what is left of it is left out and named, and the rest of the
/// import is made. Put Back brings the folder back with what was made in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_import_s_notes_may_be_renamed_moved_and_deleted_while_it_runs() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = PimbleServer::with_config(ServerConfig::in_dir(dir.path()));
    server.start().await.unwrap();
    let url = format!("http://{}", server.addr());
    let c = Arc::new(PimbleClient::connect(url.clone()).await.unwrap());
    let (store_id, root) = c.create_store(dir.path().join("t.pimble"), "T").await.unwrap();
    let elsewhere = c.create_node(store_id, Some(root), "document", "Elsewhere").await.unwrap();

    let (ui, BackendSide { commands, events }) = channels();
    let signal: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
    let api = Arc::new(Pimble::new(RpcBackend::over(PimbleClient::connect(url.clone()).await.unwrap()), "test"));
    let running = run_line(commands, Fixed(c.clone(), server.store_manager()), api, events, signal);

    const NOTES: usize = 1000;
    ui.send(BackendCommand::Import { store_id, parent_id: Some(root), format: Format::Scrivener, name: "Big.scriv".into(), files: project(NOTES, true) });

    let titled = |nodes: &[pimble_core::Node], title: &str| nodes.iter().find(|n| n.metadata.title == title).map(|n| n.id);
    let (big, draft) = tokio::time::timeout(std::time::Duration::from_secs(60), async {
        loop {
            let under_root = c.get_children(store_id, root).await.unwrap().1;
            if let Some(big) = titled(&under_root, "Big") {
                if let Some(draft) = titled(&c.get_children(store_id, big).await.unwrap().1, "Draft") {
                    return (big, draft);
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("the folder being made did not happen in time");

    // Renamed and moved: what is made from now on still goes in it.
    c.edit_node(store_id, draft, "person", |doc, now| doc.set_title("Chapter One", now)).await.unwrap();
    c.move_node(store_id, draft, elsewhere, pimble_core::Place::Last).await.unwrap();
    let before_move = c.get_children(store_id, draft).await.unwrap().1.len();
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        while c.get_children(store_id, draft).await.unwrap().1.len() < before_move + 5 {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("notes going in the moved folder did not happen in time");

    // Deleted, the whole place it was moved to.
    c.delete_node(store_id, elsewhere).await.unwrap();
    let mut early = false;
    while let Some(event) = ui.try_recv() {
        early |= matches!(event, BackendEvent::Imported { .. });
    }
    assert!(!early, "the import ended before the folder was deleted: the test proves nothing");

    let (count, left_out) = tokio::time::timeout(std::time::Duration::from_secs(300), async {
        loop {
            match ui.try_recv() {
                Some(BackendEvent::Imported { count, left_out, .. }) => return (count, left_out),
                Some(_) => {}
                None => tokio::time::sleep(std::time::Duration::from_millis(20)).await,
            }
        }
    })
    .await
    .expect("the import ending did not happen in time");
    assert!(!left_out.notes.is_empty(), "the folder was deleted before its last note: {count}");
    assert_eq!(count + left_out.notes.len(), NOTES + 3, "every note made once or left out: {left_out:?}");
    assert!(left_out.notes.iter().all(|t| t.starts_with("Note ")), "only what goes in the folder is left out: {left_out:?}");
    assert_eq!(left_out.reason.as_deref(), Some("\"Draft\" was deleted while the import ran"));
    assert!(titled(&c.get_children(store_id, big).await.unwrap().1, "Afterword").is_some(), "the import went on after the folder");

    c.undelete_node(store_id, elsewhere).await.unwrap();
    assert_eq!(c.get_children(store_id, elsewhere).await.unwrap().1.iter().map(|n| n.id).collect::<Vec<_>>(), [draft]);
    assert_eq!(c.get_node(store_id, draft).await.unwrap().metadata.title, "Chapter One");
    assert_eq!(c.get_children(store_id, draft).await.unwrap().1.len(), count - 3, "every note made in it is back with it");

    drop(ui);
    running.join().unwrap();
}
