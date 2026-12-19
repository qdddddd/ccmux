//! Pure data + parsing + grouping + formatting for `claude agents --json`.
//!
//! SPEC §3.1. No IO, no process spawning, no tmux, no ratatui. Everything here
//! is unit-testable without a terminal or a `claude` binary.

use serde::Deserialize;

// ── Enums ───────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    #[default]
    Claude,
    Codex,
    Pi,
    Agy,
}

impl Provider {
    pub fn is_claude(&self) -> bool {
        *self == Provider::Claude
    }
}

/// Runtime metadata stays separate from Claude's pid-presence contract.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CodexStatus {
    NotLoaded,
    Idle,
    SystemError,
    Active { flags: Vec<String> },
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CodexMeta {
    pub updated_at: i64,
    pub runtime: CodexStatus,
}

/// Validate the full address, without inferring its provider or UUID version.
pub fn valid_codex_id(id: &str) -> bool {
    id.len() == 36 && id.bytes().enumerate().all(|(i, b)| {
        if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() }
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Background,
    Interactive,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Status {
    Busy,
    Idle,
    /// The session has stopped and is waiting for the OPERATOR — a permission
    /// prompt or a question, named by the row's `waitingFor` key.
    ///
    /// NOT interchangeable with `State::Blocked`, and it is a mistake to treat
    /// the two as one fact wearing two hats. They are independent axes: of the
    /// two blocked sessions in the live fleet on 2026-08-31, one reported
    /// `status: "waiting"` and the other `status: "idle"` with no `waitingFor`
    /// at all. So `Blocked` cannot be inferred from this, which is why
    /// `Session::group` checks `State::Blocked` on its own — and this is
    /// modelled separately anyway, because if a future CLI drops the `state`
    /// value but keeps the `status` word, this alone still carries the row to
    /// the top of the list.
    Waiting,
    /// Forward-compatibility: CLI versions churn; unknown strings are preserved.
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum State {
    Working,
    /// Finished on its own.
    Done,
    /// Halted by `claude stop`. NOT a failure and NOT unknown: the conversation
    /// is kept and `claude attach <id>` resumes it (verified). Modelled
    /// explicitly because otherwise it lands in `Unknown` and renders as a
    /// purple `?` under Idle — reading as broken when it is merely parked.
    Stopped,
    /// Not loaded in this Codex server; no assertion about the last turn.
    Unloaded,
    /// Running, but stopped at a permission prompt or a question and WAITING ON
    /// THE OPERATOR.
    ///
    /// It is THE signal — do not look to `status` to confirm it. A blocked row
    /// often carries `Status::Waiting`, whose `waitingFor` key names what is
    /// wanted (observed: `"permission prompt"`, `"input needed"`), but it need
    /// not: on 2026-08-31 one of the two live blocked sessions reported
    /// `status: "idle"` with no `waitingFor` at all. A rule that demanded both
    /// would have surfaced exactly half of them.
    ///
    /// This is the SECOND time this exact failure has shipped — `Stopped` was
    /// the first, and the warning on it did not stop it happening again. Left
    /// in `Unknown` this landed in `Group::Idle` behind a purple `?`, which
    /// files the one row that cannot make progress without a human under the
    /// heading that means "nothing to do here". It is modelled explicitly, it
    /// gets `Group::Blocked` ABOVE Working, and `App::note_drift` now says so
    /// out loud the next time the CLI invents a value this build lacks.
    Blocked,
    Unknown(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    /// Claude's FIRST group, above Working: it cannot advance until the
    /// operator answers. `build_rows` walks `all()` in this order and
    /// `Ord` is derived from it.
    Blocked = 0,
    Working = 1,
    Idle = 2,
    Completed = 3,
    Pi = 4,
    /// All Codex states stay together.
    Codex = 5,
    Agy = 6,
}

impl Group {
    pub fn title(self) -> &'static str {
        match self {
            Group::Blocked => "Blocked",
            Group::Working => "Working",
            Group::Idle => "Idle",
            Group::Completed => "Completed",
            Group::Pi => "Pi",
            Group::Codex => "Codex",
            Group::Agy => "agy",
        }
    }

    pub fn all() -> [Group; 7] {
        [Group::Blocked, Group::Working, Group::Idle, Group::Completed, Group::Pi, Group::Codex, Group::Agy]
    }

    /// SPEC §3.1 surface. `App::cycle_group` walks `rows`' header positions
    /// instead, because only that skips groups the current filter emptied.
    #[allow(dead_code)]
    pub fn next(self) -> Group {
        match self {
            Group::Blocked => Group::Working,
            Group::Working => Group::Idle,
            Group::Idle => Group::Completed,
            Group::Completed => Group::Pi,
            Group::Pi => Group::Codex,
            Group::Codex => Group::Agy,
            Group::Agy => Group::Blocked,
        }
    }

    /// See `next`.
    #[allow(dead_code)]
    pub fn prev(self) -> Group {
        match self {
            Group::Blocked => Group::Agy,
            Group::Agy => Group::Codex,
            Group::Codex => Group::Pi,
            Group::Pi => Group::Completed,
            Group::Completed => Group::Idle,
            Group::Idle => Group::Working,
            Group::Working => Group::Blocked,
        }
    }
}

// ── Session ─────────────────────────────────────────────────────────────────

/// One provider's session. Claude fields mirror `claude agents --json`.
/// Identity is the full `session_id`; every lookup also checks `provider`.
/// `Hash` is derived so `App` can fingerprint a whole poll in one pass and
/// tell an unchanged fleet from a changed one; every field here is payload the
/// CLI reported, so hashing all of them is exactly the question "did the
/// listing change". Nothing derived here is used for identity — that is
/// `session_id` alone.
#[derive(Debug, Clone, Hash)]
pub struct Session {
    pub provider: Provider,
    pub codex: Option<CodexMeta>,
    /// 8-hex short id. `None` for `kind == Interactive`.
    pub id: Option<String>,
    /// Stable provider address. Pi uses the absolute session file path.
    pub session_id: String,
    /// The worker's pid, **read for its PRESENCE and never for its value**.
    ///
    /// PROBE-FINDINGS §1 has said since the first probe: "UNSTABLE — changes
    /// across attach/detach. NEVER key on this." That warning is about
    /// IDENTITY, and it still stands without qualification — nothing may
    /// remember a pid, compare two pids, match a row to a process by pid, or
    /// carry one across a poll. `session_id` is the only key there is.
    ///
    /// `is_some()` asks a DIFFERENT question, and it is the one question this
    /// field exists to answer: **is a worker running for this session right
    /// now?** Measured on the live fleet 2026-09-09 — of 16 listed sessions 7
    /// carried a `pid` and 9 carried `null`, and that 7 matched the daemon's
    /// worker count exactly. So `pid` present ⟺ a live worker, and the value
    /// is never looked at.
    ///
    /// `RR` needs exactly that and nothing weaker (SPEC §8.11, *the paneless
    /// agents*). A `pid: null` row is DORMANT — not running an old `claude`,
    /// not running at all — and "restarting" it would SPAWN a worker the
    /// operator never asked for. `restart::headless_targets` therefore refuses
    /// every row without a pid, and that refusal is the whole guard against a
    /// keypress that resurrects nine finished sessions.
    ///
    /// It is in the `Hash`, like every other field: a session that gained or
    /// lost its worker is a listing that changed, which is exactly what the
    /// fingerprint asks. A pid that changes without anything else changing is
    /// a worker that was replaced — also a change, and also worth a redraw.
    pub pid: Option<i64>,
    pub cwd: String,
    pub kind: Kind,
    /// epoch milliseconds
    pub started_at: i64,
    pub name: String,
    pub status: Status,
    /// `None` for `kind == Interactive`.
    pub state: Option<State>,
}

impl Session {
    /// Identity key. Always `&self.session_id`.
    ///
    /// SPEC §3.1 surface; call sites reach for `session_id` directly.
    #[allow(dead_code)]
    pub fn key(&self) -> &str {
        &self.session_id
    }

    /// Codex always has its own group. Claude keeps the stock fleet rule:
    ///   Some(Done) | Some(Stopped) | Some(Unloaded) -> Group::Completed
    ///   Some(Blocked)                 -> Group::Blocked
    ///   status == Waiting             -> Group::Blocked
    ///   Some(Working)                 -> Group::Working
    ///   None | Some(Unknown(_))       -> Busy => Working, else => Idle
    /// Interactive sessions have no `state`, so they fall through to the
    /// status rule and never land in Completed.
    ///
    /// TERMINAL STATES ARE MATCHED FIRST, and that ordering is load-bearing in
    /// both directions.
    ///
    /// `Done`/`Stopped` outrank `Status::Waiting` because a finished session is
    /// waiting on nobody. This is not hypothetical tidiness: 5 of the 14 `done`
    /// rows in the live fleet carry a `status` of their own (2026-08-31), so a
    /// `done` row is perfectly capable of arriving with a stale status word
    /// attached, and hoisting one to the top of the list would be a lie.
    ///
    /// Below them, `Status::Waiting` reaches Blocked from ANY remaining state,
    /// not just an absent or unmodelled one. That is the belt to
    /// `State::Blocked`'s braces, and the belt only works if it is fastened at
    /// every state: the likeliest way the CLI breaks this build a third time is
    /// to stop emitting `state: "blocked"` and leave a parked session reading
    /// `state: "working", status: "waiting"`. Honouring `Waiting` only under
    /// `None | Unknown` would file exactly that row under **Working** — visible,
    /// but not first, and not what `Tab` lands on — which is the same burial
    /// this whole change exists to undo, one field over.
    ///
    /// For Claude, `ui::status_glyph` asks THIS function for the blocked
    /// verdict rather than re-deriving it, so the mark and heading
    /// cannot disagree. `the_blocked_glyph_and_the_blocked_group_never_disagree`
    /// pins that across the whole state x status matrix.
    pub fn group(&self) -> Group {
        match self.provider {
            Provider::Codex => return Group::Codex,
            Provider::Pi => return Group::Pi,
            Provider::Agy => return Group::Agy,
            Provider::Claude => {}
        }
        match &self.state {
            // Claude's terminal states still outrank a stale waiting status.
            Some(State::Done) | Some(State::Stopped) | Some(State::Unloaded) => Group::Completed,
            Some(State::Blocked) => Group::Blocked,
            // Either axis, at every state that is still running.
            _ if self.status == Status::Waiting => Group::Blocked,
            Some(State::Working) => Group::Working,
            None | Some(State::Unknown(_)) => match self.status {
                Status::Busy => Group::Working,
                _ => Group::Idle,
            },
        }
    }

    /// Codex's normalized state orders its own group (§12.3). Unknown-only
    /// active flags still carry Working; systemError has no known state.
    fn codex_state_rank(&self) -> u8 {
        match self.state {
            Some(State::Blocked) => 0,
            Some(State::Working) => 1,
            Some(State::Unloaded) => 4,
            None if self.status == Status::Idle => 2,
            _ => 3,
        }
    }

    /// True when `id.is_some()`. Gates `attach` / `stop` / `logs`.
    pub fn is_attachable(&self) -> bool {
        self.id.is_some()
    }

    /// IS A CLAUDE WORKER RUNNING FOR THIS SESSION? Codex never supplies that
    /// evidence. The one legitimate reading of `pid`, and the only one — see that field for why presence is a fact
    /// while the value is not.
    ///
    /// It is a function rather than an open-coded `pid.is_some()` at the call
    /// site so that the value stays unreachable by construction: every reader
    /// in the crate goes through here, and `pid` itself is touched only by the
    /// parser. A future reader who wants the number has to add a second
    /// accessor and explain themselves.
    pub fn has_worker(&self) -> bool {
        self.provider == Provider::Claude && self.pid.is_some()
    }

    /// Lowercased haystack for `/` filtering: name + " " + cwd + " " + short id.
    pub fn filter_haystack(&self) -> String {
        let mut out = String::with_capacity(self.name.len() + self.cwd.len() + 12);
        out.push_str(&self.name);
        out.push(' ');
        out.push_str(&self.cwd);
        out.push(' ');
        if let Some(id) = &self.id {
            out.push_str(id);
        }
        match self.provider {
            Provider::Codex => {
                out.push_str(" codex ");
                out.push_str(&self.session_id);
            }
            Provider::Pi => out.push_str(" pi"),
            Provider::Agy => {
                out.push_str(" agy ");
                out.push_str(&self.session_id);
            }
            Provider::Claude => {}
        }
        out.to_lowercase()
    }
}

// ── Parsing ─────────────────────────────────────────────────────────────────

#[derive(Debug)]
pub enum ParseError {
    /// serde_json failed; carries a truncated excerpt of the offending input.
    Json { msg: String, excerpt: String },
    /// Top-level JSON was not an array.
    NotAnArray,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ParseError::Json { msg, excerpt } => {
                write!(f, "invalid JSON from `claude agents --json`: {msg} (near: {excerpt})")
            }
            ParseError::NotAnArray => {
                write!(f, "`claude agents --json` did not return a JSON array")
            }
        }
    }
}

impl std::error::Error for ParseError {}

/// Raw wire shape. EVERY field is optional so that a row with a missing or
/// wrongly-typed key is a per-row failure, never a whole-payload failure.
/// `id` and `state` are genuinely absent for `kind == "interactive"`
/// (PROBE-FINDINGS §1), which is why they map to `Option` in `Session` too.
#[derive(Debug, Deserialize)]
struct RawSession {
    id: Option<String>,
    /// Absent OR explicitly `null` on a dormant row, and both must read the
    /// same. `Option<i64>` over `serde_json`'s number handles either, and a
    /// non-numeric `pid` fails the row's deserialize the way every other
    /// wrongly-typed key does.
    pid: Option<i64>,
    #[serde(rename = "sessionId")]
    session_id: Option<String>,
    cwd: Option<String>,
    kind: Option<String>,
    #[serde(rename = "startedAt")]
    started_at: Option<i64>,
    name: Option<String>,
    status: Option<String>,
    state: Option<String>,
}

impl RawSession {
    /// `None` means "skip this row": `sessionId`, `name`, or `cwd` was absent.
    ///
    /// Defaults for the remaining absent fields (the CLI always emits them
    /// today; these exist so a future version cannot blank the sidebar):
    ///   startedAt  -> 0        (renders as a very old age, never panics)
    ///   kind       -> inferred from `id` presence: an `id` means background
    ///   status     -> Status::Unknown("") -> the `?` glyph, groups as Idle
    ///   pid        -> None, which reads as DORMANT and is the safe default:
    ///                 a caller that cannot see a worker must not act as
    ///                 though there is one (see `Session::pid`)
    fn into_session(self) -> Option<Session> {
        let session_id = self.session_id.filter(|s| !s.is_empty())?;
        let name = self.name?;
        let cwd = self.cwd?;

        let id = self.id.filter(|s| !s.is_empty());

        let kind = match self.kind.as_deref() {
            Some("interactive") => Kind::Interactive,
            Some("background") => Kind::Background,
            _ if id.is_some() => Kind::Background,
            _ => Kind::Interactive,
        };

        let status = match self.status.as_deref() {
            Some("busy") => Status::Busy,
            Some("idle") => Status::Idle,
            Some("waiting") => Status::Waiting,
            Some(other) => Status::Unknown(other.to_string()),
            None => Status::Unknown(String::new()),
        };

        let state = self.state.map(|s| match s.as_str() {
            "working" => State::Working,
            "done" => State::Done,
            "stopped" => State::Stopped,
            "blocked" => State::Blocked,
            _ => State::Unknown(s),
        });

        Some(Session {
            provider: Provider::Claude,
            codex: None,
            id,
            pid: self.pid,
            session_id,
            cwd,
            kind,
            started_at: self.started_at.unwrap_or(0),
            name,
            status,
            state,
        })
    }
}

/// One parsed `claude agents --json` payload: the rows that survived, and how
/// many the CLI emitted that did not.
///
/// `dropped > 0` means the payload was well-formed JSON but INCOMPLETE — some
/// sessions the CLI knows about are missing from `sessions` through no fault of
/// the CLI call, which still exited 0. Callers that reason about a session
/// being *gone* (only `App::apply_poll`, for the dismissed set) must treat a
/// lossy payload as no evidence at all: an absent row may simply be one of the
/// dropped ones.
#[derive(Debug, Clone, Default)]
pub struct Payload {
    pub sessions: Vec<Session>,
    pub dropped: usize,
}

impl Payload {
    /// True when every row the CLI emitted became a `Session`. An empty payload
    /// is complete: `[]` means the CLI really does know of no sessions.
    pub fn is_complete(&self) -> bool {
        self.dropped == 0
    }
}

/// Parse the whole `claude agents --json` payload.
/// Rows missing `sessionId`, `name`, or `cwd` are SKIPPED, not fatal — a single
/// malformed row must never blank the sidebar. Unknown extra keys are ignored.
/// Returns rows in the order the CLI emitted them; ordering is imposed later.
///
/// Every skipped row is COUNTED, because silently dropping rows and silently
/// concluding those sessions ended are two different things. See `Payload`.
pub fn parse_sessions(json: &str) -> Result<Payload, ParseError> {
    let value: serde_json::Value = serde_json::from_str(json).map_err(|e| ParseError::Json {
        msg: e.to_string(),
        excerpt: truncate_end(json.trim(), 120),
    })?;

    let arr = match value {
        serde_json::Value::Array(a) => a,
        _ => return Err(ParseError::NotAnArray),
    };

    let mut out = Vec::with_capacity(arr.len());
    let mut dropped = 0usize;
    for elem in arr {
        // Per-row tolerance: a type error in one row skips that row only.
        match serde_json::from_value::<RawSession>(elem).ok().and_then(RawSession::into_session) {
            Some(sess) => out.push(sess),
            None => dropped += 1,
        }
    }
    Ok(Payload { sessions: out, dropped })
}

// ── Rows: the display model shared by app.rs and ui.rs ──────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    Header { group: Group, count: usize },
    /// A blank line separating a group from the one above it. Emitted before
    /// every header EXCEPT the first, so the list never opens on a wasted line.
    /// Never selectable: `App::is_session_row` excludes it exactly as it
    /// excludes a header, so `j`/`k` and `Tab` step straight over it.
    Spacer,
    /// Index into the `&[Session]` slice that was passed to `build_rows`.
    Session { idx: usize },
}

/// Build the flat render list: for each group in Blocked, Working, Idle,
/// Completed, Pi, Codex, agy order, emit a `Header` (only if it has matching sessions) followed
/// by its `Session` rows. Groups after the first are preceded by a `Spacer`.
///
/// Filtering: case-insensitive substring of `filter` against
/// `Session::filter_haystack()`. An empty `filter` matches everything.
/// `hidden` holds `session_id`s dismissed with `d`; they are omitted too.
///
/// Both filters live here, in the one pure function, so they cannot
/// disagree: `/` and `d` compose by construction and every caller —
/// including the header's `matching/total` count, which counts the `Row`s this
/// returns — sees the same answer. Dismissal is deliberately NOT a mutation of
/// `sessions`: the full poll stays intact, so `total` still counts the
/// dismissed session and reconciliation can still see that it is alive.
///
/// Codex sorts by state rank first; Claude keeps its existing order.
/// Within each rank/group, sort by `started_at` DESCENDING (newest first),
/// tie-broken by `session_id` ASCENDING so the order is total and stable.
pub fn build_rows(
    sessions: &[Session],
    filter: &str,
    hidden: &[String],
) -> Vec<Row> {
    let needle = filter.trim().to_lowercase();
    let matching: Vec<usize> = (0..sessions.len())
        .filter(|&i| !hidden.iter().any(|h| h == &sessions[i].session_id))
        .filter(|&i| needle.is_empty() || sessions[i].filter_haystack().contains(&needle))
        .collect();

    let mut rows = Vec::with_capacity(matching.len() + 2 * Group::all().len() - 1);
    for group in Group::all() {
        let mut in_group: Vec<usize> = matching
            .iter()
            .copied()
            .filter(|&i| sessions[i].group() == group)
            .collect();
        if in_group.is_empty() {
            continue;
        }
        in_group.sort_by(|&a, &b| {
            let rank = if group == Group::Codex {
                sessions[a].codex_state_rank().cmp(&sessions[b].codex_state_rank())
            } else {
                std::cmp::Ordering::Equal
            };
            rank.then_with(|| sessions[b].started_at.cmp(&sessions[a].started_at))
                .then_with(|| sessions[a].session_id.cmp(&sessions[b].session_id))
        });
        if !rows.is_empty() {
            rows.push(Row::Spacer);
        }
        rows.push(Row::Header { group, count: in_group.len() });
        rows.extend(in_group.into_iter().map(|idx| Row::Session { idx }));
    }
    rows
}

// ── Formatting helpers (pure; used by ui.rs) ────────────────────────────────

/// Relative age. `now_ms` is epoch ms (chrono::Utc::now().timestamp_millis()).
///   < 60s      -> "12s"
///   < 60m      -> "2m"
///   < 24h      -> "17h"
///   otherwise  -> "3d"
/// Negative or future timestamps clamp to "0s". Never returns >5 chars.
pub fn format_age(started_at_ms: i64, now_ms: i64) -> String {
    let secs = now_ms.saturating_sub(started_at_ms).max(0) / 1000;
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3_600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3_600)
    } else {
        // Cap so the result is never wider than the 5-column age budget.
        format!("{}d", (secs / 86_400).min(9_999))
    }
}

/// Terminal text is not escaped by ratatui. Strip controls and whole escape
/// sequences before path elision, keeping the original cwd in the model.
pub(crate) fn clean_display_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        let escape = match c {
            '\x1b' => chars.next(),
            '\u{9b}' => Some('['),
            '\u{9d}' => Some(']'),
            '\u{90}' => Some('P'),
            '\u{9e}' => Some('^'),
            '\u{9f}' => Some('_'),
            c if !c.is_control() => { out.push(c); continue; }
            _ => continue,
        };
        match escape {
            Some('[') => {
                for c in chars.by_ref() { if ('@'..='~').contains(&c) { break; } }
            }
            Some(']') | Some('P') | Some('^') | Some('_') => {
                while let Some(c) = chars.next() {
                    if c == '\x07' || c == '\u{9c}'
                        || (c == '\x1b' && chars.next_if_eq(&'\\').is_some())
                    { break; }
                }
            }
            Some(c) if (' '..='/').contains(&c) => {
                for c in chars.by_ref() { if ('0'..='~').contains(&c) { break; } }
            }
            _ => {}
        }
    }
    out
}

/// `home` is `std::env::var("HOME").ok()`, passed in so this stays pure.
/// Strip controls/ANSI for display only, then:
/// 1. Replace a leading `home` with `~`.
/// 2. If the result fits `max`, return it.
/// 3. Otherwise drop leading path components, replacing them with `…/`, until
///    it fits, always keeping at least the final component.
/// 4. If the final component alone exceeds `max`, end-truncate it with `…`.
///
/// Returns a string of at most `max` display COLUMNS. `max == 0` returns "".
///
/// SPEC NOTE: §3.1 step 3 and §10.1's assertion
/// (`shorten_cwd("/home/dev/projects/shared/Foundation", Some("/home/dev"), 24)`
/// "starts with `~`") only agree if a leading `~` survives the elision, so the
/// `~` root marker is kept and components are dropped after it:
/// `~/…/shared/Foundation`. §6.5's sample rendering shows the same shape.
pub fn shorten_cwd(cwd: &str, home: Option<&str>, max: usize) -> String {
    if max == 0 {
        return String::new();
    }

    let mut s = clean_display_text(cwd);
    if let Some(h) = home.filter(|h| !h.is_empty()) {
        if s == h {
            s = "~".to_string();
        } else if let Some(rest) = s.strip_prefix(h)
            && rest.starts_with('/')
        {
            s = format!("~{rest}");
        }
    }

    if display_width(&s) <= max {
        return s;
    }

    // A trailing `/` — the shape Tab completion leaves — is not a component:
    // eliding against it kept an empty final name and rendered a bare `~/…/`.
    let trimmed = s.trim_end_matches('/');
    if !trimmed.is_empty() && trimmed.len() < s.len() {
        s = trimmed.to_string();
        if display_width(&s) <= max {
            return s;
        }
    }

    let parts: Vec<&str> = s.split('/').collect();
    let keep_root = parts.first() == Some(&"~");
    let root = if keep_root { "~/" } else { "" };
    // Elide at least one component: start after the retained root marker.
    let first = if keep_root { 2 } else { 1 };
    for start in first..parts.len() {
        let cand = format!("{root}…/{}", parts[start..].join("/"));
        if display_width(&cand) <= max {
            return cand;
        }
    }
    truncate_end(parts.last().copied().unwrap_or(""), max)
}

/// Terminal columns one char occupies. Zero for combining marks and controls,
/// two for East Asian Wide/Fullwidth and emoji, one otherwise.
///
/// SPEC AMENDMENT (§6.6): the spec pinned char-count budgets and called the
/// resulting overflow cosmetic. It is not — a CJK session name overflows the
/// pane and ratatui clips the age and pane-badge segments off the row entirely.
/// A local table is used rather than the `unicode-width` crate §6.6 excluded;
/// it is deliberately coarse, but only ever in the safe direction — charging a
/// column too many shortens a name, charging one too few overflows the row.
///
/// Per-char only: the U+FE0F widening rule needs the NEXT char, so
/// `display_width` / `truncate_end` are the oracle, not this.
pub fn char_width(c: char) -> usize {
    let u = c as u32;
    // Controls and format/combining characters occupy no cell.
    if u < 0x20 || (0x7f..0xa0).contains(&u) {
        return 0;
    }
    if matches!(u,
        0x0300..=0x036f      // combining diacritics
        | 0x200b..=0x200f    // zero width space/joiners, bidi marks
        | 0x20d0..=0x20ff    // combining marks FOR SYMBOLS (keycap enclosure)
        | 0xfe00..=0xfe0f    // variation selectors
        | 0xfeff
    ) {
        return 0;
    }
    if matches!(u,
        0x1100..=0x115f      // Hangul Jamo
        | 0x2e80..=0x303e    // CJK radicals, Kangxi, CJK symbols
        | 0x3041..=0x33ff    // kana, Hangul compat, CJK compat
        | 0x3400..=0x4dbf    // CJK ext A
        | 0x4e00..=0x9fff    // CJK unified
        | 0xa000..=0xa4cf    // Yi
        | 0xa960..=0xa97f    // Hangul Jamo ext A
        | 0xac00..=0xd7a3    // Hangul syllables
        | 0xf900..=0xfaff    // CJK compat ideographs
        | 0xfe10..=0xfe19
        | 0xfe30..=0xfe6f    // CJK compat forms
        | 0xff00..=0xff60    // fullwidth forms
        | 0xffe0..=0xffe6
        | 0x1f300..=0x1f64f  // emoji, pictographs
        | 0x1f680..=0x1f6ff
        | 0x1f900..=0x1f9ff
        | 0x20000..=0x3fffd  // CJK ext B and later
    ) {
        return 2;
    }
    // The Wide symbol islands scattered BELOW the emoji planes. Omitting them
    // was the one direction of error this table cannot afford: a name holding
    // `✅` was charged one column and drawn in two, so the row ran to W+1 and
    // pushed the age onto the margin. Every range here was measured against
    // tmux 3.4 with `printf` + `#{cursor_x}`; see the test of the same name.
    if matches!(u,
        0x231a..=0x231b      // ⌚⌛
        | 0x2329..=0x232a    // 〈〉
        | 0x23e9..=0x23ec | 0x23f0 | 0x23f3
        | 0x25fd..=0x25fe
        | 0x2614..=0x2615
        | 0x2648..=0x2653    // zodiac
        | 0x267f | 0x2693 | 0x26a1
        | 0x26aa..=0x26ab
        | 0x26bd..=0x26be
        | 0x26c4..=0x26c5
        | 0x26ce | 0x26d4 | 0x26ea
        | 0x26f2..=0x26f3
        | 0x26f5 | 0x26fa | 0x26fd
        | 0x2705
        | 0x270a..=0x270b
        | 0x2728 | 0x274c | 0x274e
        | 0x2753..=0x2755
        | 0x2757
        | 0x2795..=0x2797
        | 0x27b0 | 0x27bf
        | 0x2b1b..=0x2b1c
        | 0x2b50 | 0x2b55
        | 0x1f004 | 0x1f0cf | 0x1f18e
        | 0x1f191..=0x1f19a
        | 0x1f200..=0x1f2ff  // enclosed CJK/ideographic supplement
        | 0x1f7e0..=0x1f7eb  // colour circles and squares
        | 0x1fa70..=0x1faff  // symbols and pictographs extended-A
    ) {
        return 2;
    }
    1
}

/// Each char of `s` paired with the columns it occupies, applying the one
/// SEQUENCE rule a per-char table cannot see: a char immediately followed by
/// U+FE0F (VARIATION SELECTOR-16, "draw the preceding char as emoji") is drawn
/// two cells wide whatever its own width — tmux 3.4 widens `⚠️` (U+26A0 U+FE0F)
/// to two columns while `⚠` alone stays at one. U+FE0E (the TEXT selector) does
/// not widen, and neither selector occupies a cell of its own.
///
/// This is the single walk behind BOTH `display_width` and `truncate_end`, so
/// the two can never disagree about where a string ends. `truncate_end` stops
/// at the first char that does not fit, and the selector is zero-width, so a
/// base/selector pair is never split across the cut.
fn char_widths(s: &str) -> impl Iterator<Item = (char, usize)> + '_ {
    let mut it = s.chars().peekable();
    std::iter::from_fn(move || {
        let c = it.next()?;
        let w = if it.peek() == Some(&'\u{fe0f}') { 2 } else { char_width(c) };
        Some((c, w))
    })
}

/// Terminal columns `s` occupies. The single source of truth for every row
/// budget in `ui.rs`.
pub fn display_width(s: &str) -> usize {
    char_widths(s).map(|(_, w)| w).sum()
}

/// End-truncate to `max` COLUMNS, appending '…' when truncation occurred.
/// `max == 0` -> ""; a `max` too small for even one column of content -> "…".
///
/// SPEC AMENDMENT (§6.6): budgets are display columns, not chars. A wide
/// character that would straddle the limit is dropped, so the result never
/// exceeds `max` columns.
pub fn truncate_end(s: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if display_width(s) <= max {
        return s.to_string();
    }
    // One column is reserved for the ellipsis.
    let budget = max - 1;
    let mut out = String::new();
    let mut used = 0usize;
    for (c, w) in char_widths(s) {
        if used + w > budget {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// The real payload shape from PROBE-FINDINGS §1: three live background
    /// sessions plus one interactive session. The interactive row physically
    /// LACKS the `id` and `state` keys — that absence is the thing under test.
    const SAMPLE: &str = r#"[
      {
        "pid": 2877291,
        "id": "1c45d64f",
        "cwd": "/home/dev/projects/shared/Foundation",
        "kind": "background",
        "startedAt": 1787626475282,
        "sessionId": "1c45d64f-9bba-4038-8de7-d5f112c92360",
        "name": "bt/reg-update",
        "status": "busy",
        "state": "working"
      },
      {
        "pid": 2877300,
        "id": "629da7fc",
        "cwd": "/home/dev",
        "kind": "background",
        "startedAt": 1787626000000,
        "sessionId": "629da7fc-1111-4038-8de7-d5f112c92361",
        "name": "Kernel bugs investigation",
        "status": "idle",
        "state": "working"
      },
      {
        "pid": 2877400,
        "id": "674b1d29",
        "cwd": "/home/dev/projects/shared/Foundation/price-sanitize",
        "kind": "background",
        "startedAt": 1787620000000,
        "sessionId": "674b1d29-2222-4038-8de7-d5f112c92362",
        "name": "prediction analysis ab_1_2_cd",
        "status": "idle",
        "state": "done"
      },
      {
        "pid": 2936154,
        "cwd": "/home/dev/projects/ccmux",
        "kind": "interactive",
        "startedAt": 1787630000000,
        "sessionId": "aaaaaaaa-3333-4038-8de7-d5f112c92363",
        "name": "ccmux scaffold",
        "status": "busy"
      }
    ]"#;

    fn sample() -> Vec<Session> {
        parse_sessions(SAMPLE).expect("sample payload parses").sessions
    }

    fn sess(id: Option<&str>, status: Status, state: Option<State>) -> Session {
        Session {
            provider: Provider::Claude,
            codex: None,
            id: id.map(str::to_string),
            // Dormant unless a test says otherwise: nothing in this module
            // reads the worker, and the safe default is "cannot see one".
            pid: None,
            session_id: format!("uuid-{}", id.unwrap_or("interactive")),
            cwd: "/tmp".into(),
            kind: if id.is_some() { Kind::Background } else { Kind::Interactive },
            started_at: 0,
            name: "n".into(),
            status,
            state,
        }
    }

    #[test]
    fn parses_the_probe_findings_payload() {
        let s = sample();
        assert_eq!(s.len(), 4);
        assert_eq!(s[0].id.as_deref(), Some("1c45d64f"));
        assert_eq!(s[0].session_id, "1c45d64f-9bba-4038-8de7-d5f112c92360");
        assert_eq!(s[0].kind, Kind::Background);
        assert_eq!(s[0].status, Status::Busy);
        assert_eq!(s[0].state, Some(State::Working));
        assert_eq!(s[0].started_at, 1787626475282);
        assert!(s[0].is_attachable());

        let interactive = &s[3];
        assert_eq!(interactive.kind, Kind::Interactive);
        assert_eq!(interactive.id, None);
        assert_eq!(interactive.state, None);
        assert!(!interactive.is_attachable());
        assert_eq!(interactive.key(), "aaaaaaaa-3333-4038-8de7-d5f112c92363");
    }

    /// THE LIVENESS PREDICATE, and the three shapes the CLI answers it in.
    ///
    /// `RR`'s paneless population turns entirely on this one bit (SPEC §8.11):
    /// a row with a worker may be restarted, a row without one is DORMANT and
    /// restarting it would spawn a process the operator never asked for. Both
    /// ways of saying "no worker" — the key absent, and the key present as
    /// `null` — must read the same, because the live fleet emits `null` and
    /// nothing promises it always will.
    #[test]
    fn a_row_without_a_pid_reads_as_having_no_worker() {
        let json = r#"[
          {"sessionId":"a","name":"live","cwd":"/tmp","id":"aaaaaaaa","pid":1071760},
          {"sessionId":"b","name":"dormant-null","cwd":"/tmp","id":"bbbbbbbb","pid":null},
          {"sessionId":"c","name":"dormant-absent","cwd":"/tmp","id":"cccccccc"}
        ]"#;
        let p = parse_sessions(json).expect("parses");
        assert!(p.is_complete(), "a null pid is not a malformed row");
        assert_eq!(p.sessions.len(), 3);
        assert!(p.sessions[0].has_worker(), "a pid is a running worker");
        assert!(!p.sessions[1].has_worker(), "`pid: null` is dormant");
        assert!(!p.sessions[2].has_worker(), "an absent pid is dormant too");
    }

    #[test]
    fn skips_rows_missing_required_keys() {
        let json = r#"[
          {"sessionId":"a","name":"ok","cwd":"/tmp","kind":"background","id":"aaaaaaaa"},
          {"name":"no session id","cwd":"/tmp"},
          {"sessionId":"c","cwd":"/tmp"},
          {"sessionId":"d","name":"no cwd"}
        ]"#;
        let p = parse_sessions(json).unwrap();
        assert_eq!(p.sessions.len(), 1);
        assert_eq!(p.sessions[0].session_id, "a");
        // The three unusable rows are COUNTED, not silently forgotten: a poll
        // that lost rows is not evidence that those sessions ended.
        assert_eq!(p.dropped, 3);
        assert!(!p.is_complete());
    }

    #[test]
    fn skips_rows_with_wrong_types_without_failing_the_payload() {
        let json = r#"[
          {"sessionId":"a","name":"ok","cwd":"/tmp"},
          {"sessionId":"b","name":"bad","cwd":"/tmp","startedAt":"not-a-number"}
        ]"#;
        let p = parse_sessions(json).unwrap();
        assert_eq!(p.sessions.len(), 1);
        assert_eq!(p.sessions[0].session_id, "a");
        assert_eq!(p.dropped, 1, "the wrong-typed row is counted");
    }

    #[test]
    fn unknown_keys_are_ignored() {
        let json = r#"[{"sessionId":"a","name":"n","cwd":"/tmp","brandNewKey":42}]"#;
        let p = parse_sessions(json).unwrap();
        assert_eq!(p.sessions.len(), 1);
        assert!(p.is_complete(), "an unknown key does not make a payload lossy");
    }

    #[test]
    fn non_array_and_garbage_payloads() {
        assert!(matches!(parse_sessions("{}"), Err(ParseError::NotAnArray)));
        assert!(matches!(parse_sessions("oops"), Err(ParseError::Json { .. })));
        let empty = parse_sessions("[]").unwrap();
        assert_eq!(empty.sessions.len(), 0);
        // `[]` is COMPLETE, not lossy: the CLI really does know of no sessions.
        assert!(empty.is_complete());
    }

    #[test]
    fn grouping_rules() {
        // state wins over status
        assert_eq!(
            sess(Some("a"), Status::Idle, Some(State::Working)).group(),
            Group::Working
        );
        assert_eq!(
            sess(Some("a"), Status::Busy, Some(State::Done)).group(),
            Group::Completed
        );
        // interactive: no state, falls through to status
        assert_eq!(sess(None, Status::Busy, None).group(), Group::Working);
        assert_eq!(sess(None, Status::Idle, None).group(), Group::Idle);
        // unknown state falls through to status too
        assert_eq!(
            sess(Some("a"), Status::Busy, Some(State::Unknown("nope".into()))).group(),
            Group::Working
        );
        // unknown status is not busy => Idle
        assert_eq!(
            sess(None, Status::Unknown(String::new()), None).group(),
            Group::Idle
        );
        // blocked wins over everything, and lands ABOVE Working.
        let blocked = sess(Some("a"), Status::Waiting, Some(State::Blocked));
        assert_eq!(blocked.group(), Group::Blocked);
        assert!(blocked.group() < Group::Working);
        // The status alone is enough. This is the belt to `State::Blocked`'s
        // braces: a CLI that renames the state value a third time still cannot
        // file a session that is waiting on a human under Idle.
        assert_eq!(
            sess(Some("a"), Status::Waiting, Some(State::Unknown("halted".into()))).group(),
            Group::Blocked
        );
        assert_eq!(sess(None, Status::Waiting, None).group(), Group::Blocked);
    }

    /// The exact rows `claude agents --json --all` returned for the two live
    /// sessions that were sitting under **Idle** behind a purple `?` when this
    /// was found — `waitingFor` and all, so the extra key is proven ignorable.
    #[test]
    fn the_live_blocked_rows_parse_and_group_first() {
        const BLOCKED: &str = r#"[
          {
            "pid": 3873944,
            "id": "e9f37339",
            "cwd": "/home/dev/projects/shared/Foundation",
            "kind": "background",
            "startedAt": 1788029154725,
            "sessionId": "e9f37339-b11c-4194-89c9-84a2ab25eb83",
            "name": "alpha/pit",
            "status": "waiting",
            "waitingFor": "permission prompt",
            "state": "blocked"
          },
          {
            "pid": 4090765,
            "id": "629da7fc",
            "cwd": "/home/dev/Documents/portfolios/tceef",
            "kind": "background",
            "startedAt": 1788158184428,
            "sessionId": "629da7fc-034a-4e40-a3b2-f642cfb49cdf",
            "name": "Kernel bugs investigation",
            "status": "idle",
            "state": "blocked"
          }
        ]"#;
        let p = parse_sessions(BLOCKED).expect("the live blocked payload parses");
        assert!(p.is_complete(), "the unknown `waitingFor` key must not drop a row");
        assert_eq!(p.sessions.len(), 2);
        for sess in &p.sessions {
            assert_eq!(sess.state, Some(State::Blocked), "`blocked` must not be Unknown");
            assert_eq!(sess.group(), Group::Blocked);
        }
        // THE SECOND ROW IS THE POINT. `blocked` was documented as "always
        // paired with status==waiting" and it is not: this row is the live
        // counter-example, `status: "idle"` with no `waitingFor` key at all.
        // Anything that keys "needs a human" off the status axis alone finds
        // one of these two sessions and buries the other under Idle.
        assert_eq!(p.sessions[0].status, Status::Waiting);
        assert_eq!(p.sessions[1].status, Status::Idle);
        assert_eq!(
            p.sessions[1].group(),
            Group::Blocked,
            "a blocked row without `waiting` must still be Blocked"
        );
    }

    /// The two words, on their own, against the two enums.
    #[test]
    fn blocked_and_waiting_are_modelled_not_unknown() {
        let json = r#"[
          {"sessionId":"a","name":"n","cwd":"/tmp","id":"aaaaaaaa",
           "kind":"background","status":"waiting","state":"blocked"}
        ]"#;
        let s = &parse_sessions(json).unwrap().sessions[0];
        assert_eq!(s.state, Some(State::Blocked));
        assert_eq!(s.status, Status::Waiting);
        assert_ne!(s.state, Some(State::Unknown("blocked".into())));
        assert_ne!(s.status, Status::Unknown("waiting".into()));
        // Everything the CLI has NOT taught this build still round-trips.
        let odd = r#"[
          {"sessionId":"b","name":"n","cwd":"/tmp","id":"bbbbbbbb",
           "kind":"background","status":"pondering","state":"hibernating"}
        ]"#;
        let s = &parse_sessions(odd).unwrap().sessions[0];
        assert_eq!(s.state, Some(State::Unknown("hibernating".into())));
        assert_eq!(s.status, Status::Unknown("pondering".into()));
        assert_eq!(s.group(), Group::Idle, "an unknown value is still filed, not dropped");
    }

    #[test]
    fn interactive_sessions_never_land_in_completed() {
        for st in [Status::Busy, Status::Idle, Status::Unknown("x".into())] {
            assert_ne!(sess(None, st, None).group(), Group::Completed);
        }
    }

    #[test]
    fn group_helpers() {
        assert_eq!(Group::Blocked.title(), "Blocked");
        assert_eq!(Group::Working.title(), "Working");
        assert_eq!(Group::Idle.title(), "Idle");
        assert_eq!(Group::Completed.title(), "Completed");
        assert_eq!(Group::Pi.title(), "Pi");
        assert_eq!(Group::Codex.title(), "Codex");
        assert_eq!(Group::Agy.title(), "agy");
        assert_eq!(
            Group::all(),
            [Group::Blocked, Group::Working, Group::Idle, Group::Completed, Group::Pi, Group::Codex, Group::Agy]
        );
        assert_eq!(Group::Blocked.next(), Group::Working);
        assert_eq!(Group::Working.next(), Group::Idle);
        assert_eq!(Group::Completed.next(), Group::Pi);
        assert_eq!(Group::Pi.next(), Group::Codex);
        assert_eq!(Group::Codex.next(), Group::Agy);
        assert_eq!(Group::Agy.next(), Group::Blocked);
        assert_eq!(Group::Blocked.prev(), Group::Agy);
        assert_eq!(Group::Agy.prev(), Group::Codex);
        assert_eq!(Group::Codex.prev(), Group::Pi);
        assert_eq!(Group::Pi.prev(), Group::Completed);
        assert_eq!(Group::Working.prev(), Group::Blocked);
        assert!(Group::Blocked < Group::Working);
        assert!(Group::Working < Group::Idle && Group::Idle < Group::Completed);
        assert!(Group::Completed < Group::Pi && Group::Pi < Group::Codex);
        assert!(Group::Codex < Group::Agy);
    }

    /// `all()` is the ONE order `build_rows` walks, `next`/`prev` are a second
    /// statement of it, and `Ord` is a third. All three used to be trivially
    /// consistent with three variants; adding a fourth is exactly when they
    /// drift apart, so the three are checked against each other rather than
    /// against a hand-written list.
    #[test]
    fn the_group_order_is_stated_the_same_way_three_times() {
        let all = Group::all();
        assert_eq!(all[0], Group::Blocked, "Blocked must come FIRST, above Working");
        for w in all.windows(2) {
            assert!(w[0] < w[1], "Ord disagrees with all(): {:?} !< {:?}", w[0], w[1]);
            assert_eq!(w[0].next(), w[1], "next() disagrees with all() at {:?}", w[0]);
            assert_eq!(w[1].prev(), w[0], "prev() disagrees with all() at {:?}", w[1]);
        }
        assert_eq!(all[all.len() - 1].next(), all[0], "next() must wrap");
        assert_eq!(all[0].prev(), all[all.len() - 1], "prev() must wrap");
        // Every variant is reachable by walking `next` exactly `all().len()`
        // times, which is the arity check `all()`'s type alone cannot make.
        let mut g = all[0];
        let mut seen = vec![g];
        for _ in 1..all.len() {
            g = g.next();
            assert!(!seen.contains(&g), "next() cycles early at {g:?}");
            seen.push(g);
        }
        assert_eq!(seen, all.to_vec(), "next() does not enumerate all()");
    }

    #[test]
    fn build_rows_groups_headers_and_order() {
        let s = sample();
        let rows = build_rows(&s, "", &[]);
        // Working: bt/reg-update + Kernel bugs (both state=working)
        // Working also gets the interactive busy session.
        // Idle: none. Completed: prediction analysis.
        assert_eq!(rows[0], Row::Header { group: Group::Working, count: 3 });
        // newest first: interactive (1787630000000), bt/reg-update, Kernel bugs
        let names: Vec<&str> = rows[1..4]
            .iter()
            .map(|r| match r {
                Row::Session { idx } => s[*idx].name.as_str(),
                _ => panic!("expected session row"),
            })
            .collect();
        assert_eq!(names, ["ccmux scaffold", "bt/reg-update", "Kernel bugs investigation"]);
        // A Spacer separates Completed from the group above it.
        assert_eq!(rows[4], Row::Spacer);
        assert_eq!(rows[5], Row::Header { group: Group::Completed, count: 1 });
        assert_eq!(rows.len(), 7);
        // The list never opens on a blank line.
        assert_ne!(rows[0], Row::Spacer);
        // no Idle header: the group is empty
        assert!(!rows.iter().any(|r| matches!(r, Row::Header { group: Group::Idle, .. })));
    }

    /// Blocked is the FIRST header in the flat row list, before Working — the
    /// whole point of the group. Also pins the shape: header, its rows, spacer,
    /// next header.
    #[test]
    fn build_rows_puts_the_blocked_group_first() {
        let mut blocked = sess(Some("b1"), Status::Waiting, Some(State::Blocked));
        blocked.session_id = "b1".into();
        blocked.started_at = 1;
        let mut working = sess(Some("w1"), Status::Busy, Some(State::Working));
        working.session_id = "w1".into();
        // NEWER than the blocked one: age must not be able to outrank the group.
        working.started_at = 9_999;
        let mut done = sess(Some("d1"), Status::Idle, Some(State::Done));
        done.session_id = "d1".into();
        let mut idle = sess(Some("i1"), Status::Idle, None);
        idle.session_id = "i1".into();

        let sessions = vec![working, done, idle, blocked];
        let rows = build_rows(&sessions, "", &[]);
        assert_eq!(rows[0], Row::Header { group: Group::Blocked, count: 1 });
        assert_eq!(rows[1], Row::Session { idx: 3 });
        assert_eq!(rows[2], Row::Spacer);
        assert_eq!(rows[3], Row::Header { group: Group::Working, count: 1 });
        let headers: Vec<Group> = rows
            .iter()
            .filter_map(|r| match r {
                Row::Header { group, .. } => Some(*group),
                _ => None,
            })
            .collect();
        assert_eq!(
            headers,
            vec![Group::Blocked, Group::Working, Group::Idle, Group::Completed],
            "all four groups, in all()'s order"
        );
        // 4 headers + 4 sessions + 3 spacers.
        assert_eq!(rows.len(), 11);
    }

    #[test]
    fn build_rows_filtering() {
        let s = sample();
        assert!(build_rows(&s, "zzz-no-such-thing", &[]).is_empty());
        // case-insensitive across name, cwd and short id
        assert_eq!(build_rows(&s, "KERNEL", &[]).len(), 2); // header + row
        assert_eq!(build_rows(&s, "kernel", &[]).len(), 2);
        // 2 groups, 2 rows, 1 spacer between them
        assert_eq!(build_rows(&s, "foundation", &[]).len(), 5);
        assert_eq!(build_rows(&s, "674b1d29", &[]).len(), 2);
    }

    #[test]
    fn build_rows_sort_is_total_and_stable() {
        let mut a = sess(Some("a"), Status::Busy, Some(State::Working));
        let mut b = sess(Some("b"), Status::Busy, Some(State::Working));
        a.session_id = "bbb".into();
        b.session_id = "aaa".into();
        a.started_at = 100;
        b.started_at = 100;
        let rows = build_rows(&[a, b], "", &[]);
        // equal started_at => session_id ascending: "aaa" (index 1) first
        assert_eq!(rows[1], Row::Session { idx: 1 });
        assert_eq!(rows[2], Row::Session { idx: 0 });
    }

    #[test]
    fn build_rows_on_empty_input() {
        assert!(build_rows(&[], "", &[]).is_empty());
        assert!(build_rows(&[], "x", &[]).is_empty());
    }

    #[test]
    fn format_age_table() {
        assert_eq!(format_age(0, 0), "0s");
        assert_eq!(format_age(0, 59_000), "59s");
        assert_eq!(format_age(0, 120_000), "2m");
        assert_eq!(format_age(0, 61_200_000), "17h");
        assert_eq!(format_age(0, 259_200_000), "3d");
        // future / negative clamps to 0s
        assert_eq!(format_age(1_000_000, 0), "0s");
        // boundaries
        assert_eq!(format_age(0, 60_000), "1m");
        assert_eq!(format_age(0, 3_600_000), "1h");
        assert_eq!(format_age(0, 86_400_000), "1d");
    }

    #[test]
    fn format_age_never_exceeds_five_chars() {
        for ms in [0i64, 1, 59_999, 60_000, 86_399_000, i64::MAX / 2] {
            assert!(format_age(0, ms).chars().count() <= 5, "{ms}");
        }
    }

    #[test]
    fn shorten_cwd_keeps_home_marker_and_budget() {
        let out = shorten_cwd("/home/dev/projects/shared/Foundation", Some("/home/dev"), 24);
        assert!(out.starts_with('~'), "{out}");
        assert!(out.chars().count() <= 24, "{out}");
        assert!(out.ends_with("Foundation"), "{out}");

        // fits without elision
        assert_eq!(shorten_cwd("/home/dev", Some("/home/dev"), 24), "~");
        assert_eq!(shorten_cwd("/home/dev/ccmux", Some("/home/dev"), 24), "~/ccmux");
        // home not a prefix
        assert_eq!(shorten_cwd("/var/log", Some("/home/dev"), 24), "/var/log");
        assert_eq!(shorten_cwd("/home/devxx/a", Some("/home/dev"), 24), "/home/devxx/a");
        // no home given
        assert_eq!(shorten_cwd("/home/dev/a", None, 24), "/home/dev/a");

        // A trailing slash — what Tab completion leaves — keeps the final name.
        assert_eq!(
            shorten_cwd("/home/dev/projects/price-sanitize-pipeline/", Some("/home/dev"), 19),
            "price-sanitize-pip…"
        );
        assert_eq!(
            shorten_cwd("/home/dev/projects/shared/Foundation/", Some("/home/dev"), 24),
            "~/…/shared/Foundation"
        );
        assert_eq!(shorten_cwd("/data/warehouse/nightly-update-jobs/", None, 19), "nightly-update-jobs");
        assert_eq!(shorten_cwd("/home/dev/ccmux/", Some("/home/dev"), 24), "~/ccmux/");
        assert_eq!(shorten_cwd("/", None, 24), "/");
    }

    #[test]
    fn shorten_cwd_strips_terminal_sequences_before_measuring() {
        for cwd in [
            "/home/dev/a\x1b]0;PWNED\x07b\x1b[2J\r\n\t",
            "/home/dev/a\x1b]0;PWNED\x1b\\b\x1b[1;2H\x7f",
            "/home/dev/a\u{9d}PWNED\u{9c}b\u{9b}2J",
            "/home/dev/a\x1bPPWNED\x1b\\b\x1b(B",
            "/home/dev/ab\x1b]unterminated",
            "/home/dev/ab\x1b[12;",
        ] {
            assert_eq!(shorten_cwd(cwd, Some("/home/dev"), 100), "~/ab");
            for max in 0..12 {
                let shown = shorten_cwd(cwd, Some("/home/dev"), max);
                assert!(!shown.chars().any(char::is_control));
                assert!(display_width(&shown) <= max);
                assert!(!shown.contains("PWNED"));
            }
        }
    }

    #[test]
    fn shorten_cwd_elides_and_respects_max() {
        for max in 1..=40usize {
            let out = shorten_cwd("/home/dev/projects/shared/Foundation", Some("/home/dev"), max);
            assert!(out.chars().count() <= max, "max={max} out={out}");
        }
        assert_eq!(shorten_cwd("/a/b/c", None, 0), "");
        // final component alone longer than max -> end-truncated
        let out = shorten_cwd("/home/dev/averyveryverylongdirectoryname", Some("/home/dev"), 8);
        assert!(out.chars().count() <= 8, "{out}");
        assert!(out.ends_with('…'), "{out}");
    }

    #[test]
    fn truncate_end_edges() {
        assert_eq!(truncate_end("abc", 0), "");
        assert_eq!(truncate_end("abc", 1), "…");
        assert_eq!(truncate_end("abc", 3), "abc");
        assert_eq!(truncate_end("abc", 9), "abc");
        assert_eq!(truncate_end("abcdef", 4), "abc…");
        assert_eq!(truncate_end("", 0), "");
        assert_eq!(truncate_end("", 5), "");
    }

    #[test]
    fn truncate_end_respects_char_boundaries() {
        // multi-byte input: must not panic and must not split a codepoint
        assert_eq!(truncate_end("日本語テキスト", 1), "…");
        assert_eq!(truncate_end("日本語テキスト", 0), "");
        // Width semantics: one wide char (2 cols) + the ellipsis fills 3.
        assert_eq!(truncate_end("日本語テキスト", 3), "日…");
        assert_eq!(truncate_end("日本語テキスト", 5), "日本…");
        assert_eq!(truncate_end("héllo wörld", 4), "hél…");
        // A wide char cannot straddle the budget, so 2 columns hold "…" alone.
        assert_eq!(truncate_end("🙂🙂🙂", 2), "…");
        assert_eq!(truncate_end("🙂🙂🙂", 3), "🙂…");
    }

    #[test]
    fn truncate_end_never_exceeds_the_column_budget() {
        for s in ["回归模型数据清洗与因子测试流水线重构任务", "bt/reg-update", "🙂ok", "ｆｕｌｌ"] {
            for max in 0..24usize {
                let out = truncate_end(s, max);
                assert!(
                    display_width(&out) <= max,
                    "{out:?} is wider than {max} columns"
                );
            }
        }
    }

    #[test]
    fn display_width_charges_two_columns_for_wide_text() {
        assert_eq!(display_width("abc"), 3);
        assert_eq!(display_width(""), 0);
        assert_eq!(display_width("回归模型"), 8);
        assert_eq!(display_width("af/回归"), 7);
        assert_eq!(display_width("héllo"), 5);
        // combining acute after "e" occupies no cell of its own
        assert_eq!(display_width("e\u{301}llo"), 4);
        assert_eq!(display_width("🙂"), 2);
        assert_eq!(display_width("ｆｕｌｌ"), 8);
    }

    /// Every number here was MEASURED, not derived from this table: each char
    /// was written to a tmux 3.4 pane with `printf` and the resulting
    /// `#{cursor_x}` recorded. That matters because `display_width` is the
    /// oracle every row budget in `ui.rs` is checked against, so a test that
    /// asked `display_width` what the width should be would agree with itself
    /// on exactly the inputs that break the grid.
    ///
    /// The Wide symbol islands below U+1F300 were the gap: `✅` was charged one
    /// column and drawn in two, so a session name holding one ran its row to
    /// W+1 and pushed the age off the rail onto the margin column.
    #[test]
    fn wide_symbols_below_the_emoji_planes_are_two_columns() {
        for (s, want) in [
            ("✅", 2usize), // U+2705
            ("⭐", 2),      // U+2B50
            ("⌚", 2),      // U+231A
            ("❌", 2),      // U+274C
            ("⏳", 2),      // U+23F3
            ("❓", 2),      // U+2753
            ("❗", 2),      // U+2757
            ("⚡", 2),      // U+26A1
            ("⛔", 2),      // U+26D4
            ("⬛", 2),      // U+2B1B
            ("⭕", 2),      // U+2B55
            ("〈", 2),      // U+2329
            ("🀄", 2),      // U+1F004
            ("🈁", 2),      // U+1F201
            ("🟠", 2),      // U+1F7E0
            ("🩰", 2),      // U+1FA70
            // Narrow neighbours in the same blocks, which must NOT be charged
            // two — over-charging shortens a name for no reason.
            ("⚠", 1),      // U+26A0
            ("❤", 1),      // U+2764
            ("✔", 1),      // U+2714
            ("⬆", 1),      // U+2B06
            ("✓", 1),      // U+2713, the Completed glyph
            ("▲", 1),      // U+25B2, the Blocked glyph
            ("●", 1),      // U+25CF
            ("▌", 1),      // U+258C, the open marker
            ("▏", 1),      // U+258F, the selection cap
            ("─", 1),      // U+2500
            ("emoji ✅ name", 13),
        ] {
            assert_eq!(display_width(s), want, "{s:?}");
        }
    }

    /// U+FE0F asks for the emoji rendering of the char BEFORE it, and tmux 3.4
    /// answers by drawing that char two columns wide whatever its own width —
    /// `⚠️` is two cells where `⚠` is one. A per-char table cannot see this, so
    /// `display_width` and `truncate_end` share one sequence-aware walk. U+FE0E
    /// (the text selector) does not widen; both selectors are themselves
    /// zero-width, as is the keycap enclosure U+20E3. All measured in tmux 3.4.
    #[test]
    fn the_emoji_variation_selector_widens_the_char_before_it() {
        assert_eq!(display_width("\u{26a0}"), 1, "bare ⚠");
        assert_eq!(display_width("\u{26a0}\u{fe0f}"), 2, "⚠ + VS16");
        assert_eq!(display_width("\u{2764}\u{fe0f}"), 2, "❤ + VS16");
        assert_eq!(display_width("9\u{fe0f}"), 2, "any base widens, even ASCII");
        assert_eq!(display_width("9\u{fe0f}\u{20e3}"), 2, "the keycap encloses");
        assert_eq!(display_width("\u{2705}\u{fe0f}"), 2, "already wide, stays 2");
        assert_eq!(display_width("\u{26a0}\u{fe0e}"), 1, "VS15 does not widen");
        assert_eq!(display_width("\u{2705}\u{fe0e}"), 2, "VS15 does not narrow");
    }

    /// The cut never lands between a char and its variation selector: the pair
    /// is charged as one two-column unit and `truncate_end` stops at the first
    /// unit that does not fit, so a truncated name can never render wider than
    /// `display_width` says it is.
    #[test]
    fn truncate_end_never_splits_a_variation_selector_pair() {
        let s = "ab\u{26a0}\u{fe0f}cd";
        assert_eq!(display_width(s), 6);
        // budget 4 => "ab" + "…"; the pair needs 2 and only 1 column is left.
        let out = truncate_end(s, 4);
        assert_eq!(out, "ab…");
        assert!(!out.contains('\u{fe0f}'), "a bare selector survived: {out:?}");
        // budget 5 => the pair fits whole.
        assert_eq!(truncate_end(s, 5), "ab\u{26a0}\u{fe0f}…");
        for max in 0..10usize {
            let out = truncate_end(s, max);
            assert!(display_width(&out) <= max, "{out:?} exceeds {max}");
            assert_eq!(
                out.contains('\u{26a0}'),
                out.contains('\u{fe0f}'),
                "base and selector must survive together: {out:?}"
            );
        }
        // The same for a Wide symbol that used to be charged one column.
        for max in 0..14usize {
            let out = truncate_end("emoji ✅ name", max);
            assert!(display_width(&out) <= max, "{out:?} exceeds {max}");
        }
    }

    #[test]
    fn filter_haystack_is_lowercased_and_includes_id() {
        let s = &sample()[0];
        let h = s.filter_haystack();
        assert!(h.contains("bt/reg-update"));
        assert!(h.contains("/home/dev/projects/shared/foundation"));
        assert!(h.contains("1c45d64f"));
        assert_eq!(h, h.to_lowercase());
        // interactive row has no short id, and must not panic
        assert!(!sample()[3].filter_haystack().is_empty());
    }

    /// `claude agents --json` emits a THIRD state value beyond working/done:
    /// a session halted by `claude stop` reports `state: "stopped"`. It must not
    /// fall into `Unknown`, which renders as a purple `?` under Idle.
    #[test]
    fn stopped_state_is_modelled_and_groups_as_completed() {
        let raw = r#"[{
            "id": "a2b509dd",
            "sessionId": "a2b509dd-0000-0000-0000-000000000000",
            "cwd": "/home/dev",
            "kind": "background",
            "startedAt": 1787640000000,
            "name": "halted probe",
            "state": "stopped"
        }]"#;
        let parsed = parse_sessions(raw).expect("parse").sessions;
        assert_eq!(parsed.len(), 1);
        let s = &parsed[0];
        assert_eq!(s.state, Some(State::Stopped));
        assert_eq!(s.group(), Group::Completed);
        // A stopped session is still openable: `claude attach` resumes it.
        assert!(s.is_attachable());
    }

    // ── Provider model (§12.3) ───────────────────────────────────────────────

    #[test]
    fn the_claude_parser_never_imports_provider_metadata() {
        let json = r#"[{"sessionId":"uuid-a","id":"abcdef01","cwd":"/tmp","name":"n",
            "provider":"codex","codex":{"runtime":"active"},"state":"unloaded"}]"#;
        let parsed = parse_sessions(json).expect("valid Claude payload");
        assert!(parsed.is_complete());
        assert_eq!(parsed.sessions[0].provider, Provider::Claude);
        assert_eq!(parsed.sessions[0].codex, None);
        // Unloaded belongs to the Codex mapping, not to Claude's vocabulary.
        assert_eq!(parsed.sessions[0].state, Some(State::Unknown("unloaded".into())));
        assert!(sample().iter().all(|s| s.provider == Provider::Claude && s.codex.is_none()));
    }

    #[test]
    fn unloaded_stays_in_codex_and_never_has_a_claude_worker() {
        for status in [Status::Idle, Status::Busy, Status::Waiting, Status::Unknown("new".into())] {
            let mut row = sess(Some("12345678"), status, Some(State::Unloaded));
            row.provider = Provider::Codex;
            row.codex = Some(CodexMeta { updated_at: 42, runtime: CodexStatus::NotLoaded });
            assert_eq!(row.group(), Group::Codex);
            for pid in [None, Some(42)] {
                row.pid = pid;
                assert!(!row.has_worker(), "even a corrupt Codex pid is not worker evidence");
            }
        }
        let mut claude = sess(Some("12345678"), Status::Idle, None);
        assert!(!claude.has_worker());
        claude.pid = Some(42);
        assert!(claude.has_worker());
    }

    #[test]
    fn codex_group_precedes_every_state_and_status_rule() {
        for state in [None, Some(State::Working), Some(State::Blocked),
            Some(State::Done), Some(State::Stopped), Some(State::Unloaded),
            Some(State::Unknown("future".into()))]
        {
            for status in [Status::Busy, Status::Idle, Status::Waiting, Status::Unknown("future".into())] {
                let mut row = sess(Some("12345678"), status, state.clone());
                row.provider = Provider::Codex;
                assert_eq!(row.group(), Group::Codex, "{:?} {:?}", row.state, row.status);
            }
        }
    }

    #[test]
    fn codex_rows_sort_by_state_then_creation_time_then_full_id() {
        let states = [
            ("blocked", Status::Waiting, Some(State::Blocked)),
            ("working", Status::Busy, Some(State::Working)),
            ("idle", Status::Idle, None),
            ("unknown", Status::Unknown("systemError".into()), None),
            ("unloaded", Status::Idle, Some(State::Unloaded)),
        ];
        let mut rows = vec![sess(Some("claude"), Status::Idle, Some(State::Done))];
        rows[0].session_id = "claude".into();
        let mut expected = Vec::new();
        for (rank, (label, status, state)) in states.into_iter().enumerate() {
            // Lower-priority states are newer, so age alone gives the WRONG order.
            for (suffix, time) in [("c", 1), ("b", 2), ("a", 2)] {
                let mut row = sess(Some("12345678"), status.clone(), state.clone());
                row.provider = Provider::Codex;
                row.session_id = format!("{label}-{suffix}");
                row.started_at = rank as i64 * 100 + time;
                // Unrecognized active flags retain the Working rank.
                if label == "working" && suffix == "a" { row.status = Status::Unknown("newFlag".into()); }
                // systemError and unknown tags share one rank.
                if label == "unknown" && suffix == "b" { row.status = Status::Unknown("future".into()); }
                rows.push(row);
            }
            expected.extend(["a", "b", "c"].map(|suffix| format!("{label}-{suffix}")));
        }
        expected.insert(0, "claude".into());
        for _ in 0..rows.len() {
            rows.rotate_left(1);
            let view = build_rows(&rows, "", &[]);
            let headers: Vec<_> = view.iter().filter_map(|r| match r {
                Row::Header { group, count } => Some((*group, *count)), _ => None,
            }).collect();
            assert_eq!(headers, [(Group::Completed, 1), (Group::Codex, 15)]);
            let ids: Vec<_> = view.iter().filter_map(|r| match r {
                Row::Session { idx } => Some(rows[*idx].session_id.clone()), _ => None,
            }).collect();
            assert_eq!(ids, expected);
        }
    }

    #[test]
    fn finished_work_and_codex_unloaded_rows_are_always_listed() {
        let mut done = sess(Some("done"), Status::Idle, Some(State::Done));
        done.session_id = "done".into();
        let mut unloaded = sess(Some("unloaded"), Status::Idle, Some(State::Unloaded));
        unloaded.provider = Provider::Codex;
        unloaded.session_id = "unloaded".into();
        let mut idle = sess(Some("idle"), Status::Idle, None);
        idle.provider = Provider::Codex;
        idle.session_id = "idle".into();
        let rows = [done, unloaded, idle];
        assert_eq!(build_rows(&rows, "unloaded", &[]), [
            Row::Header { group: Group::Codex, count: 1 }, Row::Session { idx: 1 },
        ]);
        let view = build_rows(&rows, "", &[]);
        assert_eq!(view, [
            Row::Header { group: Group::Completed, count: 1 }, Row::Session { idx: 0 },
            Row::Spacer, Row::Header { group: Group::Codex, count: 2 },
            Row::Session { idx: 2 }, Row::Session { idx: 1 },
        ]);
    }

    #[test]
    fn codex_addresses_require_uuid_form_not_a_particular_version() {
        for good in [
            "01a0a609-12a6-7abc-8def-0123456789ab",
            "1c45d64f-9bba-4038-8de7-d5f112c92360",
            "01A0A609-12A6-7ABC-8DEF-0123456789AB",
        ] {
            assert!(valid_codex_id(good), "{good}");
        }
        for bad in ["", "01234567", "01a0a60912a67abc8def0123456789ab",
            "01a0a609_12a6-7abc-8def-0123456789ab",
            "01a0a609-12a6-7abc-8def-0123456789ag",
            "01a0a609-12a6-7abc-8def-0123456789ab/"]
        {
            assert!(!valid_codex_id(bad), "{bad}");
        }
    }

}
