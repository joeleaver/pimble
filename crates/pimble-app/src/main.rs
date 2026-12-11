//! Pimble Desktop Application
//!
//! Entry point for the Rinch-based desktop application. Everything it draws and
//! everything it talks to lives in the `pimble_app` library beside it; this file
//! only reads the command line, starts the logger and opens the window. The
//! library's `native` feature (which this binary requires) is what brings in the
//! embedded server, the tokio backend thread and the desktop shell.

// A window program on Windows: started from the Start menu, a shortcut or a
// `pimble:` link it opens no console beside its window. What it prints for
// `--install`, `--help` or a bad argument goes to the terminal it was started
// from (`attach_parent_console`).
#![cfg_attr(windows, windows_subsystem = "windows")]

use rinch::prelude::Renderer;

const USAGE: &str = "\
Usage: pimble [--new-window] [--cpu | --renderer <auto|gpu|cpu>] [<pimble: link>]
       pimble --install

  <pimble: link>    open a link in Pimble: a note's (Copy Link), or
                    pimble:settings/plugins?install=<id>; a Pimble already open
                    takes it, else this one opens with it

  --install         put this copy in your home folder (on the menu and the PATH),
                    where it keeps itself up to date

  --new-window      open another window even when Pimble is already running
                    (without it, the Pimble already running comes to the front)

  --renderer auto   draw on the GPU, and with the CPU if the GPU will not start (the default)
  --renderer gpu    draw on the GPU, and stop if it will not start
  --renderer cpu    draw with the CPU (software rendering)
  --cpu             the same as --renderer cpu

The RINCH_RENDERER environment variable (auto, gpu, cpu) overrides the flag.";

/// What the command line asks for.
#[derive(Debug, Clone, PartialEq)]
struct Options {
    renderer: Renderer,
    /// `--new-window`: a window of its own even when Pimble is running.
    new_window: bool,
}

/// What the command line asks for, or the message to exit with.
fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Options, String> {
    let mut renderer = Renderer::Auto;
    let mut new_window = false;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let value = match arg.as_str() {
            "--cpu" => {
                renderer = Renderer::Software;
                continue;
            }
            "--new-window" => {
                new_window = true;
                continue;
            }
            "--renderer" => args.next().ok_or("--renderer needs a value")?,
            "-h" | "--help" => return Err(String::new()),
            other => match other.strip_prefix("--renderer=") {
                Some(value) => value.to_string(),
                None => return Err(format!("unrecognised argument: {other}")),
            },
        };
        renderer = Renderer::parse(&value)
            .ok_or_else(|| format!("unknown renderer {value:?}; use auto, gpu or cpu"))?;
    }
    Ok(Options { renderer, new_window })
}

/// Windows: borrow the console of the terminal this was started from, if it
/// was, so what follows prints there. A window program has none of its own.
#[cfg(windows)]
fn attach_parent_console() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AttachConsole(process_id: u32) -> i32;
    }
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    // Safety: no arguments to get wrong; failing (no parent console) is fine.
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

#[cfg(not(windows))]
fn attach_parent_console() {}

fn main() {
    // Before any other thread exists: glibc ignores an arena limit set
    // after a second thread has allocated (`pimble_server::memory`).
    pimble_server::memory::tune_allocator();

    // Plugins are compiled by a child process of this program, which is
    // started with `--compile-plugin` and ends inside this call: compiling in
    // the window's own process cost about 125 MB a module while it ran and
    // kept 80 MB after (docs/EFFICIENCY_STUDY.md, "Startup, measured").
    pimble_plugin_host::wasmtime_engine::compile_out_of_process();

    // The activation token the desktop started this program with (Wayland's
    // `XDG_ACTIVATION_TOKEN`, set by the click on a `pimble:` link): taken
    // before anything else runs, since taking it changes the environment, and
    // so that nothing this program starts inherits it. It goes with the link
    // to the Pimble already open, which comes to the front with it, or to
    // this program's own first window (rinch #2880).
    // SAFETY: first thing in `main` but the allocator's settings and the
    // compiler check, which start no thread in this process (a compiler
    // child ends inside it); no other thread exists yet.
    let activation_token = unsafe { rinch::prelude::take_launch_activation_token() };

    // Anything but a lone `pimble:` link may print (an install, the usage, an
    // argument refused).
    if std::env::args().skip(1).any(|a| !a.starts_with("pimble:")) {
        attach_parent_console();
    }

    // `pimble --install` (docs/UPDATE_CONTRACT.md): copy this program into the
    // home-folder install, which keeps itself current, and stop.
    if std::env::args().nth(1).as_deref() == Some("--install") {
        match pimble_app::update::install() {
            Ok(dir) => println!("Installed Pimble {} in {}", env!("CARGO_PKG_VERSION"), dir.display()),
            Err(e) => {
                eprintln!("pimble: could not install: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
    pimble_app::update::at_start();
    // docs/DRAWING_CONTRACT.md "Large canvases", "Memory": freed room in the
    // heap (a large canvas's copies, a whole-area render) goes back.
    pimble_server::memory::spawn_memory_trimmer(std::time::Duration::from_secs(10));

    // A `pimble:` link (the operating system starts `pimble <link>` for a
    // click in a browser or a mail app) goes to the Pimble already open, if
    // one is, and this process stops there.
    let (links, args): (Vec<String>, Vec<String>) = std::env::args().skip(1).partition(|a| a.starts_with("pimble:"));
    let mut untaken_link = false;
    if let Some(link) = links.into_iter().next() {
        if hand_to_open_window(&link, activation_token.clone()) {
            return;
        }
        pimble_app::app_links::set_launch_link(link);
        untaken_link = true;
    }

    let options = match parse_args(args) {
        Ok(options) => options,
        Err(message) => {
            if message.is_empty() {
                println!("{USAGE}");
                return;
            }
            eprintln!("pimble: {message}\n\n{USAGE}");
            std::process::exit(2);
        }
    };

    pimble_server::local::set_host_kind("app");
    // The server this app starts serves every agent's MCP at `/mcp`.
    pimble_server::local::set_mcp_endpoint(pimble_mcp::http::endpoint());

    // Logging: `<data dir>/pimble/logs/pimble.log` on every platform
    // (docs/DIAGNOSTICS_CONTRACT.md section 1), and standard error where a
    // window program has one.
    pimble_server::logs::open("pimble");
    // Alpha diagnostics (docs/DIAGNOSTICS_CONTRACT.md), beside the log, with
    // a level filter of their own: what they record does not depend on
    // RUST_LOG.
    pimble_server::diagnostics::start("app");
    {
        use tracing_subscriber::prelude::*;
        let filter = tracing_subscriber::EnvFilter::from_default_env().add_directive(tracing::Level::INFO.into());
        tracing_subscriber::registry()
            .with(tracing_subscriber::fmt::layer().with_ansi(false).with_writer(pimble_server::logs::LogWriter { quiet: cfg!(windows) }).with_filter(filter))
            .with(pimble_server::diagnostics::Layer.with_filter(tracing_subscriber::filter::LevelFilter::INFO))
            .init();
    }

    // One window process owns the tray and the notifications
    // (docs/NOTIFICATIONS_CONTRACT.md "Built in wave 4"). A plain launch while
    // it runs brings it to the front, with this launch's activation token so
    // that on Wayland it may raise itself (rinch #2880), and stops once that
    // window says it came; if none says so, this one opens after all.
    let primary = pimble_app::instance::claim();
    let hand_over = || hand_to_open_window(pimble_app::app_links::COME_TO_FRONT, activation_token.clone());
    if pimble_app::instance::launch(options.new_window || untaken_link, primary, hand_over) == pimble_app::instance::Launch::HandedOver {
        return;
    }

    pimble_app::startup::began();
    tracing::info!("Starting Pimble with Rinch...");

    // Run the application
    pimble_app::desktop::run(options.renderer, activation_token);
    pimble_server::diagnostics::quit();
}

/// Hand `link`, with the activation token this program was started with, to
/// a Pimble window on this computer's server; whether one said it acted on
/// it (`openInApp` with `confirm`: the window answers once it came to the
/// front and opened the link, within `APP_LINK_CONFIRM_WAIT_MS`). No server,
/// no window listening, or one that never answers (hung, or partway through
/// quitting): `false`, and this program opens a window of its own.
fn hand_to_open_window(link: &str, activation_token: Option<String>) -> bool {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return false };
    runtime.block_on(async {
        let asked = async {
            let client = pimble_client::PimbleClient::connect(pimble_server::local::server_url()).await.ok()?;
            client.open_in_app_confirmed(link, activation_token).await.ok()
        };
        // Connecting, plus the server's own wait for the window.
        let limit = std::time::Duration::from_millis(pimble_rpc::APP_LINK_CONFIRM_WAIT_MS + 3000);
        matches!(tokio::time::timeout(limit, asked).await, Ok(Some(true)))
    })
}

#[cfg(test)]
mod args_tests {
    use super::{Options, Renderer, parse_args};

    fn parse(args: &[&str]) -> Result<Renderer, String> {
        parse_args(args.iter().map(|a| a.to_string())).map(|o| o.renderer)
    }

    #[test]
    fn new_window_is_asked_for_beside_the_renderer() {
        let parsed = |args: &[&str]| parse_args(args.iter().map(|a| a.to_string()));
        assert_eq!(parsed(&[]), Ok(Options { renderer: Renderer::Auto, new_window: false }));
        assert_eq!(parsed(&["--new-window", "--cpu"]), Ok(Options { renderer: Renderer::Software, new_window: true }));
    }

    #[test]
    fn no_arguments_mean_auto() {
        assert_eq!(parse(&[]), Ok(Renderer::Auto));
    }

    #[test]
    fn cpu_and_renderer_choose_the_renderer() {
        assert_eq!(parse(&["--cpu"]), Ok(Renderer::Software));
        assert_eq!(parse(&["--renderer", "gpu"]), Ok(Renderer::Gpu));
        assert_eq!(parse(&["--renderer=cpu"]), Ok(Renderer::Software));
        assert_eq!(parse(&["--renderer=auto"]), Ok(Renderer::Auto));
    }

    #[test]
    fn a_bad_argument_is_an_error_with_a_reason() {
        assert!(parse(&["--renderer"]).unwrap_err().contains("needs a value"));
        assert!(parse(&["--renderer", "vulkan"]).unwrap_err().contains("unknown renderer"));
        assert!(parse(&["--fast"]).unwrap_err().contains("unrecognised argument"));
        assert_eq!(parse(&["--help"]), Err(String::new()));
    }
}

#[cfg(test)]
mod collab_sync_test {
    //! Proves the new rinch M9 collaboration (`EditorHandle` + `CollabSession`)
    //! converges through the exact relay shape pimble uses — base64 yrs
    //! deltas over `BroadcastChanges`/`RemoteChanges` — and that pimble's server
    //! `apply_edit` (a `pimble_crdt::NodeDoc::apply_update`) accepts those deltas,
    //! which is the integration assumption the whole migration rests on.

    use rinch::prelude::*;
    use rinch_editor_core::{Node, Pos, Selection};

    /// The document's text, blocks joined by '\n'.
    fn doc_text(h: &EditorHandle) -> String {
        fn collect(n: &Node, out: &mut String) {
            if let Some(t) = n.text() {
                out.push_str(t);
                return;
            }
            for i in 0..n.child_count() {
                collect(n.child(i), out);
            }
        }
        let doc = h.doc();
        let mut s = String::new();
        for i in 0..doc.child_count() {
            if i > 0 {
                s.push('\n');
            }
            collect(doc.child(i), &mut s);
        }
        s
    }

    #[test]
    fn collab_converges_through_a_server_relay() {
        use std::cell::RefCell;
        use std::rc::Rc;

        // Buffers standing in for the network: A's outbound → B, B's outbound → A.
        let to_b: Rc<RefCell<Vec<Vec<u8>>>> = Rc::new(RefCell::new(Vec::new()));
        let to_a: Rc<RefCell<Vec<Vec<u8>>>> = Rc::new(RefCell::new(Vec::new()));

        // Client A hosts a fresh document and shares its snapshot.
        let a = create_editor();
        assert!(a.load_html("<p>Hello</p>"));
        let tb = to_b.clone();
        let snapshot = a
            .start_collaboration_host(move |d| tb.borrow_mut().push(d))
            .expect("host projects the flat document");

        // The pimble server loads that snapshot into its per-node `NodeDoc`
        // (what merging it through `apply_edit` does) and will apply deltas to it
        // (exactly what `apply_edit` does).
        let mut server_doc = pimble_crdt::NodeDoc::load(&snapshot).unwrap();

        // Client B joins from the snapshot and adopts the document.
        let b = create_editor();
        let ta = to_a.clone();
        b.start_collaboration_guest(&snapshot, move |d| ta.borrow_mut().push(d))
            .expect("guest joins");
        assert_eq!(doc_text(&b), "Hello", "guest adopts the host document");

        // A types " World" → delta relays to B; the server applies the same delta.
        a.set_selection(Selection::cursor(Pos(6)));
        assert!(a.insert_text(" World"));
        for d in to_b.borrow_mut().drain(..) {
            server_doc
                .apply_update(&d)
                .expect("server apply_edit accepts the collab delta");
            b.collab_receive(&d);
        }
        assert_eq!(doc_text(&a), "Hello World");
        assert_eq!(doc_text(&b), "Hello World", "A's edit reached B via the relay");

        // B prepends "! " → converges back on A.
        b.set_selection(Selection::cursor(Pos(1)));
        assert!(b.insert_text("! "));
        for d in to_a.borrow_mut().drain(..) {
            server_doc.apply_update(&d).expect("server accepts B's delta");
            a.collab_receive(&d);
        }
        assert_eq!(doc_text(&a), doc_text(&b), "both clients converge");
        assert!(doc_text(&a).contains("World") && doc_text(&a).contains('!'));
        assert_eq!(server_doc.text(), doc_text(&a), "server converges with the clients");
    }
}
