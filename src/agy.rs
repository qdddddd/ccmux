//! Discover agy (Antigravity CLI) conversations from its summaries database.
//!
//! agy keeps one row per conversation in `conversation_summaries.db`, a
//! WAL-mode SQLite file that it opens only while writing. ccmux reads it
//! through the `sqlite3` CLI. A `-readonly` connection cannot open a WAL
//! database whose `-wal` and `-shm` files are absent, so the read uses a
//! `mode=rw` connection, which never creates the file, with `PRAGMA
//! query_only`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::SystemTime;

use chrono::DateTime;
use serde::Deserialize;
use serde_json::Value;

use crate::model::{self, Kind, Provider, Session, Status};

const SUMMARIES_DB: &str = "conversation_summaries.db";

/// Empty conversations (no steps) have nothing to resume, and subagent
/// conversations belong to the parent that spawned them.
const QUERY: &str = "select conversation_id, title, preview, workspace_uris, status, \
    last_modified_time, last_user_input_time from conversation_summaries \
    where step_count > 0 and coalesce(parent_conversation_id, '') = ''";

/// `(modified, len)` of the database and its `-wal` file, `None` when absent.
type Stamp = [Option<(SystemTime, u64)>; 2];

pub struct Catalog {
    dir: PathBuf,
    stamp: Option<Stamp>,
    rows: Vec<Session>,
}

impl Catalog {
    pub fn from_env() -> Option<Self> {
        Some(Self::new(data_dir()?))
    }

    pub(crate) fn new(dir: PathBuf) -> Self {
        Self { dir, stamp: None, rows: Vec::new() }
    }

    /// Re-read only when the database or its WAL changed since the last read,
    /// or on an `explicit` refresh. The stamp is taken before the read, so a
    /// write during it triggers another read on the next poll.
    pub fn poll(&mut self, explicit: bool) -> io::Result<Vec<Session>> {
        let db = self.dir.join(SUMMARIES_DB);
        let stamp = [file_stamp(&db)?, file_stamp(&self.dir.join(format!("{SUMMARIES_DB}-wal")))?];
        if explicit || self.stamp != Some(stamp) {
            self.rows = if stamp[0].is_none() { Vec::new() } else { query(&db)? };
            self.stamp = Some(stamp);
        }
        Ok(self.saved_rows())
    }

    /// A summary row can outlive its conversation file: `agy conversations
    /// clean` has left one behind while other agy processes were running.
    /// agy neither lists nor deletes such a row, so the file decides, checked
    /// on every poll, cached rows included.
    fn saved_rows(&self) -> Vec<Session> {
        let conversations = self.dir.join("conversations");
        self.rows.iter()
            .filter(|row| conversations.join(format!("{}.db", row.session_id)).is_file())
            .cloned().collect()
    }
}

/// agy's default application data directory.
fn data_dir() -> Option<PathBuf> {
    std::env::home_dir().map(|home| home.join(".gemini/antigravity-cli"))
}

fn file_stamp(path: &Path) -> io::Result<Option<(SystemTime, u64)>> {
    match fs::metadata(path) {
        Ok(metadata) => Ok(Some((metadata.modified()?, metadata.len()))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Runs on the UI thread. The query itself takes milliseconds; the busy
/// timeout bounds a wait on agy's write lock.
// shortcut: no wall-clock bound on sqlite3 itself; move the read to a worker
// thread if a stalled sqlite3 ever freezes the sidebar.
fn query(db: &Path) -> io::Result<Vec<Session>> {
    let out = Command::new("sqlite3")
        // `-init /dev/null` skips the operator's `~/.sqliterc`.
        .args(["-batch", "-bail", "-init", "/dev/null", "-json"])
        .args(["-cmd", ".timeout 500", "-cmd", "PRAGMA query_only=1"])
        .arg(db_uri(db)?)
        .arg(QUERY)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => io::Error::new(error.kind(), "sqlite3 not found on PATH"),
            _ => error,
        })?;
    if !out.status.success() {
        return Err(io::Error::other(command_error("sqlite3", &out)));
    }
    parse_rows(&out.stdout)
}

/// `mode=rw` fails on a missing file where a plain path would create it.
fn db_uri(db: &Path) -> io::Result<String> {
    let path = db.to_str().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "agy data dir is not UTF-8"))?;
    let mut uri = String::from("file:");
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri.push_str("?mode=rw");
    Ok(uri)
}

fn command_error(program: &str, out: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    stderr.lines().chain(stdout.lines()).map(str::trim).find(|line| !line.is_empty())
        .map(|line| model::truncate_end(&model::clean_display_text(line), 120))
        .unwrap_or_else(|| format!("{program} {}", out.status))
}

#[derive(Deserialize)]
struct Row {
    conversation_id: String,
    title: Option<String>,
    preview: Option<String>,
    workspace_uris: Option<String>,
    status: Option<String>,
    last_modified_time: Option<String>,
    last_user_input_time: Option<String>,
}

/// `sqlite3 -json` prints nothing at all for an empty result. SQLite columns
/// are dynamically typed, so a row with an unexpected value is skipped
/// rather than failing the whole read.
fn parse_rows(stdout: &[u8]) -> io::Result<Vec<Session>> {
    if stdout.iter().all(u8::is_ascii_whitespace) {
        return Ok(Vec::new());
    }
    let rows: Vec<Value> = serde_json::from_slice(stdout)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, format!("bad sqlite3 json: {error}")))?;
    Ok(rows.into_iter().filter_map(|row| serde_json::from_value(row).ok()).filter_map(session).collect())
}

fn session(row: Row) -> Option<Session> {
    if !valid_conversation_id(&row.conversation_id) {
        return None;
    }
    // `last_modified_time` moves only when a turn ends; a running turn's
    // latest activity is the prompt that started it.
    let started_at = [&row.last_modified_time, &row.last_user_input_time].into_iter()
        .filter_map(|time| time.as_deref().and_then(epoch_ms))
        .max().unwrap_or(0).max(0);
    let name = [&row.title, &row.preview].into_iter()
        .find_map(|text| text.as_deref().and_then(display_name))
        .unwrap_or_else(|| "agy conversation".into());
    Some(Session {
        provider: Provider::Agy,
        codex: None,
        id: Some(row.conversation_id[..8].to_owned()),
        cwd: row.workspace_uris.as_deref().and_then(first_workspace).unwrap_or_default(),
        session_id: row.conversation_id,
        pid: None,
        kind: Kind::Interactive,
        started_at,
        name,
        status: run_status(row.status.as_deref().unwrap_or_default()),
        state: None,
    })
}

/// An unset status is a conversation with no run in progress.
fn run_status(raw: &str) -> Status {
    match raw.strip_prefix("CASCADE_RUN_STATUS_").unwrap_or(raw) {
        "RUNNING" | "BUSY" | "CANCELING" => Status::Busy,
        "IDLE" | "UNSPECIFIED" | "" => Status::Idle,
        other => Status::Unknown(other.to_ascii_lowercase()),
    }
}

/// agy writes `2026-11-30 06:38:55.948304+00:00`; an empty conversation
/// carries year 1.
fn epoch_ms(raw: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(raw).ok().map(|time| time.timestamp_millis())
}

/// The first `file://` workspace URI as an absolute path.
fn first_workspace(raw: &str) -> Option<String> {
    let uris: Vec<Value> = serde_json::from_str(raw).ok()?;
    uris.iter().find_map(|uri| {
        let path = percent_decode(uri.as_str()?.strip_prefix("file://")?)?;
        (path.starts_with('/') && !path.chars().any(char::is_control)).then_some(path)
    })
}

fn percent_decode(raw: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(raw.len());
    let mut rest = raw.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        if byte == b'%' {
            let hex = tail.get(..2).filter(|hex| hex.iter().all(u8::is_ascii_hexdigit))?;
            bytes.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
            rest = &tail[2..];
        } else {
            bytes.push(byte);
            rest = tail;
        }
    }
    String::from_utf8(bytes).ok()
}

fn display_name(raw: &str) -> Option<String> {
    let text = model::clean_display_text(raw);
    let text = text.trim();
    (!text.is_empty()).then(|| model::truncate_end(text, 120))
}

pub fn valid_conversation_id(id: &str) -> bool {
    model::valid_codex_id(id)
}

/// A random UUID-shaped id for a pane whose conversation agy has not created
/// yet. The pane runs a fresh `agy` while its map entry carries this id, and
/// the status-line link replaces it once agy reports the real conversation.
pub fn placeholder_id() -> io::Result<String> {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(io::Error::other)?;
    let hex: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]))
}

pub fn agy_bin() -> String {
    std::env::var("CCMUX_AGY_BIN").ok()
        .filter(|bin| !bin.trim().is_empty()).unwrap_or_else(|| "agy".into())
}

/// A `statusLine` in the operator's settings would be replaced by the one
/// ccmux passes through `--settings`, so ccmux adds its link only when the
/// operator has none.
pub fn status_line_free() -> bool {
    let Some(dir) = data_dir() else { return false; };
    match fs::read(dir.join("settings.json")) {
        Ok(bytes) => serde_json::from_slice::<Value>(&bytes)
            .is_ok_and(|settings| settings.get("statusLine").is_none_or(Value::is_null)),
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    }
}

/// `agy conversations clean` deletes the conversation with its subagents. It
/// skips one that another agy process holds open and still exits 0, so only
/// a `Deleted N` line with N > 0 counts as success.
pub fn delete(id: &str) -> io::Result<()> {
    if !valid_conversation_id(id) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid agy conversation id"));
    }
    // A fixture id could name a real conversation.
    if cfg!(test) {
        return Err(io::Error::other("agy delete does not run under test"));
    }
    let bin = agy_bin();
    let out = Command::new(&bin)
        .args(["conversations", "clean", "--yes", id])
        .stdin(Stdio::null())
        .output()
        .map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => io::Error::new(error.kind(), format!("{bin} not found on PATH")),
            _ => error,
        })?;
    // A forced-colour environment can make agy colour its output.
    let stdout = crate::agents::strip_ansi(&String::from_utf8_lossy(&out.stdout));
    let stderr = crate::agents::strip_ansi(&String::from_utf8_lossy(&out.stderr));
    if out.status.success() && stdout.lines().any(deleted_some) {
        return Ok(());
    }
    if stdout.contains("currently open in another process") || stderr.contains("currently open in another process") {
        return Err(io::Error::other("the conversation is open in another agy process"));
    }
    Err(io::Error::other(command_error(&bin, &out)))
}

fn deleted_some(line: &str) -> bool {
    line.trim().strip_prefix("Deleted ")
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|count| count.parse::<u64>().ok())
        .is_some_and(|count| count > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_map_title_workspace_activity_and_turn_status() {
        let json = br#"[
            {"conversation_id":"a1a1a1a1-0000-4000-8000-000000000001","title":"","preview":"Run \u001b[31msleep",
             "workspace_uris":"[\"file:///Users/q/my%20dir\",\"file:///other\"]","status":"CASCADE_RUN_STATUS_RUNNING",
             "last_modified_time":"2026-11-30 05:57:09.428589+00:00","last_user_input_time":"2026-11-30 05:58:00+00:00"},
            {"conversation_id":"not-a-uuid","title":"x","preview":"","workspace_uris":"[]","status":"CASCADE_RUN_STATUS_IDLE",
             "last_modified_time":"","last_user_input_time":""},
            {"conversation_id":"b2b2b2b2-0000-4000-8000-000000000002","title":"docs/research","preview":"p",
             "workspace_uris":"[\"https://example\"]","status":"CASCADE_RUN_STATUS_IDLE",
             "last_modified_time":"0001-01-01 00:00:00+00:00","last_user_input_time":null}
        ]"#;
        let rows = parse_rows(json).unwrap();
        assert_eq!(rows.len(), 2);
        let running = &rows[0];
        assert_eq!(running.provider, Provider::Agy);
        assert_eq!(running.id.as_deref(), Some("a1a1a1a1"));
        assert_eq!(running.name, "Run sleep");
        assert_eq!(running.cwd, "/Users/q/my dir");
        assert_eq!(running.status, Status::Busy);
        assert_eq!(running.started_at, epoch_ms("2026-11-30 05:58:00+00:00").unwrap());
        let idle = &rows[1];
        assert_eq!((idle.name.as_str(), idle.cwd.as_str(), idle.status.clone(), idle.started_at),
            ("docs/research", "", Status::Idle, 0));
        assert!(parse_rows(b"\n").unwrap().is_empty());
    }

    #[test]
    fn a_malformed_row_is_skipped_and_odd_values_stay_contained() {
        let json = br#"[
            {"conversation_id":null},
            {"conversation_id":"a1a1a1a1-0000-4000-8000-000000000001","title":7},
            {"conversation_id":"b2b2b2b2-0000-4000-8000-000000000002","status":"CASCADE_RUN_STATUS_UNSPECIFIED",
             "workspace_uris":"[\"vscode-remote://x\",\"file:///srv/a%2Bb\"]"}
        ]"#;
        let rows = parse_rows(json).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].cwd.as_str(), rows[0].status.clone()), ("/srv/a+b", Status::Idle));
        assert_eq!(percent_decode("%+a"), None);
        assert_eq!(epoch_ms("2026-11-30T06:38:55Z"), epoch_ms("2026-11-30 06:38:55.000+00:00"));
        assert!(epoch_ms("2026-11-30 06:38:55.948304+00:00").is_some());
        assert_eq!(db_uri(Path::new("/h/my dir?/x.db")).unwrap(), "file:/h/my%20dir%3F/x.db?mode=rw");
    }

    #[test]
    fn only_a_nonzero_deleted_count_is_success() {
        assert!(deleted_some("Deleted 1 conversation(s), reclaimed 544.0 KB."));
        assert!(!deleted_some("Deleted 0 conversation(s)"));
        assert!(!deleted_some("Deleted 0"));
        assert!(!deleted_some("No conversations matched."));
    }

    #[test]
    fn rows_without_a_conversation_file_are_not_listed() {
        let dir = std::env::temp_dir().join(format!("ccmux-agy-test-{}", std::process::id()));
        fs::create_dir_all(dir.join("conversations")).unwrap();
        let saved = "a1a1a1a1-0000-4000-8000-000000000001";
        fs::write(dir.join(format!("conversations/{saved}.db")), b"").unwrap();
        let mut catalog = Catalog::new(dir.clone());
        let json = format!(r#"[{{"conversation_id":"{saved}"}},{{"conversation_id":"c3c3c3c3-0000-4000-8000-000000000003"}}]"#);
        catalog.rows = parse_rows(json.as_bytes()).unwrap();
        let listed: Vec<_> = catalog.saved_rows().into_iter().map(|row| row.session_id).collect();
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(listed, [saved]);
    }
}
