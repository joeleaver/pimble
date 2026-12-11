//! A home-folder install that keeps itself current (docs/UPDATE_CONTRACT.md).
//!
//! `pimble --install` copies the running binaries into the install folder and
//! marks it; a binary running from a marked folder checks the release feed,
//! downloads and verifies a newer package, stages it beside itself, and on
//! "Restart to update" moves it into place and starts it. Nothing here runs for
//! a binary outside a marked folder.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use rinch::prelude::*;
use serde::Deserialize;

use crate::state::{AppStore, UpdateStatus};

/// The release feed: the accounts service's view of the latest GitHub release.
const FEED: &str = "https://pimble.app/api/v1/releases";
/// The key release packages are signed with (`crate::RELEASE_KEY`).
const PUBLIC_KEY: &str = crate::RELEASE_KEY;
/// The file that makes a folder a managed install.
const MARKER: &str = "pimble-install.json";
/// Where an update waits for "Restart to update", inside the install folder.
const STAGE: &str = "update";
const CURRENT: &str = env!("CARGO_PKG_VERSION");

const FIRST_CHECK: Duration = Duration::from_secs(30);
/// Hourly, so a release that comes out while an older one waits for "Restart
/// to update" takes its place: checked daily, an app that staged 0.28.9 one
/// night still offered it the next afternoon, after 0.28.12 was out, and
/// updating took two restarts (Will, 2026-11-20). A check is one small read
/// of the feed (cached ten minutes by the accounts service); a package is
/// fetched only when it is newer than the one waiting.
const CHECK_EVERY: Duration = Duration::from_secs(60 * 60);

#[cfg(target_os = "linux")]
const OS: &str = "linux";
#[cfg(target_os = "windows")]
const OS: &str = "windows";
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
const OS: &str = "other";

const PACKAGE_SUFFIX: &str = if cfg!(windows) { ".zip" } else { ".tar.gz" };
const EXE: &str = if cfg!(windows) { "pimble.exe" } else { "pimble" };
const MCP: &str = if cfg!(windows) { "pimble-mcp.exe" } else { "pimble-mcp" };

// ── The install ─────────────────────────────────────────────────────────────

/// The folder `--install` puts the app in.
pub fn install_dir() -> Option<PathBuf> {
    let base = dirs::data_local_dir()?;
    Some(if cfg!(windows) { base.join("Programs").join("Pimble") } else { base.join("pimble").join("app") })
}

/// The managed install the running binary is in, if it is in one: found
/// once, the first time it is asked (at start), since an install replaced
/// under a running app leaves Linux naming its program "pimble (deleted)",
/// which no longer resolves.
pub fn managed_dir() -> Option<PathBuf> {
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(find_managed_dir).clone()
}

fn find_managed_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe = match exe.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
        Some(was) => PathBuf::from(was),
        None => exe,
    };
    let dir = exe.canonicalize().ok()?.parent()?.to_path_buf();
    dir.join(MARKER).is_file().then_some(dir)
}

/// The version the install's marker names: what is on disk, which is newer
/// than this process when an update was installed under it (by hand, or by
/// another copy's "Restart to update").
fn installed_version(dir: &Path) -> Option<String> {
    let marker: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join(MARKER)).ok()?).ok()?;
    Some(marker.get("version")?.as_str()?.to_string())
}

/// A version newer than this process that a restart reaches: one staged, or
/// one already installed in place.
fn waiting_version(dir: &Path) -> Option<String> {
    staged_version(dir).filter(|v| newer_than_current(v)).or_else(|| installed_version(dir).filter(|v| newer_than_current(v)))
}

/// `pimble --install`: copy this binary and the `pimble-mcp` beside it into
/// [`install_dir`], mark it, and (on Linux) put it on the PATH and in the menu.
pub fn install() -> Result<PathBuf, String> {
    let dir = install_dir().ok_or("no local data folder to install into")?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    let exe = std::env::current_exe().map_err(|e| format!("finding this program: {e}"))?;
    let from = exe.parent().ok_or("this program has no folder")?;
    let mut copied = vec![EXE];
    copy_over(&exe, &dir.join(EXE))?;
    if from.join(MCP).is_file() {
        copy_over(&from.join(MCP), &dir.join(MCP))?;
        copied.push(MCP);
    }
    write_marker(&dir, CURRENT)?;
    #[cfg(target_os = "linux")]
    desktop_integration(&dir, &copied)?;
    let _ = copied;
    Ok(dir)
}

fn write_marker(dir: &Path, version: &str) -> Result<(), String> {
    let body = serde_json::json!({ "version": version }).to_string();
    std::fs::write(dir.join(MARKER), body).map_err(|e| format!("writing the install marker: {e}"))
}

/// Copy `from` to `to` through a file beside `to`, so a running `to` is never
/// half written.
fn copy_over(from: &Path, to: &Path) -> Result<(), String> {
    let tmp = to.with_extension("incoming");
    std::fs::copy(from, &tmp).map_err(|e| format!("copying {}: {e}", from.display()))?;
    replace_file(&tmp, to)
}

/// Move `new` over `dest`. On Linux a rename: a running `dest` keeps its open
/// file. Windows will not replace a running program, but it will rename one, so
/// the old file steps aside to `*.old` first ([`clean_up`] removes it).
fn replace_file(new: &Path, dest: &Path) -> Result<(), String> {
    if cfg!(windows) && dest.exists() {
        let old = dest.with_extension("old");
        let _ = std::fs::remove_file(&old);
        std::fs::rename(dest, &old).map_err(|e| format!("moving {} aside: {e}", dest.display()))?;
    }
    std::fs::rename(new, dest).map_err(|e| format!("putting {} in place: {e}", dest.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dest, std::fs::Permissions::from_mode(0o755));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn desktop_integration(dir: &Path, binaries: &[&str]) -> Result<(), String> {
    let data = dirs::data_local_dir().ok_or("no local data folder")?;
    if let Some(bin) = dirs::executable_dir() {
        std::fs::create_dir_all(&bin).map_err(|e| format!("creating {}: {e}", bin.display()))?;
        for name in binaries {
            let link = bin.join(name);
            // Replace a link (an earlier install's); never a file someone put there.
            if link.symlink_metadata().map(|m| m.file_type().is_symlink()).unwrap_or(false) {
                let _ = std::fs::remove_file(&link);
            }
            if !link.exists() {
                std::os::unix::fs::symlink(dir.join(name), &link)
                    .map_err(|e| format!("linking {}: {e}", link.display()))?;
            }
        }
    }
    let icons = data.join("icons").join("hicolor");
    let pngs: [(&str, &[u8]); 5] = [
        ("32x32", include_bytes!("../../../assets/brand/png/pimble-32.png")),
        ("48x48", include_bytes!("../../../assets/brand/png/pimble-48.png")),
        ("64x64", include_bytes!("../../../assets/brand/png/pimble-64.png")),
        ("128x128", include_bytes!("../../../assets/brand/png/pimble-128.png")),
        ("256x256", include_bytes!("../../../assets/brand/png/pimble-256.png")),
    ];
    for (size, bytes) in pngs {
        let at = icons.join(size).join("apps");
        std::fs::create_dir_all(&at).map_err(|e| format!("creating {}: {e}", at.display()))?;
        std::fs::write(at.join("pimble.png"), bytes).map_err(|e| format!("writing an icon: {e}"))?;
    }
    let scalable = icons.join("scalable").join("apps");
    std::fs::create_dir_all(&scalable).map_err(|e| format!("creating {}: {e}", scalable.display()))?;
    std::fs::write(scalable.join("pimble.svg"), include_bytes!("../../../assets/brand/pimble-icon.svg"))
        .map_err(|e| format!("writing an icon: {e}"))?;
    let apps = data.join("applications");
    std::fs::create_dir_all(&apps).map_err(|e| format!("creating {}: {e}", apps.display()))?;
    std::fs::write(apps.join(DESKTOP_FILE), desktop_entry(dir)).map_err(|e| format!("writing the menu entry: {e}"))?;
    claim_links(&apps);
    Ok(())
}

#[cfg(target_os = "linux")]
const DESKTOP_FILE: &str = "pimble.desktop";

/// The menu entry, which also says Pimble opens `pimble:` links
/// (docs/SETTINGS_CONTRACT.md section 12): the link arrives as `%u`.
#[cfg(target_os = "linux")]
fn desktop_entry(dir: &Path) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=Pimble\nComment=Your notes, on your disk, shared when you choose\n\
         Exec={} %u\nIcon=pimble\nTerminal=false\nCategories=Office;Utility;\nStartupWMClass=pimble\n\
         MimeType=x-scheme-handler/pimble;\n",
        dir.join(EXE).display()
    )
}

/// Make Pimble the program that opens `pimble:` links, as far as the desktop
/// lets a user say so. Best effort: a desktop without `xdg-mime` reads the
/// entry's `MimeType` line itself.
#[cfg(target_os = "linux")]
fn claim_links(apps: &Path) {
    let quiet = |cmd: &mut std::process::Command| cmd.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
    let _ = quiet(std::process::Command::new("update-desktop-database").arg(apps));
    let _ = quiet(std::process::Command::new("xdg-mime").args(["default", DESKTOP_FILE, "x-scheme-handler/pimble"]));
}

/// An installed copy says it opens `pimble:` links, once: copies installed
/// before 0.20 got a menu entry without it, and an update never rewrites the
/// entry. On Windows, the same in the user's own registry (the installer
/// writes it for a new install; this covers one updated in place).
fn register_links(dir: &Path) {
    #[cfg(target_os = "linux")]
    {
        let Some(apps) = dirs::data_local_dir().map(|d| d.join("applications")) else { return };
        let path = apps.join(DESKTOP_FILE);
        let want = desktop_entry(dir);
        if std::fs::read_to_string(&path).is_ok_and(|have| have == want) {
            return;
        }
        if std::fs::create_dir_all(&apps).and_then(|_| std::fs::write(&path, want)).is_ok() {
            claim_links(&apps);
            tracing::info!("pimble: links now open in this copy ({})", path.display());
        }
    }
    #[cfg(windows)]
    {
        let exe = dir.join(EXE);
        let command = format!("\"{}\" \"%1\"", exe.display());
        let key = r"HKCU\Software\Classes\pimble";
        let reg = |args: &[&str]| {
            std::process::Command::new("reg")
                .args(args)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        };
        let open = format!(r"{key}\shell\open\command");
        let current = std::process::Command::new("reg").args(["query", &open, "/ve"]).output().ok();
        if current.is_some_and(|o| String::from_utf8_lossy(&o.stdout).contains(&command)) {
            return;
        }
        let done = reg(&["add", key, "/ve", "/d", "URL:Pimble", "/f"])
            && reg(&["add", key, "/v", "URL Protocol", "/d", "", "/f"])
            && reg(&["add", &open, "/ve", "/d", &command, "/f"]);
        if done {
            tracing::info!("pimble: links now open in this copy ({})", exe.display());
        }
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    let _ = dir;
}

// ── At start ────────────────────────────────────────────────────────────────

/// Before anything else in a process started by "Restart to update": wait for
/// the process it replaces to exit, so the two never hold the server's port at
/// once. Then tidy what an earlier update left.
pub fn at_start() {
    if let Some(pid) = std::env::var("PIMBLE_WAIT_FOR_PID").ok().and_then(|p| p.parse::<u32>().ok()) {
        std::env::remove_var("PIMBLE_WAIT_FOR_PID");
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while process_alive(pid) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    if let Some(dir) = managed_dir() {
        clean_up(&dir);
    }
}

fn process_alive(pid: u32) -> bool {
    if cfg!(target_os = "linux") {
        Path::new(&format!("/proc/{pid}")).exists()
    } else if cfg!(windows) {
        std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()))
            .unwrap_or(false)
    } else {
        false
    }
}

fn clean_up(dir: &Path) {
    for name in [EXE, MCP] {
        let _ = std::fs::remove_file(dir.join(name).with_extension("old"));
    }
    // A staged update this version has already reached (installed by hand, say).
    if staged_version(dir).is_some_and(|v| !newer_than_current(&v)) {
        let _ = std::fs::remove_dir_all(dir.join(STAGE));
    }
}

// ── The check ───────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct Feed {
    version: String,
    assets: Vec<FeedAsset>,
}

#[derive(Deserialize)]
struct FeedAsset {
    name: String,
    os: String,
    url: String,
    #[serde(default)]
    signature_url: Option<String>,
}

fn newer_than_current(version: &str) -> bool {
    newer_than(version, CURRENT)
}

fn newer_than(version: &str, than: &str) -> bool {
    let parse = |v: &str| semver::Version::parse(v.trim_start_matches('v')).ok();
    match (parse(version), parse(than)) {
        (Some(v), Some(than)) => v > than,
        _ => false,
    }
}

fn staged_version(dir: &Path) -> Option<String> {
    let stage = dir.join(STAGE);
    let ready: serde_json::Value = serde_json::from_slice(&std::fs::read(stage.join("ready.json")).ok()?).ok()?;
    let version = ready.get("version")?.as_str()?.to_string();
    stage.join(EXE).is_file().then_some(version)
}

/// Check the feed once; stage a newer verified package. Answers the version
/// that is staged, if one is.
fn check_and_stage(dir: &Path) -> Result<Option<String>, String> {
    let feed_url = std::env::var("PIMBLE_UPDATE_FEED").unwrap_or_else(|_| FEED.to_string());
    let client = reqwest::blocking::Client::builder()
        .user_agent(format!("pimble/{CURRENT}"))
        .timeout(Duration::from_secs(600))
        .build()
        .map_err(|e| e.to_string())?;
    let get = |url: &str| -> Result<Vec<u8>, String> {
        let resp = client.get(url).send().and_then(|r| r.error_for_status()).map_err(|e| format!("{url}: {e}"))?;
        resp.bytes().map(|b| b.to_vec()).map_err(|e| format!("{url}: {e}"))
    };
    let feed: Feed = serde_json::from_slice(&get(&feed_url)?).map_err(|e| format!("reading the feed: {e}"))?;
    let version = feed.version.trim_start_matches('v').to_string();
    if !newer_than_current(&version) {
        return Ok(None);
    }
    // Already installed under this process: nothing to fetch, a restart
    // reaches it.
    if installed_version(dir).is_some_and(|v| !newer_than(&version, &v)) {
        return Ok(installed_version(dir).filter(|v| newer_than_current(v)));
    }
    if staged_version(dir).as_deref() == Some(version.as_str()) {
        return Ok(Some(version));
    }
    let asset = feed
        .assets
        .iter()
        .find(|a| a.os == OS && a.name.ends_with(PACKAGE_SUFFIX))
        .ok_or_else(|| format!("{version} has no {OS} package"))?;
    let package = get(&asset.url)?;
    let signature = get(&asset.signature_url.clone().unwrap_or_else(|| format!("{}.sig", asset.url)))?;
    verify(&package, &signature)?;

    let stage = dir.join(STAGE);
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir_all(&stage).map_err(|e| format!("creating {}: {e}", stage.display()))?;
    let archive = stage.join(format!("package{PACKAGE_SUFFIX}"));
    std::fs::write(&archive, &package).map_err(|e| format!("saving the package: {e}"))?;
    let unpacked = std::process::Command::new("tar")
        .arg("-xf")
        .arg(&archive)
        .arg("-C")
        .arg(&stage)
        .status()
        .map_err(|e| format!("running tar: {e}"))?;
    let _ = std::fs::remove_file(&archive);
    if !unpacked.success() || !stage.join(EXE).is_file() {
        let _ = std::fs::remove_dir_all(&stage);
        return Err(format!("the {version} package did not unpack to a {EXE}"));
    }
    std::fs::write(stage.join("ready.json"), serde_json::json!({ "version": version }).to_string())
        .map_err(|e| format!("marking the update ready: {e}"))?;
    Ok(Some(version))
}

/// Does `signature` sign `package` with the compiled-in key?
fn verify(package: &[u8], signature: &[u8]) -> Result<(), String> {
    verify_with(PUBLIC_KEY, package, signature)
}

fn verify_with(public_key: &str, package: &[u8], signature: &[u8]) -> Result<(), String> {
    pimble_plugin_host::library::verify_signature(public_key, package, signature).map_err(|e| format!("the package: {e}"))
}

// ── The app's side ──────────────────────────────────────────────────────────

thread_local! {
    static STORE: Cell<Option<AppStore>> = const { Cell::new(None) };
}
/// A version the checker staged, handed to the main thread.
static STAGED: Mutex<Option<String>> = Mutex::new(None);
/// Where checking stands, handed to the main thread for Help > About.
static STATUS: Mutex<Option<UpdateStatus>> = Mutex::new(None);
/// Wakes the checker for "Check Now".
static WAKE: Mutex<Option<std::sync::mpsc::Sender<()>>> = Mutex::new(None);

fn report(status: UpdateStatus) {
    *STATUS.lock().unwrap() = Some(status);
    run_on_main_thread(|| {
        let Some(status) = STATUS.lock().unwrap().take() else { return };
        if let Some(store) = STORE.with(Cell::get) {
            crate::update_required::updater_reported(store, &status);
            store.update_status.set(status);
        }
    });
}

fn now_text() -> String {
    chrono::Local::now().format("%-d %b %Y, %H:%M").to_string()
}

/// Help > About's "Check Now": run a check at once (in a managed install).
pub fn check_now() {
    if let Some(wake) = WAKE.lock().unwrap().as_ref() {
        let _ = wake.send(());
    }
}

/// Offer a staged update at once, and check in the background from now on.
/// Does nothing outside a managed install.
pub fn start(store: AppStore) {
    let Some(dir) = managed_dir() else {
        store.update_status.set(UpdateStatus::NotInstalled);
        return;
    };
    STORE.with(|s| s.set(Some(store)));
    register_links(&dir);
    store.update_status.set(UpdateStatus::Waiting);
    if let Some(version) = waiting_version(&dir) {
        store.update_ready.set(Some(version.clone()));
        store.update_status.set(UpdateStatus::Ready { version });
    }
    let (wake, woken) = std::sync::mpsc::channel::<()>();
    *WAKE.lock().unwrap() = Some(wake);
    std::thread::Builder::new()
        .name("pimble-update".into())
        .spawn(move || {
            // The first check half a minute after start, then hourly, or at
            // once when asked.
            let _ = woken.recv_timeout(FIRST_CHECK);
            loop {
                report(UpdateStatus::Checking);
                match check_and_stage(&dir) {
                    Ok(Some(version)) => {
                        *STAGED.lock().unwrap() = Some(version.clone());
                        run_on_main_thread(deliver);
                        report(UpdateStatus::Ready { version });
                    }
                    // Nothing new to fetch, but one may already be waiting
                    // for a restart: that stays what About offers.
                    Ok(None) => match waiting_version(&dir) {
                        // Installed in place under this process since it
                        // started: the bar offers the restart too.
                        Some(version) => {
                            *STAGED.lock().unwrap() = Some(version.clone());
                            run_on_main_thread(deliver);
                            report(UpdateStatus::Ready { version });
                        }
                        None => {
                            tracing::info!("update check: {CURRENT} is the latest");
                            report(UpdateStatus::UpToDate { at: now_text() });
                        }
                    },
                    Err(e) => {
                        tracing::warn!("update check: {e}");
                        report(UpdateStatus::Failed { reason: e, at: now_text() });
                    }
                }
                let _ = woken.recv_timeout(CHECK_EVERY);
            }
        })
        .ok();
}

fn deliver() {
    let Some(version) = STAGED.lock().unwrap().take() else { return };
    if let Some(store) = STORE.with(Cell::get) {
        tracing::info!("update {version} is ready");
        store.update_ready.set(Some(version));
    }
}

/// "Restart to update": move the staged binaries into place, start the new
/// one, and close this window.
pub fn restart_to_update(store: AppStore) {
    match apply(&std::env::args().skip(1).collect::<Vec<_>>()) {
        Ok(()) => close_current_window(),
        Err(e) => {
            tracing::warn!("restart to update: {e}");
            store.update_ready.set(None);
            store.notice.set(format!("The update could not be installed: {e}"));
        }
    }
}

fn apply(args: &[String]) -> Result<(), String> {
    let dir = managed_dir().ok_or("this copy of Pimble is not an installed one")?;
    let stage = dir.join(STAGE);
    // A staged update newer than what is installed is moved into place; one
    // installed under this process already is (it is only started).
    let version = match staged_version(&dir) {
        Some(staged) if installed_version(&dir).is_none_or(|installed| newer_than(&staged, &installed)) => {
            for name in [EXE, MCP] {
                if stage.join(name).is_file() {
                    replace_file(&stage.join(name), &dir.join(name))?;
                }
            }
            write_marker(&dir, &staged)?;
            let _ = std::fs::remove_dir_all(&stage);
            staged
        }
        _ => {
            let _ = std::fs::remove_dir_all(&stage);
            installed_version(&dir).filter(|v| newer_than_current(v)).ok_or("no update is ready")?
        }
    };
    std::process::Command::new(dir.join(EXE))
        .args(args)
        .env("PIMBLE_WAIT_FOR_PID", std::process::id().to_string())
        .spawn()
        .map_err(|e| format!("starting {version}: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An install replaced under the running app (tools/install-release.sh,
    /// or another window's "Restart to update") is a restart away: nothing
    /// to download, and a staged copy no newer than it is not moved in.
    #[test]
    fn a_newer_install_in_place_waits_for_a_restart() {
        let dir = std::env::temp_dir().join(format!("pimble-update-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(STAGE)).unwrap();
        write_marker(&dir, CURRENT).unwrap();
        assert_eq!(waiting_version(&dir), None);
        write_marker(&dir, "99.0.0").unwrap();
        assert_eq!(installed_version(&dir).as_deref(), Some("99.0.0"));
        assert_eq!(waiting_version(&dir).as_deref(), Some("99.0.0"));
        std::fs::write(dir.join(STAGE).join(EXE), b"new").unwrap();
        std::fs::write(dir.join(STAGE).join("ready.json"), r#"{"version":"99.1.0"}"#).unwrap();
        assert_eq!(waiting_version(&dir).as_deref(), Some("99.1.0"));
        assert!(newer_than("99.1.0", "99.0.0") && !newer_than("99.0.0", "99.0.0"));
        let _ = std::fs::remove_dir_all(&dir);
    }
    use ed25519_dalek::{Signer, SigningKey};

    fn key_pair() -> (SigningKey, String) {
        use base64::Engine as _;
        let signing = SigningKey::from_bytes(&[7u8; 32]);
        let public = base64::engine::general_purpose::STANDARD.encode(signing.verifying_key().to_bytes());
        (signing, public)
    }

    #[test]
    fn a_package_signed_with_the_key_verifies_and_nothing_else_does() {
        let (signing, public) = key_pair();
        let package = b"pimble 1.2.3";
        let signature = signing.sign(package).to_bytes();
        assert!(verify_with(&public, package, &signature).is_ok());
        assert!(verify_with(&public, b"pimble 1.2.4", &signature).is_err());
        let other = SigningKey::from_bytes(&[8u8; 32]).sign(package).to_bytes();
        assert!(verify_with(&public, package, &other).is_err());
        assert!(verify_with(&public, package, &signature[..63]).is_err());
    }

    #[test]
    fn a_build_without_a_key_refuses_every_update() {
        let (signing, _) = key_pair();
        let signature = signing.sign(b"x").to_bytes();
        let refused = verify_with("not a key", b"x", &signature).unwrap_err();
        assert!(refused.contains("no signing key"), "{refused}");
    }

    #[test]
    fn only_a_later_version_is_an_update() {
        assert!(newer_than_current("v999.0.0"));
        assert!(newer_than_current("999.0.0"));
        assert!(!newer_than_current(CURRENT));
        assert!(!newer_than_current("0.0.1"));
        assert!(!newer_than_current("garbage"));
    }

    #[test]
    fn the_feed_reads_with_and_without_signature_urls() {
        let feed: Feed = serde_json::from_str(
            r#"{"version":"v1.0.0","published_at":null,"assets":[
                {"name":"a.tar.gz","os":"linux","url":"u","size":1,"signature_url":"s"},
                {"name":"b.zip","os":"windows","url":"v","size":1}]}"#,
        )
        .unwrap();
        assert_eq!(feed.assets[0].signature_url.as_deref(), Some("s"));
        assert_eq!(feed.assets[1].signature_url, None);
    }
}
