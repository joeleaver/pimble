//! An MCP app's config file, as Pimble reads and changes it: the `mcpServers`
//! object of a JSON file (Claude, Cursor) or the `[mcp_servers]` table of
//! ChatGPT / Codex's `config.toml`. An entry reaches Pimble one of two ways
//! (docs/MCP_CONTRACT.md, "One MCP for every agent", item 8): it names the
//! server's `/mcp` URL with the key as a bearer header, which Pimble writes
//! wherever the app takes a URL, or it runs `pimble-mcp` with the key in its
//! environment (the bridge, a pipe to the same `/mcp`), which Pimble writes
//! only where the app takes nothing but a command, and still reads in entries
//! written before 2026-12-08. Pimble changes only the entries it is
//! asked to, keeps the rest of the file as written, keeps the old file beside
//! it as `.pimble-backup`, and writes the new one in one rename. A file that
//! does not parse is left alone.

use std::path::{Path, PathBuf};

/// The environment variable that carries an agent's key to `pimble-mcp`.
pub const KEY_VAR: &str = "PIMBLE_AGENT_KEY";

/// How a config file is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// `mcpServers` in a JSON object.
    Json,
    /// `[mcp_servers]` in TOML.
    Toml,
}

/// What Pimble reads of an entry: the command it runs or the URL it names,
/// and the agent key in its environment or its bearer header, each missing
/// when the entry has none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub command: Option<String>,
    pub url: Option<String>,
    pub key: Option<String>,
}

impl Entry {
    /// Whether the entry reaches Pimble's MCP: its command is a file named
    /// `pimble-mcp` (or `pimble-mcp.exe`), wherever it is installed, or its
    /// URL is `/mcp` on this computer's loopback, at any port.
    pub fn runs_pimble(&self) -> bool {
        let runs = self.command.as_deref().is_some_and(|c| {
            let name = c.rsplit(['/', '\\']).next().unwrap_or(c);
            name == "pimble-mcp" || name.eq_ignore_ascii_case("pimble-mcp.exe")
        });
        runs || self.url.as_deref().is_some_and(is_pimble_url)
    }

    /// The agent the entry's key names, if it carries an agent key.
    pub fn agent(&self) -> Option<uuid::Uuid> {
        self.key.as_deref().and_then(pimble_rpc::agent_id_of_key)
    }
}

/// Whether `url` is Pimble's `/mcp` on loopback (`127.0.0.1`, `localhost`,
/// `[::1]`), any port.
fn is_pimble_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else { return false };
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split_once(']').map(|(h, _)| h).unwrap_or(""),
        None => authority.split(':').next().unwrap_or(""),
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1") && path.trim_end_matches('/') == "mcp"
}

/// How a new entry reaches Pimble.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via<'a> {
    /// `pimble-mcp` at this path, the key in its environment.
    Bridge(&'a str),
    /// The server's `/mcp` at this URL, the key as `Authorization: Bearer`.
    Http(&'a str),
}

/// An entry to write: how it reaches Pimble, its key, and whether it names
/// its transport (`"type": "stdio"` or `"http"`, as the app's own tools
/// write it in `~/.claude.json`).
#[derive(Clone, Copy, Debug)]
pub struct NewEntry<'a> {
    pub name: &'a str,
    pub via: Via<'a>,
    pub key: &'a str,
    pub typed: bool,
}

/// A change to one file: the entries `drop` says yes to come out, then `add`
/// (if any) goes in under its name, replacing an entry of that name.
pub struct Change<'a> {
    pub drop: &'a dyn Fn(&str, &Entry) -> bool,
    pub add: Option<NewEntry<'a>>,
}

/// The entries a change took out, by name, and whether it wrote the file.
#[derive(Debug, Default)]
pub struct Changed {
    pub dropped: Vec<(String, Entry)>,
    pub written: bool,
}

/// The name an agent's entry takes in an app's config: `pimble-<name>`.
pub fn entry_name(agent_name: &str) -> String {
    let slug: String = agent_name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if slug.is_empty() { "pimble".into() } else { format!("pimble-{slug}") }
}

/// The JSON of an entry.
pub fn entry_json(entry: &NewEntry) -> serde_json::Value {
    let (mut json, kind) = match entry.via {
        Via::Bridge(command) => (serde_json::json!({ "command": command, "env": { KEY_VAR: entry.key } }), "stdio"),
        Via::Http(url) => (serde_json::json!({ "url": url, "headers": { "Authorization": bearer(entry.key) } }), "http"),
    };
    if entry.typed {
        json["type"] = serde_json::json!(kind);
    }
    json
}

/// The `Authorization` header that carries `key`.
fn bearer(key: &str) -> String {
    format!("Bearer {key}")
}

/// The key a bearer header carries.
fn key_of_bearer(header: &str) -> Option<String> {
    header.strip_prefix("Bearer ").map(|k| k.trim().to_string()).filter(|k| !k.is_empty())
}

/// The whole snippet to paste, in the file's format.
pub fn snippet(format: Format, entry: &NewEntry) -> String {
    match format {
        Format::Toml => {
            let mut doc = toml_edit::Document::new();
            if let Some(servers) = toml_servers(&mut doc) {
                servers.insert(entry.name, toml_entry(entry));
            }
            doc.to_string()
        }
        Format::Json => {
            let config = serde_json::json!({ "mcpServers": { entry.name: entry_json(entry) } });
            serde_json::to_string_pretty(&config).unwrap_or_default()
        }
    }
}

/// The entries of the file at `path`; none when there is no file.
pub fn read_entries(path: &Path, format: Format) -> Result<Vec<(String, Entry)>, String> {
    let Some(text) = read(path)? else { return Ok(Vec::new()) };
    match format {
        Format::Json => {
            let config = parse_json(path, &text)?;
            Ok(config.get("mcpServers").and_then(|s| s.as_object()).map(|s| s.iter().map(|(n, v)| (n.clone(), json_entry(v))).collect()).unwrap_or_default())
        }
        Format::Toml => {
            let doc = parse_toml(path, &text)?;
            Ok(doc.get("mcp_servers").and_then(|s| s.as_table_like()).map(|s| s.iter().map(|(n, v)| (n.to_string(), toml_entry_of(v))).collect()).unwrap_or_default())
        }
    }
}

/// Make `change` to the file at `path`. A missing file is made only when
/// there is an entry to add; a file the change leaves as it was is not
/// written again.
pub fn apply(path: &Path, format: Format, change: &Change) -> Result<Changed, String> {
    let text = read(path)?;
    if text.is_none() && change.add.is_none() {
        return Ok(Changed::default());
    }
    let (new_text, dropped) = match format {
        Format::Json => change_json(path, text.as_deref(), change)?,
        Format::Toml => change_toml(path, text.as_deref(), change)?,
    };
    // Nothing changed (the same entry added again): the file, and the backup
    // of what it was before Pimble's last real change, stay as they are.
    if (dropped.is_empty() && change.add.is_none()) || text.as_deref() == Some(new_text.as_str()) {
        return Ok(Changed { dropped, written: false });
    }
    // Agent keys sit in these files: the new file and the backup are made
    // with the old file's permissions (a 0600 file stays 0600), and a new
    // file is the person's alone.
    let permissions = std::fs::metadata(path).ok().map(|m| m.permissions());
    if let Some(old) = &text {
        write_new(&backup_path(path), old, permissions.as_ref()).map_err(|e| format!("Could not keep a backup of {}: {e}", path.display()))?;
    }
    write_replacing(path, &new_text, permissions.as_ref())?;
    Ok(Changed { dropped, written: true })
}

fn change_json(path: &Path, text: Option<&str>, change: &Change) -> Result<(String, Vec<(String, Entry)>), String> {
    let mut config = match text {
        Some(text) if !text.trim().is_empty() => parse_json(path, text)?,
        _ => serde_json::json!({}),
    };
    let Some(object) = config.as_object_mut() else {
        return Err(format!("{} is not a settings object, so it was left alone", path.display()));
    };
    let servers = object.entry("mcpServers").or_insert_with(|| serde_json::json!({}));
    let Some(servers) = servers.as_object_mut() else {
        return Err(format!("{}'s mcpServers is not a list of servers, so it was left alone", path.display()));
    };
    let doomed: Vec<(String, Entry)> = servers.iter().map(|(n, v)| (n.clone(), json_entry(v))).filter(|(n, e)| (change.drop)(n, e)).collect();
    for (name, _) in &doomed {
        servers.remove(name);
    }
    if let Some(entry) = &change.add {
        servers.insert(entry.name.to_string(), entry_json(entry));
    }
    let text = serde_json::to_string_pretty(&config).map_err(|e| e.to_string())?;
    Ok((text, doomed))
}

fn change_toml(path: &Path, text: Option<&str>, change: &Change) -> Result<(String, Vec<(String, Entry)>), String> {
    let mut doc = match text {
        Some(text) => parse_toml(path, text)?,
        None => toml_edit::Document::new(),
    };
    let Some(servers) = toml_servers(&mut doc) else {
        return Err(format!("{}'s mcp_servers is not a table, so it was left alone", path.display()));
    };
    let doomed: Vec<(String, Entry)> = servers.iter().map(|(n, v)| (n.to_string(), toml_entry_of(v))).filter(|(n, e)| (change.drop)(n, e)).collect();
    for (name, _) in &doomed {
        servers.remove(name);
    }
    if let Some(entry) = &change.add {
        servers.insert(entry.name, toml_entry(entry));
    }
    Ok((doc.to_string(), doomed))
}

fn json_entry(value: &serde_json::Value) -> Entry {
    let env_key = value.get("env").and_then(|e| e.get(KEY_VAR)).and_then(|k| k.as_str()).map(str::to_string);
    let header_key = value.get("headers").and_then(|h| h.get("Authorization")).and_then(|a| a.as_str()).and_then(key_of_bearer);
    Entry {
        command: value.get("command").and_then(|c| c.as_str()).map(str::to_string),
        url: value.get("url").and_then(|u| u.as_str()).map(str::to_string),
        key: env_key.or(header_key),
    }
}

fn toml_entry_of(item: &toml_edit::Item) -> Entry {
    let env_key = item.get("env").and_then(|e| e.get(KEY_VAR)).and_then(|k| k.as_str()).map(str::to_string);
    let header_key = item.get("http_headers").and_then(|h| h.get("Authorization")).and_then(|a| a.as_str()).and_then(key_of_bearer);
    Entry {
        command: item.get("command").and_then(|c| c.as_str()).map(str::to_string),
        url: item.get("url").and_then(|u| u.as_str()).map(str::to_string),
        key: env_key.or(header_key),
    }
}

/// `[mcp_servers]`, made when missing; `None` when it is something else.
fn toml_servers(doc: &mut toml_edit::Document) -> Option<&mut toml_edit::Table> {
    let servers = doc.entry("mcp_servers").or_insert(toml_edit::table()).as_table_mut()?;
    servers.set_implicit(true);
    Some(servers)
}

/// `[mcp_servers.<name>]`: the command with the key in its `env`, or the URL
/// with the key in `http_headers` (Codex's names, checked 2026-12-07).
fn toml_entry(entry: &NewEntry) -> toml_edit::Item {
    let mut table = toml_edit::Table::new();
    match entry.via {
        Via::Bridge(command) => {
            table.insert("command", toml_edit::value(command));
            let mut env = toml_edit::Table::new();
            env.insert(KEY_VAR, toml_edit::value(entry.key));
            table.insert("env", toml_edit::Item::Table(env));
        }
        Via::Http(url) => {
            table.insert("url", toml_edit::value(url));
            let mut headers = toml_edit::Table::new();
            headers.insert("Authorization", toml_edit::value(bearer(entry.key)));
            table.insert("http_headers", toml_edit::Item::Table(headers));
        }
    }
    toml_edit::Item::Table(table)
}

fn read(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("Could not read {}: {e}", path.display())),
    }
}

fn parse_json(path: &Path, text: &str) -> Result<serde_json::Value, String> {
    if text.trim().is_empty() {
        return Ok(serde_json::json!({}));
    }
    serde_json::from_str(text).map_err(|_| format!("{} is not JSON Pimble can read, so it was left alone", path.display()))
}

fn parse_toml(path: &Path, text: &str) -> Result<toml_edit::Document, String> {
    text.parse().map_err(|_| format!("{} is not TOML Pimble can read, so it was left alone", path.display()))
}

/// Write `text` to `path`, replacing it, the file made with `permissions`
/// from the start (on Unix; 0600 when there are none to keep), so the key
/// is never readable by others even for a moment.
fn write_new(path: &Path, text: &str, permissions: Option<&std::fs::Permissions>) -> std::io::Result<()> {
    use std::io::Write;
    let _ = std::fs::remove_file(path);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        options.mode(permissions.map(|p| p.mode() & 0o777).unwrap_or(0o600));
    }
    let mut file = options.open(path)?;
    file.write_all(text.as_bytes())?;
    // The mode given at creation is narrowed by the umask; set it exactly.
    if let Some(p) = permissions {
        std::fs::set_permissions(path, p.clone())?;
    }
    Ok(())
}

fn write_replacing(path: &Path, text: &str, permissions: Option<&std::fs::Permissions>) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("Could not make {}: {e}", dir.display()))?;
    }
    let tmp = path.with_extension("pimble-tmp");
    write_new(&tmp, text, permissions).map_err(|e| format!("Could not write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("Could not write {}: {e}", path.display()))
}

/// Make `to` a copy of the JSON settings file `from`, with its permissions,
/// written whole or not at all. A `from` that is not a JSON settings object
/// is not copied: the sentence says why.
pub fn copy_settings(from: &Path, to: &Path) -> Result<(), String> {
    let Some(text) = read(from)? else { return Err(format!("{} is gone", from.display())) };
    if !parse_json(from, &text)?.is_object() {
        return Err(format!("{} is not a settings object, so it was left alone", from.display()));
    }
    let permissions = std::fs::metadata(from).ok().map(|m| m.permissions());
    write_replacing(to, &text, permissions.as_ref())
}

/// Where the file at `path` is kept as it was before Pimble's last change.
pub fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".pimble-backup");
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new<'a>(name: &'a str, key: &'a str, typed: bool) -> NewEntry<'a> {
        NewEntry { name, via: Via::Bridge("/opt/pimble-mcp"), key, typed }
    }

    fn by_name(name: &str) -> impl Fn(&str, &Entry) -> bool + '_ {
        move |n, _| n == name
    }

    #[test]
    fn an_entry_joins_an_apps_config_and_leaves_the_rest_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("claude_desktop_config.json");
        std::fs::write(&path, r#"{ "theme": "dark", "mcpServers": { "other": { "command": "x" } } }"#).unwrap();
        let drop = by_name("pimble-claude");
        apply(&path, Format::Json, &Change { drop: &drop, add: Some(new("pimble-claude", "pmbl_agent_k", false)) }).unwrap();
        let config: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(config["theme"], "dark");
        assert_eq!(config["mcpServers"]["other"]["command"], "x");
        assert_eq!(config["mcpServers"]["pimble-claude"]["command"], "/opt/pimble-mcp");
        assert_eq!(config["mcpServers"]["pimble-claude"]["env"]["PIMBLE_AGENT_KEY"], "pmbl_agent_k");
        assert!(config["mcpServers"]["pimble-claude"].get("type").is_none());
        let backup = std::fs::read_to_string(backup_path(&path)).unwrap();
        assert!(backup.contains("\"theme\""), "the old file is kept");
    }

    #[test]
    fn a_missing_config_is_made_and_a_broken_one_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("mcp.json");
        let drop = by_name("pimble-x");
        apply(&path, Format::Json, &Change { drop: &drop, add: Some(new("pimble-x", "k", true)) }).unwrap();
        let config: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(config["mcpServers"]["pimble-x"]["type"], "stdio");

        let broken = dir.path().join("broken.json");
        std::fs::write(&broken, "{ not json").unwrap();
        assert!(apply(&broken, Format::Json, &Change { drop: &drop, add: Some(new("pimble-x", "k", false)) }).is_err());
        assert_eq!(std::fs::read_to_string(&broken).unwrap(), "{ not json", "untouched");
    }

    #[test]
    fn taking_out_without_adding_makes_no_file_and_writes_only_a_change() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("none.json");
        let all = |_: &str, _: &Entry| true;
        let changed = apply(&missing, Format::Json, &Change { drop: &all, add: None }).unwrap();
        assert!(!changed.written && !missing.exists());

        let path = dir.path().join("c.json");
        std::fs::write(&path, r#"{"mcpServers":{"other":{"command":"x"}}}"#).unwrap();
        let none = |_: &str, _: &Entry| false;
        let changed = apply(&path, Format::Json, &Change { drop: &none, add: None }).unwrap();
        assert!(!changed.written && !backup_path(&path).exists(), "nothing to change, nothing written");
    }

    #[test]
    fn adding_the_same_entry_again_keeps_the_file_and_its_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.json");
        std::fs::write(&path, r#"{"mine":1}"#).unwrap();
        let drop = by_name("pimble-x");
        let change = Change { drop: &drop, add: Some(new("pimble-x", "k", false)) };
        assert!(apply(&path, Format::Json, &change).unwrap().written);
        let again = apply(&path, Format::Json, &change).unwrap();
        assert!(!again.written, "nothing changed");
        assert_eq!(std::fs::read_to_string(backup_path(&path)).unwrap(), r#"{"mine":1}"#, "the backup still holds the person's own file");
    }

    #[cfg(unix)]
    #[test]
    fn a_private_file_stays_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".claude.json");
        std::fs::write(&path, "{}").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let drop = by_name("pimble-x");
        apply(&path, Format::Json, &Change { drop: &drop, add: Some(new("pimble-x", "k", false)) }).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(backup_path(&path)).unwrap().permissions().mode() & 0o777, 0o600);

        let fresh = dir.path().join("new").join("mcp.json");
        apply(&fresh, Format::Json, &Change { drop: &drop, add: Some(new("pimble-x", "k", false)) }).unwrap();
        assert_eq!(std::fs::metadata(&fresh).unwrap().permissions().mode() & 0o777, 0o600, "a new file holding a key is private");
    }

    #[test]
    fn a_codex_config_keeps_its_comments_and_other_servers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "# my settings\nmodel = \"gpt\"\n\n[mcp_servers.other]\ncommand = \"x\" # keep me\n").unwrap();
        let drop = by_name("pimble-chatgpt");
        apply(&path, Format::Toml, &Change { drop: &drop, add: Some(new("pimble-chatgpt", "pmbl_agent_k", false)) }).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# my settings") && text.contains("# keep me"), "comments kept:\n{text}");
        let doc: toml_edit::Document = text.parse().unwrap();
        assert_eq!(doc["model"].as_str(), Some("gpt"));
        assert_eq!(doc["mcp_servers"]["other"]["command"].as_str(), Some("x"));
        assert_eq!(doc["mcp_servers"]["pimble-chatgpt"]["command"].as_str(), Some("/opt/pimble-mcp"));
        assert_eq!(doc["mcp_servers"]["pimble-chatgpt"]["env"]["PIMBLE_AGENT_KEY"].as_str(), Some("pmbl_agent_k"));
        assert!(std::fs::read_to_string(backup_path(&path)).unwrap().contains("# my settings"));
        let entries = read_entries(&path, Format::Toml).unwrap();
        assert!(entries.iter().any(|(n, e)| n == "pimble-chatgpt" && e.runs_pimble() && e.key.as_deref() == Some("pmbl_agent_k")));

        let gone = apply(&path, Format::Toml, &Change { drop: &drop, add: None }).unwrap();
        assert_eq!(gone.dropped.len(), 1);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("pimble-chatgpt") && text.contains("# keep me"), "taken out, the rest kept:\n{text}");

        let broken = dir.path().join("broken.toml");
        std::fs::write(&broken, "[[[ not toml").unwrap();
        assert!(apply(&broken, Format::Toml, &Change { drop: &drop, add: Some(new("pimble-x", "k", false)) }).is_err());
        assert_eq!(std::fs::read_to_string(&broken).unwrap(), "[[[ not toml");
    }

    #[test]
    fn pimbles_own_server_is_recognised_wherever_it_is_installed() {
        let e = |c: &str| Entry { command: Some(c.into()), ..Entry::default() };
        assert!(e("/home/j/.local/share/pimble/pimble-mcp").runs_pimble());
        assert!(e(r"C:\Program Files\Pimble\pimble-mcp.exe").runs_pimble());
        assert!(e("pimble-mcp").runs_pimble());
        assert!(!e("/usr/bin/pimble-mcp-proxy").runs_pimble());
        assert!(!e("npx").runs_pimble());
        assert!(!Entry::default().runs_pimble());

        let u = |url: &str| Entry { url: Some(url.into()), ..Entry::default() };
        assert!(u("http://127.0.0.1:7462/mcp").runs_pimble());
        assert!(u("http://localhost:7473/mcp/").runs_pimble());
        assert!(u("http://[::1]:7462/mcp").runs_pimble());
        assert!(!u("https://127.0.0.1:7462/mcp").runs_pimble(), "Pimble's /mcp is plain http on loopback");
        assert!(!u("http://example.com/mcp").runs_pimble());
        assert!(!u("http://127.0.0.1.evil.example/mcp").runs_pimble());
        assert!(!u("http://127.0.0.1:7462/other").runs_pimble());
    }

    #[test]
    fn an_http_entry_is_written_and_read_back_in_each_format() {
        let dir = tempfile::tempdir().unwrap();
        let entry = |typed| NewEntry { name: "pimble-claude", via: Via::Http("http://127.0.0.1:7462/mcp"), key: "pmbl_agent_k", typed };
        let drop = by_name("pimble-claude");

        // Claude Code's `~/.claude.json`: typed.
        let json = dir.path().join(".claude.json");
        apply(&json, Format::Json, &Change { drop: &drop, add: Some(entry(true)) }).unwrap();
        let config: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&json).unwrap()).unwrap();
        let written = &config["mcpServers"]["pimble-claude"];
        assert_eq!(written["type"], "http");
        assert_eq!(written["url"], "http://127.0.0.1:7462/mcp");
        assert_eq!(written["headers"]["Authorization"], "Bearer pmbl_agent_k");
        assert!(written.get("command").is_none() && written.get("env").is_none());

        // Codex's `config.toml`.
        let toml = dir.path().join("config.toml");
        apply(&toml, Format::Toml, &Change { drop: &drop, add: Some(entry(false)) }).unwrap();
        let text = std::fs::read_to_string(&toml).unwrap();
        assert!(text.contains("url = \"http://127.0.0.1:7462/mcp\""), "{text}");
        assert!(text.contains("Authorization = \"Bearer pmbl_agent_k\""), "{text}");

        for (path, format) in [(&json, Format::Json), (&toml, Format::Toml)] {
            let read = read_entries(path, format).unwrap();
            let (_, e) = read.iter().find(|(n, _)| n == "pimble-claude").expect("the entry reads back");
            assert!(e.runs_pimble(), "{path:?}");
            assert_eq!(e.key.as_deref(), Some("pmbl_agent_k"), "the key is found in the header");
        }

        // Adding the bridge in its place takes the URL out.
        apply(&json, Format::Json, &Change { drop: &drop, add: Some(new("pimble-claude", "pmbl_agent_k", true)) }).unwrap();
        let config: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&json).unwrap()).unwrap();
        assert!(config["mcpServers"]["pimble-claude"].get("url").is_none());
        assert_eq!(config["mcpServers"]["pimble-claude"]["type"], "stdio");
    }

    #[test]
    fn entry_names_are_tidy() {
        assert_eq!(entry_name("Claude"), "pimble-claude");
        assert_eq!(entry_name("Claude Desktop"), "pimble-claude-desktop");
        assert_eq!(entry_name("  Work GPT!! "), "pimble-work-gpt");
        assert_eq!(entry_name("✨"), "pimble");
    }
}
