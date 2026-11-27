# ccmux — Implementation Spec v1

**AMENDED BY §§11–13:** tabs, default-on Codex sessions and the narrow layout extend the original scope.

Authoritative. Derived from and consistent with `PROBE-FINDINGS.md`; every tmux
mechanism below was additionally re-verified on this machine (tmux 3.4) during
spec authoring. Where this document and an engineer's intuition disagree, this
document wins. Where this document and `PROBE-FINDINGS.md` appear to disagree,
`PROBE-FINDINGS.md` wins — report it instead of improvising.

**Scope of v1:** one tmux session (`ccmux`), one window (`ccmux:cc`), a ratatui
sidebar pinned on the left, Claude Code TUIs in the panes to its right.

---

## 0. Ownership, parallelism, and the day-0 stub commit

**AMENDED BY §12.3:** provider ownership and the Codex/settings module dependencies.

The file split is fixed. Nobody edits a file they do not own.

| File | Owner (lane) | Depends on (in-crate) |
|---|---|---|
| `Cargo.toml`, `src/model.rs` | **Scaffold** | — |
| `src/tmux.rs` | **Tmux** | — |
| `src/agents.rs` | **Agents** | `model`, `tmux` (`sh_quote` only) |
| `src/ui.rs` | **UI** | `app`, `model`, `tmux` (read-only) |
| `src/app.rs`, `src/main.rs` | **Integrator** | `model`, `tmux`, `agents`, `ui` |

In-crate dependency DAG (no cycles; `ui` reads `app`, `app` never imports `ui`):

```
model ─────┐
           ├──> agents ──┐
tmux ──────┤             ├──> app ──> main
   │       └─────────────┘      │
   └────────────────────────────┴──> ui ──> main
```

`tmux` has no in-crate dependencies, so `agents -> tmux` introduces no cycle;
`agents` uses exactly one item from it, `sh_quote`.

**§12 module amendment:** add `src/codex.rs` (depends on `model`) and
`src/settings.rs` (depends on `codex` and `tmux`). `tmux` now consumes
`model::Provider`; `agents` also consumes `codex`; `app` consumes `codex` and
`settings`; `restart` and `main` consume `settings`. These added edges preserve
the acyclic rule: neither `model` nor `codex` imports `tmux`, `agents`, `app`,
or `ui`, and `settings` does not import `app`, `restart`, `main`, or `ui`.

**Day-0 stub commit (Scaffold does this first, before anyone else starts).**
Scaffold commits `Cargo.toml` plus all six `src/*.rs` files containing *exactly*
the public signatures in §3, with `unimplemented!()` bodies and
`#![allow(unused)]` at crate root. From that commit on, `cargo check` succeeds
for everyone, and the four lanes proceed without talking. Changing any signature
in §3 requires a spec amendment, not a local edit.

`Cargo.toml`:

```toml
[package]
name = "ccmux"
version = "0.1.0"
edition = "2024"

[dependencies]
ratatui = "0.29"
crossterm = "0.28"
clap = { version = "4", features = ["derive"] }
chrono = "0.4"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
anyhow = "1"
```

No `dirs` dependency: home directory comes from `std::env::var("HOME")`.
No `unicode-width`: see §6.6 for the truncation rule.

Build check: `cd /home/dev/projects/ccmux && cargo build 2>&1 | tail -40`.

---

## 1. The two binaries in one

One binary, one optional subcommand.

```
ccmux                  # launcher: create-or-attach the `ccmux` tmux session
ccmux sidebar          # the ratatui explorer; runs INSIDE the left pane
```

### 1.1 CLI surface (`src/main.rs`, clap derive)

**AMENDED BY §12.2:** Codex options, precedence, and propagation to child sidebars.
**AMENDED BY §13.3:** `--narrow-below <COLS>` (default 90, `0` off), forwarded in the sidebar argv.

```rust
#[derive(clap::Parser)]
#[command(name = "ccmux", about = "tmux-backed frontend for Claude Code sessions")]
pub struct Cli {
    #[command(subcommand)]
    pub cmd: Option<Cmd>,

    /// tmux session name to create/attach
    #[arg(long, default_value = "ccmux", global = true, value_parser = validate_session_name)]
    pub session: String,

    /// Pinned sidebar width in columns
    #[arg(long, default_value_t = WIDTH_DEFAULT, global = true)]  // 28
    pub width: u16,

    /// Use the light palette (default: dark)
    #[arg(long, global = true)]
    pub light: bool,
}

#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Run the session-explorer sidebar (normally launched by `ccmux` itself)
    Sidebar {
        /// Poll interval for `claude agents --json`, milliseconds
        #[arg(long, default_value_t = 2500)]
        interval: u64,
    },
}

/// Reject anything tmux cannot address: `:` and `.` are tmux target separators.
pub fn validate_session_name(s: &str) -> Result<String, String>;
```

`validate_session_name` accepts `^[A-Za-z0-9_-]{1,64}$` and rejects everything
else with `"session name must match [A-Za-z0-9_-]{1,64}"`.

`--width` is clamped to `20..=120` before use. Values below 20 are accepted at
the CLI and clamped up, so a typo cannot produce an unusable sidebar. The
default is `WIDTH_DEFAULT` (28), the narrowest width whose rows keep the age
rail (§6.4). Every launch from outside the session writes its width — given or
default — to `@ccmux_width`, which every running sidebar re-pins to, so a
plain relaunch after an upgrade moves an existing session to the new default;
`R` keeps whatever width the session has.

### 1.2 Launcher algorithm (`main::run_launcher`)

Exact sequence. Every step is an argv vector to `tmux` — never a shell string.

```
 1. if tmux binary missing (`Command::new("tmux").arg("-V")` fails to spawn):
        eprintln "ccmux: tmux not found on PATH"; exit 1

 2. if tmux::inside_tmux() and tmux::current_session_name() == Some(cli.session):
        println "ccmux: already inside session '<name>'"; exit 0     # no-op, idempotent

 3. exists = tmux::has_session(&cli.session)          # `tmux has-session -t <name>` exit 0/1
                                                      # exit!=0 also covers "no server running"

 4. if !exists:
        a. pane = tmux new-session -d -s <name> -n cc -P -F '#{pane_id}' -- <SIDEBAR_CMD>
        b. tmux set-option -t <name> @ccmux_sidebar <pane>
        c. tmux set-option -t <name> @ccmux_width   <width>
        d. tmux set-option -t <name> @ccmux_map     {"v":1,"panes":{}}
        e. tmux set-option -t <name> status off
        f. tmux set-option -t <name> mouse on
        g. tmux set-option -w -t <pane> @ccmux_tab_sidebar <pane>   # mark tab 1
        h. tmux resize-pane -t <pane> -x <width>

 5. if exists — heal ONCE PER TAB (§11.5). Healing is the launcher's job
    exclusively: a running sidebar never lays out another tab, because that
    would be a second writer of another window's options.
        a. tmux set-option -t <name> @ccmux_width <width>          # first, always
        b. for each window W in tmux::list_tabs(<name>):
             live = W's @ccmux_tab_sidebar names a pane still in W
             i.   live                       -> tmux resize-pane -t <sidebar> -x <width>
             ii.  W is a ccmux tab (a marker is set — the SOLE test) but the
                  sidebar is gone — quit with `q` or crashed:
                      leftmost = pane with the smallest `#{pane_left}` in W
                      pane = tmux split-window -h -b -t <leftmost> -P -F '#{pane_id}' -d -- <SIDEBAR_CMD>
                      tmux set-option -w -t <pane> @ccmux_tab_sidebar <pane>
                      tmux resize-pane -t <pane> -x <width>
             iii. no marker -> LEAVE THE WINDOW COMPLETELY ALONE. It is the
                  operator's own (a bare `prefix-c` inside the ccmux session),
                  or a tab `t` is building right now.
        c. if NO window carried a marker, this session was written
           by a build that had no tabs: fall back to the pre-tabs rule exactly —
           the pane named by the session-scoped `@ccmux_sidebar` if it parses
           and is live (adopt and re-pin it; never split a second one in beside
           it), else the `cc`-named window, else the lowest window — then give
           that window a proper `@ccmux_tab_sidebar` so this path cannot fire
           twice. The marker must be read with `show-options -w -qv` or through
           `list_tabs`'s `_tab_`-prefixed names, NEVER as a format lookup of the
           legacy key: `#{@name}` falls back window -> session -> global, so on
           a legacy session that would report EVERY window as marked and inject
           a sidebar into each of the operator's own windows.

 6. attach:
        if tmux::inside_tmux():  tmux switch-client -t <name>
        else:                    tmux attach-session -t <name>     # replaces our process view
```

`<SIDEBAR_CMD>` is a **shell-command string** (tmux runs it via `/bin/sh -c`),
built with `tmux::sh_quote` (§7):

```
<abs path to current exe> sidebar --session <name> --width <W> [--light]
```

Use `std::env::current_exe()` for the path so a sidebar launched from a
non-`PATH` build still works. Each component is `sh_quote`d and joined with
single spaces.

**Verified properties this relies on** (all re-tested during spec authoring):

- `new-session -P -F '#{pane_id}'` prints the new pane id directly; no
  `list-panes | head -1` dance is needed.
- `-n cc` names the window `cc`, addressable as `<name>:cc`.
- `split-window -h -b -t <pane>` inserts the new pane to the **left** of the
  target and it becomes `pane_index 1`.
- `resize-pane -t <pane> -x <W>` pins the width; on a lone pane it is a
  **no-op returning exit 0**, so it is always safe to call unconditionally.
- `has-session` returns exit 0 when the session exists, exit 1 otherwise.

### 1.3 Sidebar width pinning and re-pinning

**AMENDED BY §13:** in a narrow window the stack replaces the pin; the tick's
step 7 is the layout pass (§13.3), which pins only while the window is wide.

The sidebar width is not maintained by a tmux layout; it is re-asserted.

- After **every** `split-window` issued by ccmux: `resize-pane -t <sidebar> -x <W>`.
- After **every** `kill-pane` issued by ccmux: same.
- On **every poll tick** (§4.2) on which the sidebar is not already at the
  width it should be, and never while its window is zoomed.

The tick re-pin is the important one: it makes the width self-healing against
the user manually splitting or resizing panes with tmux keys, and it is a
proven no-op when the sidebar is the only pane.

**Compare observed state, never a change event.** Do not guard the pin behind
"did the layout change": no flag ccmux sets can see the operator drag a border,
so the width would stop healing. The guard is a reading of `#{pane_width}` for
the pane the pin is about to write, taken from the enumeration the same tick
has just made — a manual resize is a mismatch on the very next tick and heals
exactly as it did when the call was unconditional. What is dropped is only the
`resize-pane` that would have written the width the sidebar already had, which
on an idle sidebar is every tick. A sidebar whose row is missing from the
snapshot pins: an unreadable width is not evidence of a correct one.

**The one exception is a zoomed window** (`#{window_zoomed_flag}`). `<prefix> z`
is the operator asserting a geometry of their own, and on tmux 3.4
`resize-pane` clears the zoom — so an unconditional pin gives the window back
within one tick and the zoom appears to wear off after a few seconds. While the
flag is set, §1.3 and §1.4 both do nothing; the pin is deferred, not abandoned,
and heals a manual resize on the first tick after the zoom is released. The
flag is window-scoped and read from the pane listing the tick already makes, so
a zoom in another tab does not stop this one's pin, and it costs no extra tmux
call.

The width math is skipped along with the write, because a zoomed window reports
the zoomed pane at the full window size and leaves the hidden panes on their
old coordinates — a geometry no layout will be restored to.

Verified sequence (sidebar `%24`, width 34, window 274x76):

```
split-window -h -t %24  → %25 ; resize-pane -t %24 -x 34
   %24 0,0 34x76   %25 35,0 239x76
split-window -h -t %25  → %26 ; resize-pane -t %24 -x 34
   %24 0,0 34x76   %25 35,0 119x76   %26 155,0 119x76
split-window -v -t %26  → %27 ; resize-pane -t %24 -x 34
   %24 0,0 34x76   %25 35,0 119x76   %26 155,0 119x38   %27 155,39 119x37
kill-pane -t %25        ; resize-pane -t %24 -x 34
   %24 0,0 34x76   %26 35,0 239x38   %27 35,39 239x37
```

The sidebar stays leftmost, full height, exactly 34 columns throughout.

**The width is the base width or `w`'s override.** The base is `@ccmux_width`
when set, else `--width`. `w` (§8.1) measures the listed rows once and holds
that number as this sidebar process's override until the next `w`; every pin
and even pass above reads it in place of the base (never below it, so a
relaunch with a wider `--width` still wins), so it heals the same way.
It is not written to `@ccmux_width`, which is session-wide and would widen
every tab's sidebar, and `R` (§8.11) starts the new process at the base.

### 1.4 Spreading the content panes evenly

**AMENDED BY §13.7:** nothing is evened while the window is in the narrow
layout.

`split-window` HALVES its target, so successive `v` presses give progressively
narrower panes: on a 120x40 window with a 34-column sidebar, four of them leave
`34 42 21 20 …`. After a split or a kill — and at **no other time** — ccmux
re-lays the window so the panes it opened share the axis that was split.

- `v` (`SplitDir::Vertical`, tmux `-h`) puts panes side by side, so it divides
  **width**. `s` (`SplitDir::Horizontal`, tmux `-v`) stacks them, so it divides
  **height**. The sidebar spans the window's full height and is never part of a
  height division, only of a width division.
- The sidebar keeps its pinned width. It is never given a share.
- The remainder is spread **one cell per pane**, never piled onto a single
  pane, so no two content panes ever differ by more than one cell: 120 − 34 − 3
  separators = 83 content columns over three panes is `28 + 28 + 27`. This is
  what tmux's own `even-horizontal` does. Remainder-to-one-pane looks the same
  at three panes and absurd at eight, where it would leave seven panes of 9
  columns beside one of 15.
- **Only a clean row or a clean column is evened.** A mix of `v` and `s` builds
  a tree, where "even along the axis" has no single meaning; `select-layout
  tiled` and evening the top-level groups both move panes the operator placed
  on purpose, so a tree is a **no-op**.
- The complete list of no-ops, each leaving the window byte-identical: zero or
  one content pane; a ragged tree; a split whose direction did not produce the
  matching shape; a window with too few columns or rows to give every pane a
  cell; a sidebar that is not the full-height left edge; a window whose pane
  list disagrees with the order the panes are seen in (below); an `x` that
  killed a pane in **another tab**, which leaves that tab's geometry alone,
  because only the process whose own window lost a pane evens anything; and
  degraded mode.
- **Never on the poll tick.** The mouse is on; evening on a timer would undo a
  border the operator dragged, every 2.5 seconds. The two verbs that made the
  layout uneven are the only ones that even it.
- **Never through a zoom**, for the reason in §1.3: `select-layout` clears
  `#{window_zoomed_flag}` exactly as `resize-pane` does. A split un-zooms the
  window before ccmux looks, so `v` and `s` still even; a kill does not, so
  closing one pane no longer un-zooms another.

The geometry is written as ONE tmux layout string through `select-layout`,
not as a sequence of `resize-pane` calls. A sequence works — right to left,
twice, because one pass does not settle — but it only *converges* to a fixed
point. A layout string *is* one: it states every cell's size and position
absolutely, so re-applying it changes nothing, and the sidebar cell is written
at exactly the width §1.3 is about to re-assert, which makes the per-tick pin a
no-op instead of a fight.

**tmux binds cells to panes positionally, and the pane ids in a layout string
are cosmetic.** `layout_parse` hands the parsed leaves to the window's pane list
in order and discards the id it read from each one — verified on 3.4, where a
string carrying the ids `3,2,1` was accepted with no pane moving and read back
renumbered `0,1,2,3`. So the cell order ccmux emits (the sidebar, then the
content along the axis) must BE the pane-list order that `#{pane_index}`
reports, or panes would swap places and the sidebar itself would land in a
content cell. Every window ccmux can build already satisfies that; it is
checked anyway, and a window that fails the check is one more no-op.

Verified on tmux 3.4 (120x40 window, sidebar pinned to 34):

```
v v v v     34 85 / 34 42 42 / 34 28 28 27 / 34 21 21 20 20   (widths)
x           34 28 28 27
5 ticks     34 28 28 27   (unchanged)

v s s s s   40 40 / 40 20 19 / 40 13 13 12 / 40 10 9 9 9 / 40 8 7 7 7 7  (heights)
x           40 10 9 9 9
5 ticks     40 10 9 9 9   (unchanged)

v v s       sidebar 34 | 42 | 42 over (20, 19)  — a tree, left exactly as built
```

Measured through `act_open`, the deterministic `split_anchor` placement. From
the third `v` on, the keypress asks which pane to split first (§8.4); the
evening that follows the split is the same.

The first number of each heights row is the sidebar, which spans the window's
full height throughout and is never given a share of it.

---

## 2. Blast-radius rules (non-negotiable)

**AMENDED BY §§12.1, 12.8:** Codex ownership, pane closing, and restart exclusions.

These exist because tmux silently defaults an omitted or empty `-t` to the
*caller's current pane*. During spec authoring an empty `-t` variable caused
three stray panes to be created in an unrelated live session. That class of bug
must be impossible by construction.

**R1 — every mutating tmux call takes a mandatory, validated target.**
No function in `tmux.rs` that mutates state may accept an `Option<PaneId>` or a
`&str` target. Targets are `PaneId` (a newtype that can only be constructed by
`PaneId::parse`, which enforces `^%\d+$`) or a `&SessionName`-shaped `&str`
already validated by `validate_session_name`. An empty or malformed target is a
`TmuxError::BadTarget`, never a call.

**R2 — mutating calls are scoped to the ccmux session.**
Before `split-window`, `kill-pane`, `resize-pane`, `set-option`, `select-pane`,
or `respawn-pane`, the target pane must be confirmed to belong to `cli.session`.
`tmux::assert_in_session(&PaneId, &str)` performs this check and every mutating
helper calls it. A pane in `agents`, `dev`, or any other session is never
mutated.

**R3 — pane enumeration uses `-s`, never `-a`.**
`tmux list-panes -t <session> -s -F ...` lists only that session's panes.
`list-panes -a` lists the whole server, including the user's own work. `-a` is
permitted **nowhere**: `list_panes_in_session` is the only pane enumeration in
the program, so ccmux never so much as sees a pane outside its own session. The
one read-only exception this rule used to carve out — the discovery walk that
located an interactive Claude session living outside ccmux — went with §5.4.

**R4 — ccmux never issues `claude stop`/`kill` without passing §8.2's
confirmation gate**, and never issues them at all for a session it did not
resolve from the current poll.

**AMENDED BY §§12.1, 12.8:** Codex adds one separately gated mutation,
`thread/archive`, after two presses, local pane/state checks, and a fresh
server status read. It never weakens the Claude confirmation gate.

---

## 3. Module boundaries and exact signatures

Signatures below are authoritative. Bodies are the owner's business.

### 3.1 `src/model.rs` — owner: Scaffold

**AMENDED BY §12.3:** provider identity, Codex metadata, Unloaded, and the
five-variant Group surface. Codex grouping and state-rank sorting supersede
the four-group signatures/rules below for Codex rows; Claude rules remain.

Pure data + parsing + grouping + formatting. No IO, no process spawning, no
tmux, no ratatui. Fully unit-testable.

**Exports:**

```rust
use serde::Deserialize;

// ── Enums ───────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Background,
    Interactive,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Busy,
    Idle,
    /// Stopped at a permission prompt or a question, waiting on the OPERATOR.
    Waiting,
    /// Forward-compatibility: CLI versions churn; unknown strings are preserved.
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Working,
    Done,
    /// Halted by `claude stop`; the conversation is kept and `claude attach`
    /// resumes it. Finished-and-not-running, so it groups with Done.
    Stopped,
    /// Running but waiting on the operator. Groups FIRST, above Working.
    Blocked,
    Unknown(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Blocked = 0,
    Working = 1,
    Idle = 2,
    Completed = 3,
}

impl Group {
    pub fn title(self) -> &'static str;      // "Blocked" | "Working" | "Idle" | "Completed"
    pub fn all() -> [Group; 4];              // [Blocked, Working, Idle, Completed]
    pub fn next(self) -> Group;              // Blocked->Working->Idle->Completed->Blocked
    pub fn prev(self) -> Group;
}

// ── Session ─────────────────────────────────────────────────────────────────

/// One row from `claude agents --json`. Field names mirror the CLI's JSON
/// exactly. Identity is `session_id` and nothing else: the CLI's `pid` is
/// UNSTABLE across attach/detach, and with the /proc ancestry walk gone
/// nothing reads it, so it is no longer carried.
#[derive(Debug, Clone)]
pub struct Session {
    /// 8-hex short id. `None` for `kind == Interactive`.
    pub id: Option<String>,
    /// UUID. Stable. THE primary key everywhere in ccmux.
    pub session_id: String,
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
    pub fn key(&self) -> &str;

    /// Grouping rule, mirroring the stock fleet view. Resolved top-down:
    ///   Some(Done) | Some(Stopped)    -> Group::Completed
    ///   Some(Blocked)                 -> Group::Blocked
    ///   status == Waiting             -> Group::Blocked
    ///   Some(Working)                 -> Group::Working
    ///   None | Some(Unknown(_))       -> Busy => Working, otherwise => Idle
    /// Interactive sessions have no `state`, so they fall through to the
    /// status rule and never land in Completed.
    ///
    /// TERMINAL STATES ARE MATCHED FIRST, both ways round. `Done`/`Stopped`
    /// outrank `Waiting` because a finished session is waiting on nobody, and
    /// `done` rows do carry a `status` of their own in the live payload. Below
    /// them `Waiting` reaches Blocked from ANY state, not just an absent or
    /// unmodelled one: the likeliest next CLI rename leaves a parked session
    /// reading `state: "working", status: "waiting"`, and honouring `Waiting`
    /// only under `None | Unknown` would file exactly that row under Working.
    ///
    /// THIS IS THE ONLY BLOCKED RULE. `ui::status_glyph` calls this function
    /// rather than re-deriving the verdict from `state`/`status`; the two were
    /// written separately once and disagreed on `working` + `waiting`, drawing
    /// the `▲` that means "answer me" under the Working heading.
    pub fn group(&self) -> Group;

    /// True when `id.is_some()`. Gates `attach` / `stop` / `logs`.
    pub fn is_attachable(&self) -> bool;

    /// Lowercased haystack for `/` filtering: name + " " + cwd + " " + short id.
    pub fn filter_haystack(&self) -> String;
}

// ── Parsing ─────────────────────────────────────────────────────────────────

#[derive(Debug)]
pub enum ParseError {
    /// serde_json failed; carries a truncated excerpt of the offending input.
    Json { msg: String, excerpt: String },
    /// Top-level JSON was not an array.
    NotAnArray,
}

impl std::fmt::Display for ParseError {}
impl std::error::Error for ParseError {}

/// Parse the whole `claude agents --json` payload.
/// Rows missing `sessionId`, `name`, or `cwd` are SKIPPED, not fatal — a single
/// malformed row must never blank the sidebar. Unknown extra keys are ignored.
/// Returns rows in the order the CLI emitted them; ordering is imposed later.
pub fn parse_sessions(json: &str) -> Result<Vec<Session>, ParseError>;

// ── Rows: the display model shared by app.rs and ui.rs ──────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    Header { group: Group, count: usize },
    /// Index into the `&[Session]` slice that was passed to `build_rows`.
    Session { idx: usize },
}

/// Build the flat render list: for each group in Blocked, Working, Idle,
/// Completed order, emit a `Header` (only if the group has >=1 matching session) followed
/// by its `Session` rows.
///
/// Filtering: case-insensitive substring of `filter` against
/// `Session::filter_haystack()`. An empty `filter` matches everything.
/// `show_completed == false` omits the Completed group entirely.
///
/// Within a group, sessions sort by `started_at` DESCENDING (newest first),
/// tie-broken by `session_id` ASCENDING so the order is total and stable.
pub fn build_rows(sessions: &[Session], filter: &str, show_completed: bool) -> Vec<Row>;

// ── Formatting helpers (pure; used by ui.rs) ────────────────────────────────

/// Relative age. `now_ms` is epoch ms (chrono::Utc::now().timestamp_millis()).
///   < 60s      -> "12s"
///   < 60m      -> "2m"
///   < 24h      -> "17h"
///   otherwise  -> "3d"
/// Negative or future timestamps clamp to "0s". Never returns >5 chars.
pub fn format_age(started_at_ms: i64, now_ms: i64) -> String;

/// `home` is `std::env::var("HOME").ok()`, passed in so this stays pure.
/// 1. Replace a leading `home` with `~`.
/// 2. If the result fits `max`, return it.
/// 3. Otherwise drop leading path components, replacing them with `…/`, until
///    it fits, always keeping at least the final component.
/// 4. If the final component alone exceeds `max`, end-truncate it with `…`.
/// Returns a string of at most `max` chars. `max == 0` returns "".
pub fn shorten_cwd(cwd: &str, home: Option<&str>, max: usize) -> String;

/// End-truncate to `max` CHARS, appending '…' when truncation occurred.
/// `max == 0` -> ""; `max == 1` on an over-long input -> "…".
pub fn truncate_end(s: &str, max: usize) -> String;
```

**Consumes:** nothing in-crate.

### 3.2 `src/tmux.rs` — owner: Tmux

**AMENDED BY §12.9:** conditional PaneMap versions and compatible hidden-op providers.

Every tmux interaction in the program. No ratatui, no `claude`, no knowledge of `model::Session`. The pane map stores
session ids as opaque strings so this module stays decoupled.

**Exports:**

```rust
use std::collections::BTreeMap;

pub const WINDOW_NAME: &str = "cc";
pub const OPT_MAP: &str = "@ccmux_map";
pub const OPT_SIDEBAR: &str = "@ccmux_sidebar";
pub const OPT_WIDTH: &str = "@ccmux_width";
pub const OPT_HIDDEN: &str = "@ccmux_hidden";

// Per-window (per-tab) options — see §11. New NAMES, not reused ones: a
// `#{@name}` format lookup falls back window -> session -> global, so a legacy
// SESSION value under a reused name would be reported as every window's value.
pub const OPT_TAB_SIDEBAR: &str = "@ccmux_tab_sidebar";
pub const OPT_TAB_MAP: &str = "@ccmux_tab_map";
pub const OPT_TAB_HIDDEN: &str = "@ccmux_tab_hidden";

// PANE-scoped, and the only ccmux option ccmux does not write: the attach
// pane's own command line sets it on the way out (§3.3), and ccmux only reads
// it, through `PANE_FMT`. A pane option because it must die with the pane and
// must not inherit — a value on a window would make every pane in it read as
// detached.
pub const OPT_PANE_DETACHED: &str = "@ccmux_detached";
// §8.4's picker: a candidate's label (PANE-scoped, set only while a pick is up)
// and the window-level border options it displaced (WINDOW-scoped, JSON).
pub const OPT_PANE_PICK: &str = "@ccmux_pick";
pub const OPT_PICK_SAVED: &str = "@ccmux_pick_saved";
pub const EMPTY_MAP_JSON: &str = r#"{"v":1,"panes":{}}"#;

/// A validated tmux window id in `@N` form. An IDENTITY, never a target: no
/// function in the crate renders one into a `-t` argument (§2, §11.4).
pub struct WindowId(String);
impl WindowId {
    pub fn parse(s: &str) -> Option<WindowId>;   // ^@\d+$
    pub fn as_str(&self) -> &str;
    pub fn num(&self) -> u64;                    // NUMERIC: "@9" < "@10"
}

// ── Errors ──────────────────────────────────────────────────────────────────

#[derive(Debug)]
pub enum TmuxError {
    /// `tmux` could not be spawned at all.
    NotFound(String),
    /// tmux ran and exited non-zero; carries trimmed stderr.
    Cmd { args: Vec<String>, code: i32, stderr: String },
    /// A target failed validation, or a pane is outside the ccmux session.
    BadTarget(String),
    /// tmux output did not match the requested `-F` format.
    Parse(String),
}

impl std::fmt::Display for TmuxError {}
impl std::error::Error for TmuxError {}

// ── PaneId: the only way to name a pane ─────────────────────────────────────

/// A validated tmux pane id in `%N` form. Stable across window/pane
/// renumbering (PROBE-FINDINGS §4). The ONLY accepted pane target type.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PaneId(String);

impl PaneId {
    /// Accepts `^%\d+$` only. Everything else -> None.
    pub fn parse(s: &str) -> Option<PaneId>;
    pub fn as_str(&self) -> &str;
}

impl std::fmt::Display for PaneId {}

// ── Pane facts ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct PaneInfo {
    pub id: PaneId,
    pub index: u32,
    pub left: u16,
    pub top: u16,
    pub width: u16,
    pub height: u16,
    pub active: bool,
    pub window_index: u32,
    /// `#{window_active}` — is this pane's window this SESSION's current one?
    pub window_active: bool,
    /// `#{session_attached}` — clients attached to THIS session; 0 = nobody.
    pub session_clients: u32,
    /// `#{window_active_clients}` — clients rendering this window, from
    /// whichever session. `None` on a tmux that does not know the format.
    pub window_viewers: Option<u32>,
    /// `#{@ccmux_detached} == "1"` — this pane HAD a ccmux attach and no longer
    /// does. A LATCH, written and cleared by the PANE (§3.3) and never by
    /// ccmux, which only reads it. False for every pane ccmux did not create,
    /// and on a tmux with no pane options.
    pub detached: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitDir {
    /// vim `:vsplit` — side by side. tmux flag `-h`.
    Vertical,
    /// vim `:split` — stacked. tmux flag `-v`.
    Horizontal,
}

impl SplitDir {
    /// Vertical => "-h", Horizontal => "-v". Named explicitly because vim and
    /// tmux use opposite words for the same geometry.
    pub fn tmux_flag(self) -> &'static str;
}

// ── Raw runner ──────────────────────────────────────────────────────────────

/// The ONLY place `std::process::Command::new("tmux")` appears.
/// Always argv; never `sh -c`; never a formatted shell string.
pub fn tmux(args: &[&str]) -> Result<String, TmuxError>;

/// Convenience: true when `tmux(args)` returned Ok.
pub fn tmux_ok(args: &[&str]) -> bool;

// ── Environment probes ──────────────────────────────────────────────────────

/// `std::env::var("TMUX").is_ok()`
pub fn inside_tmux() -> bool;

/// `tmux display-message -p '#{session_name}'`; None when not inside tmux.
pub fn current_session_name() -> Option<String>;

/// `tmux has-session -t <session>` — exit 0 => true. A dead server also
/// yields exit != 0, which correctly reads as "does not exist".
pub fn has_session(session: &str) -> bool;

/// `tmux -V` spawns successfully.
pub fn server_available() -> bool;

// ── Session lifecycle (launcher only) ───────────────────────────────────────

/// `tmux new-session -d -s <session> -n cc -P -F '#{pane_id}' -- <sidebar_cmd>`
/// `sidebar_cmd` is a shell-command string already built with `sh_quote`.
/// Returns the sidebar pane id.
pub fn create_session(session: &str, sidebar_cmd: &str) -> Result<PaneId, TmuxError>;

/// Applies the ccmux session options: `status off`, `mouse on`,
/// `@ccmux_sidebar`, `@ccmux_width`, and an empty `@ccmux_map`.
pub fn configure_session(session: &str, sidebar: &PaneId, width: u16) -> Result<(), TmuxError>;

/// `switch-client -t` when inside tmux, else `attach-session -t`.
/// On the attach path this replaces the current terminal view and normally
/// does not return until the client detaches.
pub fn attach_or_switch(session: &str) -> Result<(), TmuxError>;

// ── Pane enumeration and mutation ───────────────────────────────────────────

/// `tmux list-panes -t <session> -s -F '<FMT>'` — session-scoped (R3), and the
/// ONLY pane enumeration in the program. ccmux never lists the server.
/// FMT = "#{pane_id}\t#{pane_index}\t#{pane_left}\t#{pane_top}\t\
///        #{pane_width}\t#{pane_height}\t#{pane_active}\t#{window_index}\t\
///        #{window_id}\t#{window_active}\t#{session_attached}\t\
///        #{window_active_clients}"
/// `#{window_id}` is not a duplicate of `#{window_index}`: the index shifts
/// under `renumber-windows`, the id never does, and everything that must
/// survive a tick is keyed by the id.
/// The last three are the VISIBILITY fields §4.2's poll gate reads. They ride
/// along in this listing because it already runs every tick: tmux answers all
/// of them locally, in the process ccmux was going to spawn anyway.
/// `#{window_active}` is per-window — 1 only for the session's current window.
/// `#{session_attached}` is per-session — the attached-client count of THIS
/// session. `#{window_active_clients}` counts the clients rendering this
/// window across every session it is linked into, which is the only one of
/// the three that is right under a grouped session (§4.2). `app` reads all
/// three off its OWN pane's row; an old tmux expands the last to the empty
/// string, which parses as `None` and falls back to the other two.

/// R2 gate. Err(BadTarget) when `pane` is absent from `session`.
pub fn assert_in_session(pane: &PaneId, session: &str) -> Result<(), TmuxError>;

/// `tmux split-window <dir.tmux_flag()> -t <target> -P -F '#{pane_id}' -d -- <shell_cmd>`
/// `-d` keeps focus in the sidebar so the operator can keep driving the list.
/// Calls `assert_in_session(target, session)` first. Returns the new pane id.
pub fn split(
    session: &str,
    target: &PaneId,
    dir: SplitDir,
    shell_cmd: &str,
) -> Result<PaneId, TmuxError>;

/// Insert a pane to the LEFT of `target` (`split-window -h -b`). Used only to
/// heal a missing sidebar.
pub fn split_left_of(
    session: &str,
    target: &PaneId,
    shell_cmd: &str,
) -> Result<PaneId, TmuxError>;

/// `tmux kill-pane -t <pane>`. R2-gated. SAFE with respect to Claude sessions:
/// PROBE-FINDINGS §3 proves the agent survives.
pub fn kill_pane(session: &str, pane: &PaneId) -> Result<(), TmuxError>;

/// `tmux select-pane -t <pane>`. R2-gated.
pub fn select_pane(session: &str, pane: &PaneId) -> Result<(), TmuxError>;

/// `tmux resize-pane -t <pane> -x <cols>`. R2-gated.
/// Verified no-op (exit 0) when `pane` is the window's only pane.
pub fn resize_pane_width(session: &str, pane: &PaneId, cols: u16) -> Result<(), TmuxError>;

/// `resize_pane_width` with errors swallowed. Call this on every tick and after
/// every split/kill (§1.3).
pub fn pin_sidebar(session: &str, sidebar: &PaneId, cols: u16);

/// tmux's own layout checksum (`layout_checksum` in layout-custom.c).
pub fn layout_checksum(layout: &str) -> u16;

/// The geometry the non-sidebar panes of one window form (§1.4). Only `Row`
/// and `Column` divide along a single axis; a tree is `Ragged` and is a no-op.
pub enum ContentShape { Row, Column, Ragged }

/// Classify one WINDOW-SCOPED pane slice against its sidebar.
pub fn content_shape(panes: &[PaneInfo], sidebar: &PaneId) -> ContentShape;

/// `total` cells over `n` panes, the remainder spread ONE CELL PER PANE so no
/// two differ by more than a cell. None below one each.
pub fn even_shares(total: u16, n: usize) -> Option<Vec<u16>>;

/// The `<checksum>,<layout>` string that spreads one window's content panes
/// evenly (§1.4). `sidebar_cols` MUST be the width `pin_sidebar` will assert.
/// `want` is the shape the pressed key produced, or None on the kill path.
/// None for every no-op in §1.4's list, including a pane list whose order
/// disagrees with the order the panes are seen in — tmux binds layout cells to
/// panes positionally, so emitting them in any other order would permute the
/// window.
pub fn even_layout(
    panes: &[PaneInfo],
    sidebar: &PaneId,
    sidebar_cols: u16,
    want: Option<ContentShape>,
) -> Option<String>;

/// `tmux select-layout -t <pane> <checksum,layout>`. R2-gated, pane-addressed
/// (never a `WindowId`), and refuses anything that is not a checksummed layout
/// string — a layout NAME like `tiled` cannot get through this door.
pub fn apply_layout(session: &str, target: &PaneId, layout: &str) -> Result<(), TmuxError>;

/// Leftmost pane by `#{pane_left}`, tie-broken by lowest `pane_index`.
pub fn leftmost_pane(panes: &[PaneInfo]) -> Option<PaneId>;

/// Rightmost pane by `#{pane_left}` EXCLUDING `sidebar`. None when the sidebar
/// is alone in the window.
pub fn rightmost_pane_excluding(panes: &[PaneInfo], sidebar: &PaneId) -> Option<PaneId>;

// ── User options (map persistence) ──────────────────────────────────────────

/// `tmux show-options -t <session> -qv <key>`.
/// The `-q` is MANDATORY: without it an unset user option exits 1 with
/// "invalid option". With it: empty stdout, exit 0. Returns None for empty.
pub fn get_user_option(session: &str, key: &str) -> Option<String>;

/// `tmux set-option -t <session> <key> <value>` as argv, so `value` needs no
/// escaping whatsoever — JSON with quotes and backslashes round-trips verbatim
/// (verified).
pub fn set_user_option(session: &str, key: &str, value: &str) -> Result<(), TmuxError>;

// ── The pane map ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PaneEntry {
    /// `model::Session::session_id` (UUID). Opaque to this module.
    pub session_id: String,
    /// 8-hex short id when known; empty when the session had none.
    #[serde(default)]
    pub short_id: String,
    /// Name at open time, for display when the session has vanished from polls.
    #[serde(default)]
    pub name: String,
    /// epoch ms
    #[serde(default)]
    pub opened_at: i64,
}

/// Serialized into `@ccmux_map`. Lives and dies with the tmux session.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PaneMap {
    /// Schema version. Current = 1. A different value is treated as an empty map.
    pub v: u32,
    /// pane_id ("%25") -> entry. BTreeMap so serialization is deterministic and
    /// "did it change" comparisons are byte-stable.
    pub panes: BTreeMap<String, PaneEntry>,
}

impl PaneMap {
    pub fn new() -> Self;                                  // v = 1, empty
    pub fn get(&self, pane: &PaneId) -> Option<&PaneEntry>;
    pub fn insert(&mut self, pane: &PaneId, entry: PaneEntry);
    pub fn remove(&mut self, pane: &PaneId);
    /// First pane currently mapped to `session_id`, lowest pane id first.
    pub fn pane_for_session(&self, session_id: &str) -> Option<PaneId>;
    /// All panes mapped to `session_id`, ascending. Double-attach is legal
    /// (PROBE-FINDINGS §3), so this may return more than one.
    pub fn panes_for_session(&self, session_id: &str) -> Vec<PaneId>;

    /// Drop entries whose pane id is not in `live`. Entries whose *Claude
    /// session* has vanished are KEPT as long as the pane exists, and so are
    /// entries for a pane that has DETACHED (§5.3): the pane is
    /// still on screen, still one ccmux opened, and must remain closable with
    /// `x`. What stops claiming it is `App::open`, not this.
    /// Returns true when anything was removed.
    pub fn reconcile(&mut self, live: &[PaneInfo]) -> bool;
}

/// Read the LEGACY session-scoped `@ccmux_map`. Any failure (unset, empty, bad
/// JSON, `v != 1`) yields `PaneMap::new()` — never an error. Only the one-time
/// migration reads it now; the live map is `@ccmux_tab_map`, per window.
pub fn load_map(session: &str) -> PaneMap;

// ── Tabs: per-window state (§11) ────────────────────────────────────────────

/// Everything one tab persists, plus its identity.
pub struct TabInfo {
    pub window: WindowId,
    pub index: u32,
    pub sidebar: Option<PaneId>,
    pub map: PaneMap,
    pub hidden: HiddenLog,
    /// `@ccmux_tab_unread`, the seventh `list-windows` field (§11.6). Absent
    /// or unparsable reads as empty; the first six fields alone make a tab.
    pub unread: UnreadLog,
}

/// `tmux list-windows -t '=<session>:' -F …` — the whole cross-tab picture and
/// the session-scoped `@ccmux_width`, in ONE invocation. It REPLACES the
/// per-tick `show-options @ccmux_width`, so the cross-tab picture is free.
/// A window whose fields are absent, malformed, or version-mismatched yields
/// the empty value, never an error.
pub fn list_tabs(session: &str) -> Result<(Vec<TabInfo>, Option<u16>), TmuxError>;

/// `tmux new-window -d -t '=<session>:' -n cc -P -F … -- <first_cmd>`.
/// The target is built by `session_target` ALONE — there is no parameter
/// through which a window target can be passed (§11.4).
pub fn new_tab(session: &str, first_cmd: &str) -> Result<(WindowId, u32, PaneId), TmuxError>;

/// Record `pane` as its own window's sidebar. R2-gated on `pane`.
pub fn set_tab_sidebar(session: &str, pane: &PaneId) -> Result<(), TmuxError>;

/// Write this window's `@ccmux_tab_map` / `@ccmux_tab_hidden`, addressed
/// through the writing process's own sidebar pane. R2-gated, and skipped when
/// the identical value was last written for that (option, session, window).
pub fn save_tab_map(session: &str, pane: &PaneId, window: &WindowId, map: &PaneMap)
    -> Result<(), TmuxError>;
pub fn save_tab_hidden(session: &str, pane: &PaneId, window: &WindowId, log: &HiddenLog)
    -> Result<(), TmuxError>;
/// `@ccmux_tab_unread` (§11.6), on the same terms.
pub fn save_tab_unread(session: &str, pane: &PaneId, window: &WindowId, log: &UnreadLog)
    -> Result<(), TmuxError>;

/// The ONE write into a window this process does not own: `t` seeds the new
/// tab's map through the Claude pane BEFORE that tab's sidebar exists.
/// Deliberately uncached (§11.2).
pub fn write_tab_map_uncached(session: &str, pane: &PaneId, map: &PaneMap)
    -> Result<(), TmuxError>;

// ── The `v` / `s` pane picker (§8.4) ────────────────────────────────────────

/// Save `anchor`'s window-level border options, turn the border line on, and
/// put each label on its pane. R2-gated against one enumeration; every pane
/// must be in the anchor's window.
pub fn show_pick_labels(session: &str, anchor: &PaneId, labels: &[(char, PaneId)])
    -> Result<(), TmuxError>;
/// Unset every label in `window` and on each of `labelled` still in the
/// session, and restore exactly what `show_pick_labels` saved, through any
/// live pane of `window`. Also the startup heal (`labelled` empty). The
/// `WindowId` only filters one `list-panes -s`; every `-t` is a pane from it.
pub fn clear_pick_labels(session: &str, window: &WindowId, labelled: &[PaneId])
    -> Result<(), TmuxError>;

// ── The dismissal log (§11.3) ───────────────────────────────────────────────

/// One dismissal (`add: true`) or restoration (`add: false`), stamped so every
/// reader orders it identically.
pub struct HiddenOp { pub id: String, pub add: bool, pub seq: u64, pub org: u64 }

/// One window's fragment of a shared op log. `V` is the schema version and
/// the log's kind: a fragment whose `v != V` reads as empty.
pub struct OpLog<const V: u32> { pub v: u32, pub ops: Vec<HiddenOp> }
pub type HiddenLog = OpLog<2>; // the dismissal log
pub type UnreadLog = OpLog<3>; // the unread log (§11.6)
impl<const V: u32> OpLog<V> {
    pub fn new() -> Self;
    pub fn push(&mut self, op: HiddenOp) -> bool;   // idempotent, capped
    pub fn max_seq(&self) -> u64;
    pub fn forget<'a, I: IntoIterator<Item = &'a str>>(&mut self, ids: I) -> bool;
}

/// Fold every fragment into the shared dismissed set: a last-writer-wins
/// register per id, keyed by the total order `(seq, org)`. Ordered by winning
/// stamp ascending, which is `HiddenSet`'s existing "oldest first" contract.
pub fn fold_hidden<'a, I: IntoIterator<Item = &'a HiddenLog>>(frags: I) -> HiddenSet;

/// Garbage-collect one's OWN fragment against what the others already carry.
pub fn prune_hidden_log(mine: &mut HiddenLog, others: &[&HiddenLog]) -> bool;

/// The winning op per id across fragments (the register `fold_hidden` reads).
pub fn fold_winners<'a, const V: u32, I: IntoIterator<Item = &'a OpLog<V>>>(frags: I)
    -> BTreeMap<String, HiddenOp>;
/// The unread set: ids whose winner is an add, with their provider.
pub fn fold_unread<'a, I: IntoIterator<Item = &'a UnreadLog>>(frags: I)
    -> BTreeMap<String, Provider>;
/// `prune_hidden_log` without tombstone GC (§11.6).
pub fn prune_unread_log(mine: &mut UnreadLog, others: &[&UnreadLog]) -> bool;

// ── Shell quoting (§7) ──────────────────────────────────────────────────────

/// POSIX single-quote escaping for the ONE place tmux needs a shell string.
pub fn sh_quote(s: &str) -> String;

/// Join `parts` into a single `sh`-safe command line: `sh_quote` each, join
/// with a single space.
pub fn sh_join(parts: &[&str]) -> String;

```

**Consumes:** nothing in-crate (`serde` derives only).

### 3.3 `src/agents.rs` — owner: Agents

**AMENDED BY §§12.4, 12.7, 12.8:** bounded Codex RPC and provider-aware verb
signatures.

Everything that shells out to `claude`, plus the shell-command templates for
panes. Builds strings; never runs tmux.

**Exports:**

```rust
use crate::model::{ParseError, Session};

#[derive(Debug)]
pub enum AgentsError {
    /// `claude` could not be spawned.
    NotFound(String),
    /// Non-zero exit; carries trimmed stderr and the exit code.
    Cmd { code: i32, stderr: String },
    /// Output was not the expected JSON.
    Parse(ParseError),
    /// Caller asked for a verb that needs a short id on a session without one.
    NotAttachable,
}

impl std::fmt::Display for AgentsError {}
impl std::error::Error for AgentsError {}

/// Resolved once at startup: "claude" unless `CCMUX_CLAUDE_BIN` overrides it.
/// Everything in this module and every pane template uses this value.
pub fn claude_bin() -> String;

// ── Polling ─────────────────────────────────────────────────────────────────

/// `claude agents --json --all`.
/// ALWAYS passes `--all`: without it completed sessions are omitted and the
/// Completed group can never populate. Hiding completed rows is a UI concern
/// (the `a` key), not a fetch concern.
/// Measured cost 0.21s (PROBE-FINDINGS §1).
pub fn poll() -> Result<Vec<Session>, AgentsError>;

// ── Verbs ───────────────────────────────────────────────────────────────────

/// `claude stop <id>` — DESTRUCTIVE. Callers MUST have passed §8.2's
/// confirmation gate, EXCEPT `R`, which has its own (§8.11: a live worker, a
/// resume lined up, and a state that is neither working nor blocked nor already
/// stopped). `id` is the 8-hex short id; a session without one cannot be
/// stopped, so `Session::is_attachable()` must be checked first.
pub fn stop(id: &str) -> Result<(), AgentsError>;

/// `claude respawn <id>` — DESTRUCTIVE and RECOVERABLE: halts the worker and
/// starts a new one on the current binary, in one call, with no terminal
/// anywhere in it. `R`'s paneless population only (§8.11); it CHECKS NOTHING
/// itself — it un-stops a stopped session, interrupts a working one, and kills
/// the session's attach client — so the caller's gates are the whole safety
/// argument. `--all` is never built.
pub fn respawn(id: &str) -> Result<(), AgentsError>;

/// Every session a live `claude attach <id>` process names, ANYWHERE ON THIS
/// MACHINE, from a read-only `/proc/<pid>/cmdline` scan matched on argv[0]'s
/// file name + `attach` + the id. `None` = the scan could not run, which is not
/// the same as finding nobody and must never be read as it (§8.11).
/// NOT §5.4's ancestry walk: no ppid chain, no `list-panes -a`, no pane
/// resolution, and nothing it returns authorises an act — it only refuses.
pub fn attached_ids() -> Option<BTreeSet<String>>;

/// `claude logs <id>`. Output is a RAW ANSI/PTY DUMP including alt-screen setup
/// and cursor moves (PROBE-FINDINGS §2) — always pass it through `strip_ansi`
/// before display. Returns the last `lines` lines after stripping.
pub fn logs(id: &str, lines: usize) -> Result<String, AgentsError>;

/// `claude --bg <task>` executed with `current_dir(cwd)`, returning
/// immediately. Pure argv — `task` and `cwd` never touch a shell.
/// Empty `task` is rejected before the call by app.rs.
///
/// Returns the new session's 8-hex SHORT ID, parsed off the CLI's first line
/// by `parse_backgrounded_id`, or `None` when that line is not the shape this
/// build knows. `None` is not an error: the session was dispatched either way,
/// and the id only ever moves the cursor (§8.6).
pub fn dispatch_background(cwd: &str, task: &str) -> Result<Option<String>, AgentsError>;

/// The 8-hex short id off `claude --bg`'s first line. The real output on
/// 2.1.246 is colourised — `backgrounded \u{b7} \x1b[36me44654bf\x1b[39m` —
/// so the text is taken through `strip_ansi` first, and the token is looked for
/// on the `backgrounded` line ONLY. The lines under it repeat the same id in
/// `claude attach|logs|stop <id>` hints, so an unanchored 8-hex scan lands on
/// the right value today and would just as happily pull one out of a future
/// banner. Anything not of this shape is `None`.
pub fn parse_backgrounded_id(raw: &str) -> Option<String>;

// ── Pane command templates (shell strings; see §7) ──────────────────────────

/// Shell command for a pane that attaches a background session.
///
/// `claude attach` is a raw-mode TUI, so `Ctrl+Z` reaches it as the byte 0x1A
/// and it treats that as DETACH: it EXITS, rc 0, with no signal involved
/// (PROBE-FINDINGS §2). The pane therefore outlives the attach on the
/// operator's most ordinary keypress. It latches `@ccmux_detached`, prints the
/// outcome and the exact command that resumes the session, and PARKS on one
/// `read`: enter (or anything unlisted) re-runs the same attach, `s` `exec`s
/// the operator's login shell over the pane, `q` or EOF leaves with the
/// attach's own rc and lets the pane close. Resume is re-running
/// `claude attach <id>`; it is NOT `fg`, because nothing was stopped. The same
/// line is what §9.4's vanished session leaves on screen.
///
/// THE LATCH IS CLEARED AT THE TOP OF THE LOOP, immediately before the attach,
/// so the invariant is exact: while this wrapper is running its attach, the
/// pane is not latched — however the wrapper got there. It used to be cleared
/// after the `read`, which is the same thing for the operator's enter and wrong
/// for the other way a fresh attach reaches a latched pane: §8.11's `R` stops
/// the agent (latching the pane as its attach exits) and then respawns THIS
/// command into the same pane, and `respawn-pane -k` keeps pane options — so a
/// pane holding a healthy attach was left permanently marked as parked.
/// Measured live before the fix: after an `R` that restarted its agent, `%1`
/// ran `claude attach` normally and `#{@ccmux_detached}` was `1`. `s` still
/// leaves the latch standing forever, because it breaks OUT of the loop — and
/// RE-WRITES it as `shell` on the way out, after `done` and before the `exec`,
/// the one place only `s` reaches. That value still reads as detached to every
/// reader of the latch; it exists for one more, §8.2's delete, which closes a
/// pane parked on a prompt whose resume cannot work and leaves a shell alone.
///
/// Produces exactly this, as ONE line (wrapped here to be read):
///   while :; do
///   [ -n "$TMUX_PANE" ] && tmux set-option -p -u -t "$TMUX_PANE" @ccmux_detached 2>/dev/null;
///   <claude> attach <id>; rc=$?;
///   [ -n "$TMUX_PANE" ] && tmux set-option -p -t "$TMUX_PANE" @ccmux_detached 1 2>/dev/null;
///   printf '\n[ccmux] attach exited (rc=%s). resume: %s attach %s\n' "$rc" <claude> <id>;
///   printf '[ccmux] enter=resume  s=shell  q=close pane: ';
///   read ans || ans=q;
///   case "$ans" in s|S) break;; q|Q) exit "$rc";; esac;
///   done;
///   [ -n "$TMUX_PANE" ] && tmux set-option -p -t "$TMUX_PANE" @ccmux_detached shell 2>/dev/null;
///   printf '\n'; [ -x "${SHELL:-}" ] || SHELL=/bin/sh; exec "$SHELL" -l
///
/// with `<claude>` and `<id>` passed through `sh_quote` — once for the attach,
/// TWICE for the printed copy, because the shell strips one layer handing them
/// to `printf` and the resume line has to survive being pasted back. Both reach
/// `printf` as ARGUMENTS and never inside its format string.
///
/// NOTHING HERE STARTS AN INTERACTIVE SHELL UNASKED, which is why there is a
/// loop rather than a straight `exec`. An interactive shell runs the operator's
/// startup files in a pane whose `$TMUX` names the server ccmux is holding, and
/// a startup file is under no obligation to be careful with it: measured on
/// tmux 3.4, one unconditional `exec "$SHELL" -l` took a throwaway server from
/// 1 session / 2 panes to 3 sessions / 15, restoring a saved workspace over the
/// live ccmux session. ccmux cannot vet startup files, so it hands the pane
/// over only when the operator presses `s` — the same consent as typing `zsh`.
/// This is the only place the question arises: every other pane ccmux creates
/// is created WITH a command. It is also where the blast radius (R1-R4) reaches
/// one step past `assert_in_session`, since a shell ccmux started can name any
/// session it likes through a tmux call ccmux never makes.
///
/// The `set-option` is the LATCH that keeps `@ccmux_tab_map` honest (§5.3).
/// `#{pane_current_command}` cannot serve: tmux reports the pane's FOREGROUND
/// PROCESS GROUP LEADER, and this whole string runs as `$SHELL -c`, which —
/// being non-interactive — never hands the terminal to its child. Verified on
/// tmux 3.4: a pane running `claude attach <id>; …` reports `zsh`, exactly as
/// the shell that replaces it does; only an `exec`ed command is visible.
/// `-t "$TMUX_PANE"` is mandatory — `set-option -p` with no target does NOT
/// fail (rc 0, verified on 3.4); it resolves to the session's ACTIVE pane and
/// would retire that pane's mapping instead. `[ -n "$TMUX_PANE" ]` is what
/// makes an absent pane id mean "no latch"; `2>/dev/null` covers the other
/// case, a tmux too old for pane options.
///
/// The parked prompt, and the shell after it, inherit the pane's cwd; nothing
/// `cd`s (see §5.3).
pub fn attach_pane_cmd(id: &str) -> String;

// ── ANSI ────────────────────────────────────────────────────────────────────

/// Strip CSI (`ESC [ ... final`), OSC (`ESC ] ... BEL | ESC \`), and two-char
/// `ESC <byte>` sequences; drop remaining C0 controls except `\n` and `\t`;
/// normalize `\r\n` and lone `\r` to `\n`. Pure, allocation-only, no regex dep.
pub fn strip_ansi(raw: &str) -> String;
```

**Consumes:** `model::{Session, ParseError}` and `tmux::sh_quote` (the pane
command templates below are the shell boundary of RULE Q2 and must quote through
the same function the launcher uses). Nothing else from `tmux`.

### 3.4 `src/ui.rs` — owner: UI

**PURE RENDERING.** Takes `&App` and a `&mut Frame`, writes cells. It spawns no
process, opens no file, reads no clock beyond what `App` already carries, and
mutates nothing. Any `Command`, `std::fs`, or `&mut App` appearing in this file
is a spec violation.

**Exports:**

```rust
use ratatui::{style::Color, Frame};
use crate::app::App;

/// Gruvbox, matching ~/projects/slurm-tui/src/palette.rs.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub fg: Color,
    pub gray: Color,
    pub dim: Color,
    pub red: Color,
    pub green: Color,
    pub yellow: Color,
    pub blue: Color,
    pub purple: Color,
    pub aqua: Color,
    pub aqua_elsewhere: Color,   // the §6.4 open marker's other-tab ink
    pub orange: Color,
    pub sel_bg: Color,
}

impl Palette {
    pub fn dark() -> Self;
    pub fn light() -> Self;
    pub fn for_app(app: &App) -> Self;   // app.dark ? dark() : light()
}

/// THE entry point. Everything else in this module is private.
pub fn draw(f: &mut Frame, app: &App);

/// Number of session rows the list viewport can show at `total_height`.
/// The single source of truth for viewport arithmetic. `main.rs` calls it once
/// per frame and writes the result into `App::viewport`, so `app.rs` never
/// imports `ui` and the dependency DAG stays acyclic.
/// Returns 0 when the area is degenerate.
pub fn list_viewport_rows(total_height: u16) -> u16;
```

**Consumes:** `app::{App, Mode, Prompt, PromptKind, MsgLevel, LogsView}`,
`model::{Group, Row, Session, Kind, Status, format_age, shorten_cwd, truncate_end}`,
`tmux::PaneId` (for `Display` only).

### 3.5 `src/app.rs` — owner: Integrator

**AMENDED BY §§12.2, 12.5, 12.8:** Codex configuration, independent polls, and routing.

State, event loop body, keymap dispatch, actions. All IO orchestration.

**Exports:**

```rust
use std::time::{Duration, Instant};
use crossterm::event::KeyEvent;
use crate::model::{Row, Session};
use crate::tmux::{PaneId, PaneInfo, PaneMap};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MsgLevel { Info, Warn, Error }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    /// `n` — two fields: 0 = cwd, 1 = task text. The only prompt: `c` and its
    /// `NewInteractive` variant are gone (§8.7).
    NewBackground,
}

#[derive(Debug, Clone)]
pub struct Prompt {
    pub kind: PromptKind,
    /// `NewBackground`: ["<cwd>", "<task>"].
    pub fields: Vec<String>,
    pub focus: usize,
    pub cursor: usize,
}

#[derive(Debug, Clone)]
pub struct LogsView {
    pub title: String,
    pub lines: Vec<String>,
    pub scroll: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Filter,
    Prompt(PromptKind),
    Help,
    Logs,
    /// `v`/`s` labelled two or more panes; the next key picks one (§8.4).
    /// Its state is `App::pick: Option<PanePick>`.
    PickPane,
}

/// What a keypress resolved to. Returned by `App::on_key` so the event loop can
/// tell "redraw" from "quit" without inspecting state, and so the keymap is
/// testable without a terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    Redraw,
    Quit,
}

pub struct App {
    // config
    pub tmux_session: String,
    pub sidebar_width: u16,
    pub interval: Duration,
    pub dark: bool,
    pub home: Option<String>,

    // data
    pub sessions: Vec<Session>,
    pub rows: Vec<Row>,
    pub now_ms: i64,

    // selection: `selected` indexes `rows` and ALWAYS points at Row::Session
    // (or equals rows.len() when the list is empty). `selected_key` is the
    // session_id under the cursor; it is what survives a re-sort or regroup.
    pub selected: usize,
    pub selected_key: Option<String>,
    pub scroll: usize,
    /// Session rows the list can currently show. Written by `main.rs` every
    /// frame from `ui::list_viewport_rows(terminal_height)`. `app.rs` reads it
    /// for Ctrl-d/Ctrl-u and scroll clamping but never computes it.
    pub viewport: u16,

    // view state
    pub filter: String,
    pub show_completed: bool,
    pub mode: Mode,
    pub prompt: Option<Prompt>,
    pub logs: Option<LogsView>,
    pub pick: Option<PanePick>,   // `Some` exactly while mode == PickPane (§8.4)
    pub pick_healed: bool,        // the once-per-process heal has run (§8.4)

    // tmux
    pub map: PaneMap,
    pub map_dirty: bool,
    pub sidebar_pane: Option<PaneId>,
    pub panes: Vec<PaneInfo>,
    /// True when running outside tmux: list/filter/refresh/logs work, every
    /// pane verb refuses with a message (§9.5).
    pub degraded: bool,

    // messaging + health
    pub message: Option<(String, MsgLevel)>,
    pub msg_deadline: Option<Instant>,
    pub poll_error: Option<String>,
    pub fail_streak: u32,
    pub last_poll: Instant,

    // the poll gate (§4.2). `last_poll` times the TICK; these time the
    // `claude agents` spawn, which is the only part of a tick that is gated.
    pub last_agents: Instant,
    pub idle_streak: u32,
    pub payload_fp: Option<u64>,
    pub force_poll: bool,
    pub was_watched: bool,
    pub quiesced: bool,
    /// Did the last `list_panes_in_session` succeed? The gate's reader, and
    /// only the gate's: every other reader of `panes` wants the last good
    /// answer, while a stale row is no evidence at all about who is looking.
    pub panes_fresh: bool,

    pub should_quit: bool,
}

impl App {
    /// Does no IO beyond `env::var("HOME")` and `tmux::inside_tmux()`.
    pub fn new(tmux_session: String, sidebar_width: u16, interval: Duration, dark: bool) -> Self;

    /// One-time startup IO: load `@ccmux_map`, resolve `@ccmux_sidebar`,
    /// set `degraded`. Never fails; failures degrade.
    pub fn init(&mut self);

    /// Called when `last_poll.elapsed() >= tick_interval()`.
    /// Order is fixed:
    ///   1. now_ms = Utc::now().timestamp_millis()
    ///   2. panes = list_panes_in_session(tmux_session)   [skipped when degraded]
    ///   3. map.reconcile(&panes) -> map_dirty |= changed
    ///      3b. observe_watchers: read the visibility fields off my own pane's
    ///      row and open or close the poll gate. AFTER the inventory it reads,
    ///      BEFORE the poll it gates.
    ///   4. agents::poll() -> sessions, MINUS every `kind == Interactive` row
    ///      (on Err: keep last good, bump fail_streak), IF `poll_due()`. The
    ///      exclusion is a display policy and lives in `apply_poll`, not in
    ///      the parser; the decision lives in `poll_step`, which takes the
    ///      fetch as a closure so a skipped poll spawns nothing.
    ///      4c. tick_unread_seen: an unread id whose pane is on screen
    ///      anywhere is read, and a fresh look at a finished row leaves a
    ///      watermark seen (§11.6). AFTER the poll, so a mark minted on this
    ///      tick is judged by this tick's inventory. No tmux call.
    ///   5. rebuild rows, re-anchor selection by selected_key
    ///      5b. tick_pending_jump: settle `n`'s cursor intent against the
    ///      rebuilt rows (§8.6). AFTER the rebuild, because it asks both
    ///      whether the session is listed and whether it has a row.
    ///   6. flush the map if map_dirty, the dismissed set if hidden_dirty,
    ///      and the unread log if unread.dirty
    ///   7. pin_sidebar (unconditional, §1.3)
    ///   8. last_poll = Instant::now()
    /// Only step 4 is gated. Everything else runs every tick (§4.2).
    pub fn tick(&mut self);

    /// The tick cadence: `interval`, flat. No backoff and no gate may slow it
    /// — it is the local work AND the gate's own edge detector (§4.2).
    pub fn tick_interval(&self) -> Duration;

    /// `interval`, or 10s once `fail_streak >= 3`. Applies to the `claude
    /// agents` spawn and to nothing else.
    pub fn fail_interval(&self) -> Duration;

    /// The idle ladder: `interval` until `IDLE_BACKOFF_AT` identical payloads,
    /// then doubling to `IDLE_MAX` (§4.2).
    pub fn idle_interval(&self) -> Duration;

    /// The gap the `claude agents` spawn honours: `max(fail_interval(),
    /// idle_interval())`.
    pub fn agents_interval(&self) -> Duration;

    /// Who can see this sidebar, read off my own pane's row in the inventory
    /// step 2 already took. No tmux call of its own; `Unknown` polls (§4.2).
    pub fn watchers(&self) -> Watchers;

    /// Step 3b: latch the gate, collapse the ladder and owe a forced poll on
    /// the false->true edge of `watchers().polls()`.
    fn observe_watchers(&mut self);

    /// Should THIS tick spawn `claude agents`? `force_poll`, else the gate,
    /// else `last_agents.elapsed() >= agents_interval()`.
    pub fn poll_due(&self) -> bool;

    /// Steps 4 and 4b, with the decision in front of the spawn. `fetch` is a
    /// closure so a skipped poll costs no process. Returns whether it ran.
    pub fn poll_step(
        &mut self,
        fetch: impl FnOnce() -> Result<model::Payload, AgentsError>,
    ) -> bool;

    /// True when a timed message just expired (caller should redraw).
    pub fn check_message_timeout(&mut self) -> bool;

    /// THE keymap. Full dispatch table in §8. Pure with respect to the
    /// terminal: it may shell out, but it never touches stdout.
    pub fn on_key(&mut self, key: KeyEvent) -> Action;

    // ── read-only accessors used by ui.rs ────────────────────────────────────
    pub fn selected_session(&self) -> Option<&Session>;
    /// First live pane STILL SHOWING `session_id`, from the reconciled `map`
    /// and nothing else. The map is ccmux-scoped, so a `Some` result is always
    /// safe to pass to an R2-gated mutation. A pane whose attach has exited is
    /// NOT one (`OpenPane::attached`).
    pub fn pane_of(&self, session_id: &str) -> Option<PaneId>;
    /// `pane_of`, plus the detached case: the pane `x` closes. ccmux opened it,
    /// so ccmux must still be able to close it even once nothing about the row
    /// says "open".
    pub fn pane_of_any(&self, session_id: &str) -> Option<PaneId>;
    /// `#{pane_index}` of `pane`, for the sidebar's pane badge.
    pub fn pane_index_of(&self, pane: &PaneId) -> Option<u32>;
    /// `pane_of(session_id).is_some()`. Drives the §6.4 open marker.
    pub fn is_open(&self, session_id: &str) -> bool;

    // ── selection ────────────────────────────────────────────────────────────
    pub fn select_next(&mut self);
    pub fn select_prev(&mut self);
    pub fn select_first(&mut self);
    pub fn select_last(&mut self);
    pub fn select_half_page(&mut self, down: bool);
    /// Move to the first session row of the next (or previous) non-empty group.
    pub fn cycle_group(&mut self, forward: bool);
    /// Re-point `selected` at `selected_key` after `rows` changed; falls back to
    /// the nearest valid session row, then to the first one.
    pub fn reanchor_selection(&mut self);
    pub fn clamp_scroll(&mut self);

    // ── verbs (each is one keymap entry's whole effect) ──────────────────────
    pub fn act_open(&mut self, dir: crate::tmux::SplitDir);
    pub fn act_enter(&mut self);
    pub fn act_close_pane(&mut self);
    pub fn act_open_logs(&mut self);
    pub fn act_force_refresh(&mut self);
    pub fn act_submit_prompt(&mut self);

    // ── messaging ────────────────────────────────────────────────────────────
    /// Shows `text` in the footer for 4s.
    pub fn flash(&mut self, text: impl Into<String>, level: MsgLevel);
}
```

**Consumes:** `model`, `tmux`, `agents`.

### 3.6 `src/main.rs` — owner: Integrator

```rust
mod agents;
mod app;
mod model;
mod tmux;
mod ui;

fn main() -> anyhow::Result<()>;

/// §1.2. Never enters raw mode.
fn run_launcher(cli: &Cli) -> anyhow::Result<()>;

/// Raw mode + alternate screen + the event loop; teardown runs on every exit
/// path including a panic-free error return.
fn run_sidebar(cli: &Cli, interval_ms: u64) -> anyhow::Result<()>;

fn event_loop(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    app: &mut app::App,
) -> anyhow::Result<()>;
```

**Consumes:** everything.

---

## 4. The event loop

### 4.1 Structure (mirrors `~/projects/slurm-tui/src/main.rs`)

```
enable_raw_mode; EnterAlternateScreen; Terminal::new
app.init()
loop {
    if app.check_message_timeout() { needs_draw = true }

    if app.last_poll.elapsed() >= app.tick_interval() {
        app.tick();
        needs_draw = true;
    }

    app.viewport = ui::list_viewport_rows(terminal.size()?.height);
    app.clamp_scroll();

    if needs_draw { terminal.draw(|f| ui::draw(f, app))?; needs_draw = false }

    if event::poll(Duration::from_millis(120))? {
        match event::read()? {
            Event::Key(k) if k.kind == KeyEventKind::Press => match app.on_key(k) {
                Action::Quit   => break,
                Action::Redraw => needs_draw = true,
                Action::None   => {}
            },
            Event::FocusGained => if app.on_focus_gained() == Action::Redraw { needs_draw = true },
            Event::Resize(..) => needs_draw = true,
            _ => {}
        }
    }
}
disable_raw_mode; LeaveAlternateScreen; terminal.show_cursor()
```

`KeyEventKind::Press` filtering is mandatory — without it, Windows-style
key-repeat/release events double every keystroke.

**Focus-in jump.** The sidebar enables focus change reporting
(`EnableFocusChange`; tmux forwards it with `focus-events on`). On
`FocusGained`, `App::on_focus_gained` reads and unsets the PANE option
`@ccmux_jump_from` on its own pane (`tmux::take_jump_from`, R2-gated). The
operator's tmux binding sets it to `#{pane_id}` of the pane the key was pressed
in, BEFORE its `select-pane`, so the value is in place when focus-in arrives.
`select_pane_row` resolves that pane through this window's map and moves the
cursor to its session's row — Normal mode only, visible rows only, closing a
`Ctrl+X` arm the move crosses as a key move would. No value means no move, so
a mouse click, a window switch, or the terminal regaining OS focus never
disturbs the cursor. ccmux writes the option itself in one case: when `Enter`
jumps to a pane in ANOTHER tab, or `t` opens a tab, it sets the option on that
tab's sidebar (resolved from the pane's live window, never from the map that
lists it) to the pane it went to. For `Enter` it then selects that sidebar
before the agent pane, so the sidebar gets a real focus-in and moves at once;
the tmux last-pane of that window becomes the sidebar. As a fallback, and for
`t`'s new sidebar, which gets no focus-in, the tick also takes a value it sees
on its own pane row in the `list-panes` inventory (`PANE_FMT` carries
`#{@ccmux_jump_from}`) and moves the cursor the same way. A jump within the sidebar's own window
writes nothing. The map lookup falls back to other tabs' maps for
a pane moved into this window, and the move cancels `n`'s pending jump. A
`drain_pending_input` that discards a `FocusGained` reports it, and its caller
still runs `on_focus_gained`. `restore_terminal` disables the reporting again.

### 4.2 Polling policy — pinned, so nobody invents a thread

**AMENDED BY §12.5:** per-provider backoff, Codex's whole-poll budget, and
its startup-only gate exception; all other forces still outrank the gate.

**Polling is synchronous, on the event-loop thread. No threads, no channels, no
async runtime.** `claude agents --json` costs 0.21s (PROBE-FINDINGS §1); the
default interval is 2500 ms; `event::poll` uses a 120 ms slice. Worst-case input
latency is therefore ~210 ms once every 2.5 s, which is acceptable and is
exactly how `slurm-tui` behaves. Do not "improve" this into a background thread
in v1 — it would require making `PaneMap` and `App` `Send`, and it is not the
bottleneck.

Backoff: after `fail_streak >= 3`, `fail_interval()` returns 10 s. The first
success resets `fail_streak` to 0 and the interval with it. **AMENDED:** the
backoff is the SPAWN's, not the tick's. `tick_interval()` is `interval`, flat.
Only a successful poll clears `fail_streak` and a shut gate takes no poll, so a
backoff on the tick would latch on a quiesced sidebar and slow the very edge
detector that is supposed to un-quiesce it — along with the §1.3 pin and the
pane reconcile — for a `claude` that was never being retried.

`r` (force refresh) also re-asserts the layout — see §1.3 and §1.4; that half
runs from the key binding, never from `act_force_refresh`, which the post-verb
refreshes share. It sets `force_poll = true` and
`last_poll = Instant::now() - tick_interval()` so the next loop iteration
polls immediately; it does **not** call `tick()` inline.

#### The poll gate — no spawn with nobody watching

**AMENDED.** A poll costs a whole `claude` process, and although the listing
itself is local, every invocation dials out. Spawning one for a pane no human
can see buys nothing. So the poll is gated on facts tmux answers locally, in
the `list-panes` `tick` already runs:

- `#{window_active_clients}` — how many clients are rendering THIS window,
  counted across every session the window is linked into. This is the
  authoritative field.
- `#{session_attached}` — the attached-client count of THIS session, and
  `#{window_active}` — true only for this session's current window. Together
  they are the FALLBACK, for a tmux that does not know the field above.

All three ride along in `PANE_FMT`, so the gate costs **no extra process**.
`App::watchers()` reads them off this process's OWN pane row and returns:

| `watchers()` | meaning | polls? |
| --- | --- | --- |
| `Onscreen` | a client is rendering my window | yes |
| `OtherTab` | my session has clients, none rendering my window | no |
| `Detached` | nothing rendering my window, no client on my session | no |
| `Unknown` | enumeration failed, no own pane, or it is not in the listing | **yes** |

**The pair alone is not enough, and this is why the viewer count leads.**
`#{session_attached}` counts only clients whose session is mine, so a GROUPED
session (`tmux new-session -t ccmux`) — which is how tmux lets two clients sit
on different windows of one window list — leaves my row reading
`wact=1 sattach=0` while the operator is looking straight at the sidebar
(verified on 3.4). Gating on that quiesces a fully visible sidebar, and
stably: nothing is changing, so no visibility edge ever fires to undo it.
`#{window_active_clients}` is `1` in exactly that state. When it is absent the
pair still decides, which is what shipped before.

`Unknown` polls. The gate closes only on positive evidence that nobody is
looking — degraded mode, a sidebar outside tmux, an unset `$TMUX_PANE` and a
failed enumeration all keep today's behaviour exactly. A **failed enumeration**
means `panes_fresh == false`, not "the last inventory happens to lack my row":
`refresh_panes` deliberately keeps the previous `panes` on an error, because
the map, `pane_of` and the open list all want the last good answer, and a
stale row read as visibility evidence is how a background tab whose session
was renamed out from under it could latch the gate shut forever. The gate is
the one reader that must have a FRESH answer or none.

**Only step 4 of `tick` is gated.** Steps 1-3 and 5-8 — the clock, the pane
inventory, the visibility read, the row rebuild, the option flush, the §1.3
pin — run every `tick_interval()` whatever the gate says, and `tick_interval()`
carries neither the gate nor the failure backoff. They are two tmux reads on a
unix socket and cost no network, and keeping them on the fast cadence is what
makes the sidebar notice the operator coming back within one interval rather
than one backoff.

A skipped poll is **not** a failed poll. Nothing about it touches `poll_error`,
`fail_streak` or the §9.1 red indicator, and `reconcile_hidden` never runs, so
no dismissal ages toward being dropped on the strength of a poll never taken
(§5.6's debounce counts consecutive COMPLETE polls; a skip is not a poll).
What the operator does see is the header dot going hollow-dim (§6.2): tmux
replays the last frame a pane drew when you switch back to its tab, so the
frame you land on says the list was paused, one tick before the forced poll
refreshes it.

#### Idle backoff — a still fleet is polled less

`apply_poll` hashes every field of every listed session (`model::Session`
derives `Hash`) and compares it against the previous payload. `idle_streak`
counts consecutive identical payloads, and `idle_interval()` widens with it:

```
idle_streak      0  1  2  3   4    5     6     7+
idle_interval  2.5 2.5 2.5 2.5  5s   10s   20s   30s      (at --interval 2500)
```

`IDLE_BACKOFF_AT = 4` so a fleet that just changed keeps being watched closely
for a moment; `IDLE_MAX = 30s`. Ages (`2m`) are deliberately NOT in the hash —
they are recomputed from `now_ms` on every draw, which still happens every
tick, so a widened poll interval never freezes the clock on screen.

`agents_interval()` is `max(fail_interval(), idle_interval())`: a failing CLI
and a still fleet cannot talk each other into polling faster. A forced poll
outranks both, so coming back to a tab that quiesced mid-backoff still
refreshes on the next tick.

The ladder collapses to `interval` at once on **any** of:

- an observed change in the payload,
- any keypress (`on_key`'s first statement) — a human at the keyboard is the
  strongest evidence the sidebar is being read; it does not force a poll,
  which would put a `claude` spawn behind every `j`,
- the transition back to `Onscreen`, which also owes an immediate poll,
- `r` and every post-verb refresh, via `force_poll`.

A failed poll resets it too: an `Err` says nothing about whether the fleet is
still, and `fail_interval` owns the cadence from there.

#### Why not a shared cross-instance poll

Rejected deliberately. A cache in a `@ccmux_*` user option would need every
tab to write the same function of ground truth for the option to have one
author (§11's rule), and a payload keyed on time is not that — plus the
payload could approach the ~16 KB option ceiling §5.5 already bounds `hidden`
against. Visibility gating gets the same result without a second writer: with
N tabs, at most one is `Onscreen`, so N-1 of them are already silent.

---

## 5. The session → pane map

**AMENDED BY §§12.7, 12.9:** conditional map versions and Codex launch-target identity.

PROBE-FINDINGS §4 is decisive: a pane's cmdline does not identify the session it
displays (panes opened from the stock fleet view all read `claude agents`).
ccmux therefore owns the mapping.

### 5.1 Key and shape

Keyed on tmux `#{pane_id}` in `%N` form — stable across window and pane
renumbering, unlike `session:window.pane`. Never keyed on `pid` (unstable across
attach/detach) and never on `pane_index` (renumbers on kill).

Values are keyed back to `model::Session::session_id` (UUID, stable), not to the
8-hex `id` — the short id is stored only as a convenience for `stop`/`logs`.

```json
{"v":1,"panes":{"%25":{"session_id":"1c45d64f-9bba-4038-8de7-d5f112c92360","short_id":"1c45d64f","name":"bt/reg-update","opened_at":1787640000000}}}
```

### 5.2 Persistence: a tmux session user option

**AMENDED BY §11.** The live map is `@ccmux_tab_map`, a WINDOW option, one per
tab, each written by exactly one process. The session-scoped `@ccmux_map`
described below is still written once at session creation and re-written to the
empty value by the one-time migration, because `main::run_launcher`'s ownership
guard reads its presence to prove the session is ccmux's — but it is no longer
updated after that. Everything else in this section (the shape, the `-qv` rule,
the ~16 KB ceiling, reconciliation) applies unchanged to the per-window copies.

Stored in `@ccmux_map` on the tmux session:

```
write:  tmux set-option   -t <session> @ccmux_map <json>
read:   tmux show-options -t <session> -qv @ccmux_map
```

Chosen because the map's correct lifetime is *exactly* the tmux session's
lifetime — panes and their map die together, so a stale on-disk file can never
resurrect a mapping for a reused pane id. The sidebar can be killed with `q` and
relaunched by re-running `ccmux`, and it recovers the map intact.

Two verified properties this depends on:

- **`set-option` takes the JSON as an argv element**, so quotes and backslashes
  round-trip byte-for-byte with no escaping. Verified: writing
  `{"%1":{"session_id":"abc-123","name":"a b\"c"}}` read back identically.
- **`show-options` needs `-q`.** Without it, an unset user option exits 1 with
  `invalid option: @ccmux_map`. With `-qv`, unset yields empty stdout and exit 0.

Written back only when `map_dirty` is set, and `save_map` compares the freshly
serialized string against the last written value before issuing the tmux call.
`BTreeMap` makes that comparison deterministic. This keeps a steady-state tick
at exactly two tmux calls (`list-panes`, `resize-pane`).

### 5.3 Reconciliation, every tick

```
1. live = tmux::list_panes_in_session(app.tmux_session)     // -s scope (R3)
2. changed = app.map.reconcile(&live)
      // drop every entry whose pane id is absent from `live`
      // KEEP entries whose Claude session is gone but whose pane still exists,
      //   and entries for a pane that has DETACHED: both are on
      //   screen, both are panes ccmux opened, and the operator must still be
      //   able to close them with `x`.
3. app.map_dirty |= changed
      // also, before step 2 and after every successful Claude poll:
      // `relink_maps` re-keys any Claude entry whose short id the poll now
      // lists under a different session_id. `/clear` in an attached pane keeps
      // the short id that pane's `claude attach <short_id>` runs but starts a
      // new UUID; without this the row loses its pane. Other tabs' copies are
      // relinked in memory only; each sidebar writes back its own map. The
      // poll also carries the old -> new id (same short id, previous poll vs
      // this one) to `selected_key` and to a dismissal (`carry_renames`).
4. app.panes = live
5. if app.sidebar_pane is absent from `live`:
      app.sidebar_pane = tmux::get_user_option(session, "@ccmux_sidebar")
                            .and_then(|s| PaneId::parse(&s))
                            .filter(|p| live.iter().any(|i| &i.id == p))
      // still None => the sidebar is somehow unmapped; pin_sidebar becomes a
      // no-op and split anchoring falls back to leftmost_pane. Never fatal.
```

**MAPPED BUT NOT ATTACHED.** A pane in the map whose `PaneInfo::detached` is
true had a ccmux attach and no longer has one: `claude attach` exited and §3.3's
pane command parked the pane on its resume prompt, or handed it to the
operator's shell from there. The map entry stays —
ccmux opened that pane, `x` is the only way ccmux can close what ccmux opened,
and `reconcile` still drops only DEAD panes. What stops is every claim built on
the entry: `App::rebuild_open` marks it `attached: false`, so `is_open`'s `▌`
(§6.4), the tab badge, `Enter`'s jump (§8.4) and `R`'s licence to respawn
(§8.11) all pass it by, while `App::pane_of_any` — `x`, and only `x` — still
finds it.

ATTACHED OUTRANKS EVERYTHING when `rebuild_open` resolves a session that has
more than one mapped pane — ahead of "in my tab" and ahead of §5.5's numeric
tie-break. Detaching and pressing `Enter` produces exactly that: the shell you
left and the fresh attach beside it, both mapped, with the shell the older and
therefore lower-numbered pane. A detached pane represents the session only when
no attached one does, and then only so `x` can still reach it.

ONLY THE PANE MAY CLEAR THE LATCH. §3.3's resume path unsets the option before
re-running the attach, and it is entitled to: the id it is about to re-attach is
the one baked into its own command string. So a pane detached and resumed in
place is `attached` again on the next tick, with its marker, its badge,
`Enter`'s jump and `R` all restored.

ccmux never clears it from the outside, and could not. A pane the operator
reattaches BY HAND — from the `s` shell, say — stays detached. tmux would report
it as `#{pane_current_command} == claude`, and PROBE-FINDINGS §4 is exactly why
that is not evidence: a pane's command never identifies WHICH session it is
showing, so re-claiming on a process name could hand the row a pane attached to
something else entirely — or a plain `claude` the operator started — and would
silently re-arm `R` on a pane the operator is now driving by hand. `Enter` opens
a fresh pane instead, which is legal (PROBE §3) and cannot mis-attribute
anything.

**Where the prompt and the shell start.** In the pane's own cwd; §3.3 never
`cd`s. That is the directory the operator launched ccmux from (tmux's split
inherits it) and it certainly exists. The session's cwd is deliberately not used: `restart::plan`
rebuilds the same template from a `PaneEntry` carrying only a short id, so a
landing directory read off `model::Session` would differ depending on whether
the pane came from `v`/`s`/`t` or from `R`; and a background session's real
directory is a `.claude/worktrees/…` checkout the daemon owns, which is not
somewhere to drop an operator while an agent is live in it.

A session appearing in the poll but absent from the map is simply "not open" —
no action. A pane present in `live` but absent from the map is a pane ccmux did
not create (a manual `tmux split-window` by the user, or the sidebar itself);
ccmux leaves it strictly alone: it is never adopted, never killed, and never
retargeted.

### 5.4 Resolving interactive sessions via /proc

**Removed.** ccmux lists only background sessions (§3.5, `apply_poll`), so no
interactive row can be selected and there is nothing to resolve. Gone with it:
the /proc ancestry walk (`ppid_of`, `ancestry`, `resolve_pane_for_pid`), the
server-wide `list-panes -a` enumeration (`list_panes_all`), and
`focus_foreign_pane`. Background sessions are daemon-owned — their pid is not a
descendant of any pane — so the walk had no second use, and its removal is what
lets R2 hold without exception and R3 forbid `-a` outright.

The section number is kept so §5.5 does not move.

### 5.5 Map mutations

| Event | Map change |
|---|---|
| `v` / `s` / `Enter`-opens a background session | insert `{new_pane -> entry}`; `map_dirty = true` |
| `x` closes a pane | `map.remove(pane)`; `map_dirty = true` |
| pane disappears (user killed it, or `claude attach` exited and the pane closed) | dropped by `reconcile` |
| `Ctrl+X` stops a session | no map change; its pane stays until the operator closes it |
| `Ctrl+X` deletes a session (second press) | `claude rm` Ok: every pane mapped to it, in every tab, is killed through `x`'s own path — own-window entries `map.remove(pane)`; `map_dirty = true`; another tab's entry is left to its owner (§8.2) — except a pane whose latch reads `shell`: the operator's shell stays, entry and all, until the shell exits and `reconcile` drops it like any other pane. `claude rm` refused: no map change; the pane stays, showing the refusal |

Double-attach is legal (PROBE-FINDINGS §3), so a session may legitimately map to
several panes — including one per tab. `pane_for_session` returns the one in the
asking sidebar's OWN tab when there is one, and otherwise the lowest-numbered;
`x` closes only that one. Own-tab-first is not a preference: the pane beside a
sidebar is the one its badge calls "here", the one `Enter` must not travel away
from, and the one `x` must kill. Resolving all three to whichever window
happened to draw the lower pane id made a visible row's verbs act on another
tab's pane while the badge said the opposite.

---

## 6. Sidebar rendering spec

`ui.rs` only. Pure. Target width 28–40 columns, the default 28; **must not panic
at any width or height, including 0**.

### 6.1 Vertical layout

```
row 0            header
rows 1..=H-6     list viewport   (headers + session rows, scrollable)
row H-5          separator  '─' × width, dim
rows H-4..=H-2   detail block for the selected session (3 lines)
row H-1          footer
```

Degradation by height, applied in this order:

| Available height | Layout |
|---|---|
| `H >= 12` | full layout above |
| `8 <= H < 12` | drop the separator and the detail block; list takes `1..=H-2` |
| `3 <= H < 8` | header, list, footer only; list is `1..=H-2` |
| `H == 2` | header + list; no footer |
| `H <= 1` | header only |
| `H == 0` or `W == 0` | return immediately, draw nothing |

`list_viewport_rows(total_height)` implements exactly this table and is the only
place the arithmetic lives. `main.rs` calls it once per frame and stores the
result in `App::viewport`; `app.rs` reads that field and never recomputes it.

**Every** height/width derivation uses `saturating_sub`. No `as i32` casts, no
`- 1` on a `u16` that could be 0, no slicing a `Vec` with an unclamped range.

### 6.2 Header (row 0)

```
 ccmux  7 sessions          ●        ← W >= 26
 ccmux  7                   ●        ← 14 <= W < 26
 ccmux                              ← W < 14
```

- `ccmux` in `p.aqua` + `BOLD`.
- Count in `p.gray`. When a filter is active: `4/7` (matching/total).
- Trailing single-cell poll indicator, right-aligned at `W-2`, first match
  wins:
  - `poll_error.is_some()` → `●` in `p.red`
  - `degraded` (outside tmux) → `○` in `p.yellow`
  - `quiesced` (§4.2: nobody is watching, so polling is paused) → `○` in
    `p.dim` — dim and not yellow, because a paused gate is normal operation
    and not a fault
  - healthy → `●` in `p.dim`

### 6.3 Group headers

**AMENDED BY §§12.3, 12.6:** a fifth, last Codex group with a visible-row
count and an aqua chip. Blocked Codex rows stay there; the four groups and
the sample below describe Claude rows.

Rendered only for non-empty groups. The title starts on column 5 — the same
column the session names start on, so it reads as a column heading — and the
count's last cell sits on the rail at column W-1. At W=34:

```
 ── Blocked                     2
 ── Working                     3
 ── Idle                        1
 ── Completed                  12
```

There is no full-width `────────` rule and there are no parentheses: `Row::Spacer`
already separates one group from the next, and the count is a bare number at
every width so `Completed 12` fits where `Completed (12)` did not. The accent
survives as the two-cell `──` chip in columns 2..3 — Blocked `p.yellow`, Working
`p.orange`, Idle `p.blue`, Completed `p.gray` — while the title itself is
`p.gray` BOLD and the count is `p.dim`. Painting the title in the accent put the
Working header at 3.41:1 on the default ground, under the 4.0 floor.

**Blocked is FIRST**, above Working: it is the only group that cannot advance
without a human, so it is the first thing on screen.

At `W < 20` the chip and the padding are dropped and the line is the accent-
coloured `Blocked 2` alone, truncated to W. Header rows are never selectable;
`j`/`k` skip over them.

### 6.4 Session rows — one line each

**AMENDED BY §§12.3, 12.6:** Codex's own group, state glyphs, and Unloaded.
Codex rows use the full name budget without a provider prefix; their glyphs
and name contrast follow state rather than the provider heading. The
glyph/group agreement rule below remains authoritative for Claude.

Fixed-width row, left to right:

```
col 0        open marker          ┐ the 4-column gutter, GUTTER
col 1        tab badge            │
col 2        status glyph         │
col 3        space                ┘
cols 4..     name (flexible, end-truncated)
             right side: [age]
```

**Open marker (col 0)** — this is the distinct mark for "currently open in a
pane" required by the brief:

| Condition | Glyph | Colour |
|---|---|---|
| open in a pane in THIS tab | `▌` | `p.aqua` |
| open in a pane in another tab | `▌` | `p.aqua_elsewhere` |
| not open | ` ` | — |

The shade is read off the col-1 badge — `p.aqua_elsewhere` exactly when the
badge is a digit — and not from a second copy of the window comparison, so the
two gutter columns cannot disagree about where a session is. Both take that one
ink, which keeps `▌5` a single two-cell token.

`aqua_elsewhere` is named for its ROLE, and it is deliberately NOT a second
aqua: it is a gruvbox NEUTRAL, so the two markers separate by HUE — green
against warm grey — and not by depth. Depth was tried and failed. A darker ink
is the only thing a contrast ratio can reward, and at `#1d3a2a` / 10.95:1 the
light theme's marker had gone so far down that it no longer read as a colour at
all; it read as ordinary dark text, having cleared every number and lost the
thing the numbers stood in for.

The tone still inverts with the ground: `#a89984` (fg3) is DARKER than `p.aqua`
on the light theme, where there is no headroom left going lighter (`#427b58` is
already 3.64:1 on `sel_bg`, under the floor), while `#7c6f64` (fg2) is LIGHTER
on the dark theme. A shade-derived name would be wrong in one of the two themes.
Each is the nearest gruvbox neutral that clears the house floor while staying
more prominent than `p.aqua`; one step further and it fails — light fg4
`#7c6f64` is 3.55:1 on the band, and dark fg3 `#bdae93` is 6.77:1 on a ground
where `p.aqua` is already 7.01:1. Both clear 4.0:1 on their own ground AND on
`sel_bg`, since the marker is painted on the band whenever its row is selected:
light 5.74 ground / 4.75 band, dark 8.59 / 6.76.

On the light theme that neutral is byte-identical to `p.dim`. It has to be:
the gruvbox neutrals ARE that theme's text ramp, so a neutral clearing the band
floor has nowhere to stand that is not already a text tier. The cost is a real
one and is not hidden — an UNSELECTED other-tab Completed row paints marker,
badge, name and age in one RGB, and only the glyph shapes separate them. Two
bounds hold it there. The collision must be EXACT or CLEAR, never a few ΔE off
a text tier, which would read as a rendering fault rather than as either a
colour or a tier; and the SELECTED row, the one being read, keeps the marker
off every ink beside it, because the selected name is forced to `p.fg` and the
selected age promotes dim -> gray. Both are asserted in
`the_neutral_marker_never_half_matches_the_text_ramp`.

Separation is held in Lab, at CIE76 ΔE >= 20 (measured 28.8 light, 31.9 dark),
and not as a luminance ratio. That ratio is blind to hue and scores this pair at
1.14:1, and it is the measurement that drove the old marker down into the text
in the first place.

**Tab badge (col 1)** — the tmux window index of the tab the pane showing this
session lives in, inked only when that is NOT the tab being drawn; blank
otherwise, and `+` at ten or more. It takes the same ink as the marker in
col 0 — `p.aqua_elsewhere`, since a digit only ever means "another tab".

A sidebar that cannot resolve its own window shows the digit unconditionally,
and therefore the neutral marker with it. Both are still true: `$TMUX_PANE`
is accepted only when `list-panes -t <session> -s` returned it, so a sidebar
that fails to place itself is one drawn outside every window that listing
covers, and everything open really is a tab away. With no inventory at all the
question does not arise: no window index reaches the row, so col 1 is blank and
the marker keeps `p.aqua` — and in degraded mode there is no marker either,
since `refresh_panes` returns before the stored map is ever adopted.

**Status glyph (col 2)**, derived from `Group` + `Status`:

Resolved top-down; every row is one display column wide.

| Session | Glyph | Colour | Meaning |
|---|---|---|---|
| `state=done` | `✓` | `p.green` | finished on its own |
| `state=stopped` | `■` | `p.gray` | halted by `claude stop`, resumable |
| `group() == Blocked` | `▲` | `p.yellow` | **waiting on YOU** |
| `Status::Unknown` / `State::Unknown` | `?` | `p.purple` | forward-compat |
| Working + Busy | `●` | `p.orange` | actively generating |
| Working + Idle | `◐` | `p.blue` | live, waiting on input |
| Idle group | `○` | `p.gray` | idle |
| Completed | `✓` | `p.green` | done |

The `▲` row DEFERS TO `Session::group` (§3.1) and does not restate its
condition. It restated it once — as `state=blocked or status=waiting`, while
§3.1 honoured `waiting` only under an absent or unmodelled `state` — and the
spec then contradicted itself on `state: "working", status: "waiting"`, which is
exactly what the code did too: the yellow "answer me" mark under the **Working**
heading, out of `Tab`'s reach. One rule, in one place.
`the_blocked_glyph_and_the_blocked_group_never_disagree` sweeps the whole
state x status matrix asserting `▲` appears iff the row is in `Group::Blocked`.

`done`, `stopped` and `blocked` resolve BEFORE the `?` fallback. Each was
`Unknown` once and each time presented the same way — a purple `?` filed under
Idle. An unrecognised value keeps `?` and keeps its group; what makes it loud is
`App::note_drift`, which names it in the footer — and keeps naming it until the
warning has actually been on screen with nothing covering it.

**Unread row ground** — the unread mark. An UNSELECTED row whose turn ended
while nobody was looking (§11.6: the fold of `@ccmux_tab_unread` holds this id,
same provider) is painted on `p.unread_bg` across its full width; it adds no
glyph and moves no column. The tint is pale green (`#e3ecc1` light, `#32361a` dark),
with its name forced to `p.fg` and its age promoted `p.dim` -> `p.gray`, the
same promotions the selected row takes. Every ink such a row can paint clears
4.0:1 on the tint in both palettes (`light_accents_are_readable_and_the_band_is_safe`);
the dark tint is why `p.dim` cannot stay (3.41:1). A SELECTED unread row keeps
`p.sel_bg`, because the band is the cursor, and so shows no mark until the
cursor leaves it. `Ctrl-j`/`Ctrl-k` (§8.1) move the cursor between unread rows;
landing on one is not opening it, so the mark stays.

**Age** — `model::format_age`, right-aligned in the final 4 columns, `p.dim`.

**Selected row** — background `p.sel_bg`, foreground forced to `p.fg`, and the
whole line padded to the full width so the highlight is a solid bar. The glyph
keeps its own colour. No cursor character is drawn; the bar is the cursor.

**Width degradation** (all thresholds on the list area's inner width `W`):

| `W` | Row content |
|---|---|
| `>= 28` | the 4-column gutter (marker + tab badge + glyph) + name + age |
| `20..=27` | the same gutter + name, no age |
| `6..=19` | glyph + name, name truncated to `W-2` |
| `< 6` | glyph only; if `W == 0`, nothing |

The gutter is all-or-nothing at `MARGIN_MIN` (20) and the age appears at
`RAIL_MIN` (28). The 28-column default sits exactly on `RAIL_MIN` — a
compile-time assertion keeps it from falling below — so any narrower
`--width` drops the age; nothing else in the row grid keys off the default.
The badge never
widens the gutter — a tab index of ten or more degrades to `+` rather than
taking a second column and shifting every name on the row.

Name budget is always computed as `W.saturating_sub(fixed_cols)` and passed to
`model::truncate_end`. When the budget is 0 the name is omitted, not panicked on.

### 6.5 Detail block (rows H-4..=H-2)

**AMENDED BY §12.6:** Codex provider/state detail text.

Three lines describing the **selected** session, all `p.gray` except values:

```
 name    prediction analysis ab_1_2_cd
 id      674b1d29  background  busy
 cwd     ~/p/shared/…/price-sanitize
```

- `cwd` uses `model::shorten_cwd(cwd, app.home.as_deref(), W - 7)`: values
  start on column 7 and the margin keeps one, so the budget is 21 columns at
  the 28-column default.
- A session with no short id reads `id      —  background  busy` (§9.7).
- When `<short> <kind>` does not fit beside the status word, the kind word is
  dropped whole — `674b1d29        blocked`, never `674b1d29 bac… blocked`.
  Nearly every listed row is `background`, so the word says least of the
  three; the status word yields next, and the short id never. With an 8-hex
  short id at the 28-column default this applies to every status but `?`; at
  34 the kind fits. A row with no short id keeps its `—` the same way.
- Openness is NOT restated here. The pane-index suffix line 2 used to append
  for an open session is gone: it spent 9 columns repeating what the row's own
  gutter (§6.4) already says at every width the gutter exists — `▌` for open,
  and which tab in both the shade and the digit. `draw_detail` reads no open
  state at all; `p.aqua` appears nowhere in this block.
- Empty selection (no sessions, or all filtered out) renders three blank lines.

### 6.6 Truncation and unicode

Truncation is **char-based** (`chars().take(n)`), not grapheme- or width-based;
`unicode-width` is deliberately not a dependency. Consequence: a name of CJK or
emoji characters can overflow its budget by up to `n` columns, and ratatui clips
it at the pane edge. This is a cosmetic overflow, never a panic, and never a
buffer write outside the `Rect`. Revisit only if real session names make it
visible.

### 6.7 Overlays

All overlays render **inside the sidebar Rect** — ccmux never draws over a
Claude pane.

- **Help (`?`)** — `Mode::Help`. Full-sidebar `Block` titled ` keys `, the §8
  table one binding per line, two columns (`key`, `action`) when the overlay's
  inner width is at least 30 (a sidebar of 32 or more), otherwise `key action`
  on one line each — the form the 28-column default renders, so every binding
  is worded to fit its 26 inner columns whole (`C-x ×2  delete + worktree`). A
  line with a blank key continues the entry above it and hangs under that
  entry's action. Scrolls with `j`/`k` when it overflows.
- **Prompt (`n`)** — `Mode::Prompt`. Block titled ` new background session `.
  One line per field, the focused field prefixed
  `> ` and carrying a reverse-video cursor cell at `prompt.cursor`; unfocused
  fields dim, and an unfocused cwd renders under `shorten_cwd` as the detail
  block's does. The hint line tracks the prompt's state (§8.6):
  `Tab: cwd  ⏎ run  Esc: ✕`, `Tab: complete dir  ⏎ run`, or
  `⏎ create cwd + run`, each whole in the default's 26 inner columns.
- **Filter (`/`)** — no block; the footer becomes the input line: `/` + buffer +
  cursor. The list keeps updating live underneath.
- **Logs (`L`)** — `Mode::Logs`. Full-sidebar block titled with the session name,
  ANSI-stripped text, `j`/`k`/`Ctrl-d`/`Ctrl-u`/`g`/`G` scroll, `q`/`Esc` closes.

### 6.8 Footer (row H-1)

**AMENDED BY §12.6:** independent provider errors and the Codex degraded
marker. For Claude too, including Codex OFF, standing `poll_error` is one
truncated line; the blanket overflow rule below no longer applies to it.
Provider diagnostics use guarded, rate-limited transition flashes and an
explicit-`r` exception; armed warnings and transient messages still wrap.

Priority order — the first applicable wins:

1. `Mode::Filter` → `/<buffer>▏`, `p.yellow`
   `Mode::PickPane` → `pick pane A–C  Esc: ✕`, `p.yellow` — the label range
   and the way out, shortened word by word (`pick A–C  Esc: ✕`, `A–C  Esc: ✕`,
   `A–C`) until it fits, so the range is never what gets cut (§8.4)
2. `Ctrl+X`'s delete window is open → the §8.2 warning in `p.red`. Above the
   message on purpose: it is the line that says what the NEXT keypress does, and
   an unrelated flash must not be able to take it off screen while the verb is
   loaded.
3. `app.message` present → the text, coloured by `MsgLevel`
   (Info `p.green`, Warn `p.yellow`, Error `p.red`), auto-clearing after 4 s
4. `poll_error` present → `agents: <msg>` in `p.red` (truncated to width)
5. otherwise → the hint line in `p.dim`, truncated from the right as needed:
   `⏎ open  v/s split  x close  t tab  d/u hide  C-x stop  n new  ? help`

2–4 share one source (`ui::footer_message`), so the wrap of §6.8's amendment
applies to all three: a line wider than the sidebar takes over the detail block
and wraps rather than clipping.

---

## 7. Shell quoting — the one hard rule

**AMENDED BY §12.7:** quote the Codex wrapper; read the token only inside its pane.

**RULE Q1 — argv everywhere.** Every external command is built with
`std::process::Command::new(prog).args([...])`. ccmux never spawns `sh -c`, never
uses `format!` to build a command line for its own execution, and never passes a
user-controlled string through a shell it controls. Session names, cwds, task
text, ids: all are argv elements. This makes them immune to spaces, quotes,
`$`, backticks, newlines, and `;`.

**RULE Q2 — exactly one shell boundary exists, and it is tmux's.**
tmux's `shell-command` argument (the trailing argument of `new-session` and
`split-window`) is executed by tmux via `/bin/sh -c`. That is the only string in
the program that a shell will parse. It is built solely by
`agents::attach_pane_cmd` and the launcher's sidebar command, and every
interpolated value passes through `tmux::sh_quote`.

```rust
/// POSIX-safe single-quoting.
/// - Empty string -> "''"
/// - Matches ^[A-Za-z0-9_@%+=:,./-]+$ -> returned unchanged (readable panes)
/// - Otherwise -> '\'' + s.replace('\'', "'\\''") + '\''
pub fn sh_quote(s: &str) -> String {
    if s.is_empty() { return "''".into(); }
    if s.bytes().all(|b| b.is_ascii_alphanumeric()
        || b"_@%+=:,./-".contains(&b)) { return s.into(); }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' { out.push_str("'\\''"); } else { out.push(c); }
    }
    out.push('\'');
    out
}
```

Required unit tests (Tmux lane):

```text
input                        expected output
---------------------------  -----------------------------
/home/dev/projects/af        /home/dev/projects/af
<empty string>               ''
my project                   'my project'
it's here                    'it'\''s here'
a;rm -rf /                   'a;rm -rf /'
$(whoami)                    '$(whoami)'
back`tick`                   'back`tick`'
a<LF>b  (embedded newline)   'a<LF>b'      (newline kept inside the quotes)
```

**RULE Q3 — `--` before shell-commands.** Every `new-session` / `split-window`
call places `--` immediately before the shell-command argument, so a command
beginning with `-` can never be re-read as a tmux flag.

**RULE Q4 — no shell for `claude --bg`.** The task text is arbitrary prose and
must never be shell-parsed:
`Command::new(claude_bin()).arg("--bg").arg(task).current_dir(cwd)`.
`claude --bg <prompt>` takes the prompt as a positional argument (verified
against `claude --help`: `--bg, --background  Start the session as a background
agent and return immediately`).

---

## 8. The keymap

**AMENDED BY §12.8:** Codex attach/close/archive behavior and exact remaining
verb refusals.

Vim-native. `KeyEventKind::Press` only. Unbound keys return `Action::None`.

### 8.1 Normal mode

**AMENDED BY §§12.6, 12.8:** Tab/Shift-Tab include the fifth Codex group,
skipping empty groups.

**AMENDED BY §13.5:** in the narrow layout `Enter`, `v`, `s`, `x`, `w` and `r`
behave as §13.5 says, and `z` zooms the stage.

**AMENDMENT — `a` removed.** The Completed-group toggle is gone: the
Completed group and Codex Unloaded rows are always listed, `build_rows`
takes no visibility flag, and `a` is unbound in Normal mode. Only `/` and
`d` hide rows. Earlier passages that describe `a` are history.

| Key | Action | Destructive? |
|---|---|---|
| `j`, `Down` | next session row (skips group headers) | no |
| `k`, `Up` | previous session row (skips group headers) | no |
| `g` | first session row (`gg` also works — the second `g` is idempotent) | no |
| `G` | last session row | no |
| `Ctrl-d` | down half a viewport | no |
| `Ctrl-u` | up half a viewport | no |
| `Tab` | jump to the first row of the next non-empty group | no |
| `BackTab` (`Shift-Tab`) | previous non-empty group | no |
| `Ctrl-j` / `Ctrl-k` | next / previous unread row (§6.4), wrapping; never the current row, so with no other unread row listed it moves nothing | no |
| `Enter` | **open or jump** — §8.3; a pane you have detached from is not a jump target | no |
| `v` | open in a **vertical** split (vim `:vsplit`, side by side, tmux `-h`); with two or more panes beside the sidebar, pick which one to split (§8.4) | no |
| `s` | open in a **horizontal** split (vim `:split`, stacked, tmux `-v`); picks like `v` | no |
| `o` | deliberately unbound since `v` replaced it — pressing it does nothing (§8.4) | no |
| `t` | open in a **new tab** — a window with its own sidebar — and go there (§8.10) | no |
| `x` | close the pane showing a session — the agent keeps running (§8.5) | no |
| `Ctrl-x` | **stop the session**, immediately; again within 2 s **deletes** it and its worktree (§8.2) | **YES** (§8.2) |
| `S` | deliberately unbound — pressing it does nothing, silently (stop is `Ctrl-x`, §8.2) | no |
| `n` | dispatch a new background session with a typed task; the cursor follows it onto its row once it is listed, but it is not opened | no |
| `L` | show `claude logs` for this session (ANSI-stripped) | no |
| `/` | enter filter mode | no |
| `r` | force refresh **and** re-assert the layout (§1.3, §1.4) | no |
| `R` | **restart ccmux in place** — this sidebar, every other tab's sidebar, every ccmux-opened Claude pane, and every agent with a **live worker** that is neither working, blocked nor already stopped, whether or not it has a pane, keeping every window, pane and layout (§8.11) | no |
| `w` | toggle **full width**: widen the sidebar to the narrowest width that shows every listed name whole, measured once at the keypress (capped at `WIDTH_MAX`, never below the base width); again for the base width (§1.3) | no |
| `?` | help overlay | no |
| `q` | quit the sidebar (sessions and panes untouched) | no |
| `Esc` | clear the filter if one is active, otherwise quit (§8.8) | no |

`v` and `s` are named for vim's geometry, and `SplitDir::tmux_flag()` is where
the vim→tmux word inversion is resolved exactly once. `v` = vertical =
side-by-side = `-h`. `s` = horizontal = stacked = `-v`. Do not re-derive this
anywhere else.

### 8.2 Destructive actions and their UX

`Ctrl+X` is the **only** destructive binding in v1. There is no "kill pane
group", no "stop all", no bulk verb. It carries two verbs, one recoverable and
one not:

> `Ctrl+X` — Stop the session; press again within two seconds to delete it.

which is Claude Code's own agent-view shortcut, adopted verbatim. `stop` keeps
the conversation (`Enter` resumes it); `claude rm` deletes the session **and its
git worktree** and cannot be undone (PROBE-FINDINGS §2).

`S` used to be this binding. It is now completely unbound: pressing it does
nothing and says nothing — no flash, no modal, no window.
`s_is_completely_unbound` drives an uppercase `S` through `on_key` and asserts
exactly that, so a keymap change cannot quietly give the old stop key a verb.

**Placement, mandatory:** the `Ctrl+X` arm MUST sit above `key_normal`'s
`_ if ctrl => Action::None` catch-all. Below it the arm compiles, reads
correctly, and never fires. The unit suite drives the binding through `on_key`,
not through the inner function, for exactly this reason.

#### First press

1. No selection → flash `no session selected` (Warn). No window.
2. No short id (`id.is_none()`) → flash `no short id — cannot stop this session`
   (Warn). No window: a session `claude` cannot be told to stop is one it cannot
   be told to delete either (§9.7).
3. Already in `Group::Completed` → nothing to stop. Flash `<label> is already
   stopped` (Info) and open the window anyway: `claude rm` is documented to work
   on already-exited sessions, and the session the PREVIOUS press stopped is
   Completed by the time the window lapses. Refusing here would make the
   just-stopped session undeletable.
4. Otherwise `claude stop <short_id>`.
   - Ok → force a refresh, open the window, flash `stopped <label>` (Info). The
     pane, if any, is **left open** — parked on its resume prompt, which is
     correct for a session that still exists. Closing it is the operator's
     separate `x`, or the second press below.
   - Err → flash `stop failed: <stderr first line>` (Error) and open **no**
     window. The escalation is only ever an escalation of a stop that happened.

Opening the window CAPTURES `session_id`, `short_id` and `name`, and stamps
`at` **after** `claude stop` returns — the operator's two seconds must not be
spent inside the shell-out.

#### Second press, inside `CX_WINDOW` (2 s)

- The cursor must still be on the captured `session_id`. This is the only check
  that reads the live selection, and it reads it to REFUSE, never to retarget:
  what would be deleted is always the capture. If the cursor has moved, the
  window closes, nothing is stopped, nothing is deleted, and the flash names
  which of the two things happened: `moved off <label> — nothing deleted` (Warn)
  when the captured row is still on screen, and `<label> left the list —
  nothing deleted` (Warn) when it is not. Re-arming on the new row was
  rejected: with the Completed group hidden (`a`), a stopped row leaves the list
  and the cursor falls to a neighbour, so re-arming would stop an innocent agent
  on two deliberate presses.

  Two things make the row leave the list under a still cursor, and the operator
  can act on both once the flash distinguishes them: `a` hiding the Completed
  group, and a `/` filter that matches the WORKTREE path — `claude stop` reverts
  a session's reported `cwd` from `.claude/worktrees/<name>` to the parent
  directory, so the forced refresh behind the first press drops the row out of a
  filter written against the worktree. The escalation is then unreachable in one
  gesture, by design and failing safe. The capability is not lost: clear the
  filter (or press `a`) and press `Ctrl+X` twice on the stopped row — a first
  press on a Completed row arms without stopping anything (§8.2, below).
- The press SCHEDULES the delete; it does not run it (see the settle below).
- Before `claude rm`, the CAPTURED short id is re-validated against
  `app.sessions`. Absent → flash `session <id> is gone — not deleted` (Warn).
- Ok → **close every pane ccmux has the captured `session_id` open in**, in
  every tab, a pane the wrapper has already parked (`@ccmux_detached` = `1`)
  for it included. The session is gone, so the prompt such a pane parks on
  (`enter=resume  s=shell  q=close pane`) offers a resume that cannot work,
  and leaving it meant the operator pressing `q` in a pane with nothing to
  show — the pane this step exists for. **A pane the operator answered `s` in
  is not closed.** The wrapper re-wrote its latch as `shell` on the way into
  the operator's shell (§3.3), `PaneInfo::shell` carries that back, and
  `panes_showing` drops any pane whose inventory row says so: the kill exists
  for a prompt whose resume cannot work, and a shell is not a prompt — it may
  hold a foreground job, or a hand-attached OTHER session (measured: both died
  with the pane before this rule). It stays mapped, as every live pane does;
  the operator closes it as they would any shell, and `x` still reaches it
  while a row does. The set is
  `union(every map's panes_for_session) ∩ live panes − shell panes`, read the
  way `rebuild_open` reads (`App::panes_showing`), after one `refresh_panes`,
  because the settle runs from the tick and the inventory can be a
  `tick_interval` old. Each pane goes through `kill_owned_pane`, the ONE kill
  path in the crate and the one `x` uses (§8.5): a sidebar is skipped and not
  counted, the kill is R2-gated on a validated `PaneId`, an own-window entry is
  `map.remove`d and the map dirtied, another tab's entry is left to its owner.
  `settle_after_kill` then runs once — refresh, map flush, `even_content` only
  if MY window lost a pane, pin. A pane tmux refuses to kill is left on screen
  for `x`. Degraded mode closes nothing and touches no tmux.

  The rm comes FIRST, then the kills, never the other way round: `rm` is what
  makes the attach exit, so by the time it returns the wrapper is parked and
  killing it is clean — and a refused rm reaches no kill at all, so a pane
  showing a session that still exists is never destroyed on the strength of a
  delete that did not happen.

  Then flash `deleted <label> + worktree` (Warn), with ` · closed N panes`
  (`· closed 1 pane` for one) appended when anything closed, and force a
  refresh. With the count the line is ~50 columns, so at the default width
  it wraps through §6.8's overflow path like the arm hint does. The
  `cx_last_press` re-stamp below stays LAST: the kills are one more blocking
  shell-out on this path.
- Err → flash `delete failed: <first line>` (Error). The line comes from stderr,
  or from **stdout when stderr is blank**: `claude rm` refuses to delete a
  worktree holding unpushed commits or uncommitted changes, and it prints that
  refusal on stdout while exiting 1 (PROBE-FINDINGS §2). Reading stderr alone
  renders `delete failed: exit 1` and drops the sentence that says the work is
  safe. This is the ONE case where a failure is good news, so it must be
  legible. **No pane is touched**: it still shows a live or parked session and
  the refusal text, and killing it would hide the one line that says the work
  is safe.

A press after the window has lapsed is a FIRST press again: it stops, it never
deletes.

#### Mis-fire defence

Moving off `S` removed the paste and prose exposure — no run of text produces a
Ctrl chord, and Normal mode discards pastes (§8.9). Two ways the chord can still
arrive without a human meaning it twice remain, and both are closed:

- **A buffered burst.** Every press stamps `cx_last_press` — on ENTRY, and
  AGAIN when the handler returns — and a press within `CX_MIN_GAP` (750 ms) of
  that stamp acts on nothing. A burst of any length therefore performs exactly
  one stop.

  The re-stamp on the way out is load-bearing, not belt-and-braces. A first
  press shells out to `claude stop` (~0.66 s) and then to `claude agents --json`
  (~0.19 s), and the UI is frozen for all of it. Stamping only on entry measured
  the gap between the times two presses were DEQUEUED, not between the
  keystrokes: two `Ctrl+X` events ~100 ms apart were read ~1.1 s apart, cleared
  the bar, and deleted a session and its worktree before the warning had ever
  been drawn. `run_delete` re-stamps for the same reason — `claude rm` plus its
  refresh blocks just as long, from the event-loop tick where no keypress
  stamped anything, and a press buffered through THAT freeze used to read as a
  fresh first press and stop whichever row the cursor fell to. `main.rs` also
  drains the tty after any keypress that blocked longer than `SLOW_KEY`
  (300 ms), which drops the rest of the replay too — the keys that are not
  `Ctrl+X`.
- **A held key.** With `KeyEventKind::Press`-only events there is no release to
  observe, so "press, wait 660 ms, press, release" and "hold for 665 ms" are
  the SAME event stream. Nothing downstream of the gap can separate them, so
  the gap itself has to exclude the auto-repeat delay: `CX_MIN_GAP` is 750 ms,
  clear of GNOME's 500 ms, KDE's 600 ms and X11 `xset`'s 660 ms. At any stock
  setting a hold's first repeat does not qualify, so no delete is ever
  scheduled and the release timing cannot matter. Holding `Ctrl+X` down stops
  one session and deletes nothing.

  Behind that, a qualifying second press still does not delete on the spot: it
  is SETTLED for `CX_SETTLE` (180 ms) and executed from the event-loop tick, and
  a further `Ctrl+X` inside that beat cancels it. That covers a repeat delay
  configured ABOVE `CX_MIN_GAP`, where the first repeat does qualify: the next
  repeat is 25–40 ms behind it and lands inside the settle.

  Stated residual: a repeat delay configured above 750 ms AND a release inside
  the first repeat interval (or a repeat rate below ~5.6 Hz, so the next repeat
  misses the settle). Both conditions must hold, and no stock configuration
  meets the first. The layers behind it still hold — the delete targets only the
  captured id, only while the cursor is still on it, only after re-validation
  against the current poll, and `claude rm` itself refuses a worktree with
  unpushed work (§8.2, above).

A press suppressed by `CX_MIN_GAP` is not silent: it flashes
`too fast — press ignored` and asks for a redraw. Silence there was
indistinguishable from a wedged sidebar, because the press acted on nothing and
left whatever stale line was already on screen. While the window is open the
warning outranks that flash, so the warning itself carries the refusal: from
the first refused press to the window's end it reads
`too fast — Ctrl+X: delete <label> + worktree — cannot be undone`. The window
is NOT consumed — a press inside the bar costs the operator one keystroke,
never the escalation — except by a press inside `CX_SETTLE`, which cancels the
delete it lands on and closes the window that delete came from; that press says
`too fast — delete cancelled`. A window that lapses after refusing a press says
`delete window closed — nothing deleted`. None of these names a next press:
once the window has gone, the next press is a first press again, which re-arms
a Completed row and stops a running one. A window that refused nothing lapses
under the flash of the press that opened it (`stopped <label>`,
`<label> is already stopped`).

#### The window on screen

While it is open the footer says
`Ctrl+X again: delete <label> and its worktree — cannot be undone`, in `p.red`,
or the refused form above once a press inside it has been refused.
It **outranks the flashed message and the poll error**, so nothing can push the
warning off screen while the verb is loaded, and it inherits §6.8's overflow
wrap, so at the 28-column default it wraps to three lines rather than clipping,
as at 34. It is up to 71 columns, and with its refused form the only line whose
TAIL carries the consequence, so the wrap has to work at every height, not only
where there is a detail block to wrap into. §6.8 AMENDMENT: below height 12,
where `slots` allocates no detail block, the wrapped message is carved out of
the bottom of the LIST instead (`overflow_rect`), capped so the header and at
least one session row always survive; the carve is transient and changes nothing
about `list_viewport_rows`, so the row-index-to-screen-line mapping underneath
it is untouched. At the default width only a sidebar under 5 rows tall still
loses the tail, which is below the height at which the list itself is usable —
under 6 while Codex is degraded, when the `[codex!]` marker in front of a full
14-column label makes a fourth line; a narrower sidebar can need a row more. At
5 rows and up the refused form keeps its tail wherever the plain form does from
25 columns, and from 27 while Codex is degraded; below those its different line
breaks can cost it a row. It names the session because the cursor is free to
move while it is open. `u` undoes a dismissal (§8.1), never a delete; the footer
says so because there is no other way to learn it in time.

#### The window closes on

two seconds passing (expired from the event-loop tick, so it closes with no key
pressed), `Esc`, `q`/`Ctrl-c`, a second press clear of `CX_MIN_GAP` (whether
it deleted or refused), a press inside `CX_SETTLE` (which cancels the delete),
and any departure from `Mode::Normal` — `/`, `n`, `?`, `L`. The last is enforced
in one place, at the end of `on_key`, so no handler can forget it.

#### The confirm modal

Deleted. The `y`/`n` modal `S` used to open — `Mode::Confirm`,
`Confirm::StopSession`, `CONFIRM_ARM_DELAY`, `key_confirm`, `act_request_stop`,
`act_confirm_stop` and `draw_confirm` — became unreachable when stop moved to
`Ctrl+X` and has been removed from the crate outright. `Ctrl+X`'s own guards
above — `CX_MIN_GAP`, `CX_SETTLE`, the footer warning — are the whole
confirmation story now. The next verb that needs a modal builds one fresh.

Every other verb is non-destructive by construction and takes no confirmation:
`x` is proven safe (PROBE-FINDINGS §3: killing the pane leaves the agent
running), `q` only exits the sidebar process, `n` only creates, `d` only hides
and `u` puts it back.

### 8.3 `Enter` semantics

```
sel = selected_session() or return

if not sel.is_attachable():                   # no short id (§9.7)
    flash "no short id — cannot open this session" (Warn); return

refresh_panes()                               # §5.3 steps 1-5, before deciding
if let Some(pane) = app.pane_of(sel.session_id):   # ATTACHED panes only
    tmux::select_pane(session, pane)          # jump to the existing pane
    flash "jumped to pane <index>"
else:
    act_open(SplitDir::Vertical)              # `split_anchor` placement, never the §8.4 picker
```

Jumping rather than re-splitting is a UX preference, not a correctness
requirement — double-attach is legal (PROBE-FINDINGS §3). If the operator wants
a second view of the same session, `v` and `s` always open a new pane.

`pane_of`, not `pane_of_any`: a pane whose attach has exited (§5.3) takes the
`else` branch and gets a fresh pane. Jumping the operator into the shell they
just left and calling it the session would be worse than the second pane it
costs, and the second pane is free — double-attach is legal.

**The refresh is part of the verb, not an optimisation.** `open` is rebuilt by
`tick`, and a keypress is not a tick, so between the two a `Ctrl+Z` can retire a
mapping without this process hearing about it for a whole `tick_interval` —
2.5 s by default and up to 10 s on §4.2's idle ladder. Measured: detach, then
`Enter` within that window, and the sidebar jumped to the pane that had just
latched `@ccmux_detached`. `finish_restart` (§8.11) re-reads before planning for
the same reason, and `act_open` already refreshes on the other side of this
branch, so the cost is one `list-panes` on a verb the operator asked for and
nothing on a tick.

`x` deliberately does NOT refresh: it acts on the pane rather than on the
session, `pane_of_any` answers the same either way, and its flash says only what
is true of both cases (§8.5).

### 8.4 `v` / `s` — opening into a split

**AMENDED BY §13.5:** in the narrow layout every open splits below the stage
and the picker never appears.

```
act_open(dir):
  1. degraded          -> flash "not inside tmux — open unavailable" (Warn); return
  2. sel = selected_session() or return
  3. !sel.is_attachable() -> flash "no short id — cannot open this session" (Warn); return
  4. cmd  = agents::attach_pane_cmd(sel.id)
  5. anchor = split_anchor()
  6. pane = tmux::split(session, anchor, dir, cmd)?
  7. map.insert(pane, PaneEntry { session_id, short_id, name, opened_at: now_ms })
     map_dirty = true; save_map now (do not wait for the tick)
  8. tmux::pin_sidebar(session, sidebar, requested_width())
  9. flash "opened <label> in pane <index>" (Info)
     on Err(TmuxError) -> flash "split failed: <msg>" (Error)
```

**`split_anchor()`** — deterministic, so two engineers cannot disagree:

```
1. the active pane (`PaneInfo::active`) if it is not the sidebar
2. else `tmux::rightmost_pane_excluding(&panes, sidebar)`
3. else the sidebar itself   (first split: the window has only the sidebar,
                              so splitting the sidebar is the only option;
                              step 8's re-pin immediately restores its width)
```

Focus stays in the sidebar (`split -d`) so the operator can open several
sessions in a row without leaving the list.

**AMENDMENT (Appendix B): `v` replaces `o`, and `v`/`s` pick the pane to
split** — nvim-tree's window picker (`pick_win_id`,
`lua/nvim-tree/actions/node/open-file.lua`) over the panes of the sidebar's
window. `act_open` above is unchanged and is what `Enter` (§8.3) runs; the keys
run `act_open_pick`:

```
act_open_pick(dir):
  1. every refusal of act_open steps 1-3, the §12.8 Codex refusal, a provider
     conflict, and attach_pane_cmd — so a refusal is a flash, never a picker
  2. refresh_panes()
  3. candidates = panes of sidebar_window() except the sidebar, by pane_index
     (split_anchor's scoping)
  4. len <= 1, or the window is zoomed -> anchor = split_anchor(); act_open
     steps 6-9; return
     (with one candidate split_anchor names it, as nvim-tree returns its
     only window without asking; a zoomed window draws no borders, so its
     labels could never show, and the split un-zooms it anyway)
  5. len > 36 -> flash "<n> panes — too many to label" (Warn); return
  6. labels = A..Z then 1..9, 0, dealt in candidate order
  7. tmux::show_pick_labels(session, sidebar, labels)
     on Err -> clear_pick_labels(window, labels); flash "pick failed: <msg>"
     (Error); return
  8. mode = PickPane; pick = { dir, provider, session_id, anchor, window, labels }
     the flash slot is cleared: the §6.8 pick hint owns the footer

key_pick(key):            # every key, first thing: end_pick() clears the labels
  label (either case) -> re-resolve the session by (provider, session_id)
                         among the VISIBLE rows
                         gone -> flash "session left the list — nothing opened"
                         re-run step 1's guards on THAT session (the Codex
                         refusal included, never the cursor's row), then
                         act_open steps 6-9
                         with the labelled pane as the anchor
  anything else       -> flash "pick cancelled" (Info); nothing opened
```

The labels are cleared BEFORE the split, so `even_content` and the pin read the
window's normal geometry. Every exit — label, cancel, `tick`, `shutdown` (which
`Ctrl-c` reaches without passing `key_pick`) — goes through `end_pick`.

**How a label is shown.** The window options `pane-border-status top` and
`pane-border-format #{?#{@ccmux_pick},#[reverse]#[bold] #{@ccmux_pick} #[default],}`,
plus the pane user option `@ccmux_pick <label>` on each candidate; the sidebar
has none, so its border stays blank. The style is two `#[…]` blocks because a
comma inside `#{?…}` separates its branches: `#[reverse,bold]` there prints
nothing. Verified on tmux 3.4 by expanding the format against each pane
(`display -p`): `#[reverse]#[bold] A #[default]` on a candidate, empty on the
sidebar. A window already drawing a border line (`top` or `bottom`, read
with `show-options -wA`) keeps its status and only the format is swapped.
Turning the status on costs the panes one row while the labels are up;
unsetting restores the geometry exactly.

**Restore exactly.** `show_pick_labels` reads the WINDOW-LEVEL values
(`show-options -w`, no `-g`; a window with no override shows nothing) and
writes them to the window user option `@ccmux_pick_saved` BEFORE the first
border write. `clear_pick_labels` re-sets a saved value, `set -wu` where there
was none — the global value is never written down as a window override — then
unsets every `@ccmux_pick` in the window and the record. It is addressed by the
pick's WINDOW and label list, not its anchor: the anchor may have died or moved
(`break-pane`) by the time a tick cancels, so the window options are reached
through any pane still in the labelled window, and a labelled pane that moved
out is unset wherever it now is. A record already
present at show time belongs to a pick that was never cleared, so the window's
current values are not re-read over the originals.

**Crash hygiene.** A sidebar that dies with labels up leaves the record
behind. The window's own next sidebar runs `clear_pick_labels` once, on the
first tick that resolves it as the window's sidebar (`heal_pick_once`); an `R`
gets this for free, because the image it `exec`s is a fresh process. A
hand-launched second sidebar adopts the real one and does not heal.

**While picking, each tick** recomputes the candidates (step 3) and cancels —
labels cleared, `panes changed — pick cancelled` — when the set differs from
the labelled one, or the sidebar's window or anchor is not the one labelled. A
failed enumeration cancels nothing.

**R2.** `show_pick_labels` checks the anchor and every labelled pane against
ONE `list-panes -s` and requires them all in the anchor's window, before any
write. `clear_pick_labels` makes ONE `list-panes -s` and only ever targets a
pane from it: the panes of the labelled window, and the labelled panes still
in the session. A `WindowId` filters that listing and is never a `-t` (R1). The only real tmux
options either writes are the two border options, through a helper that
refuses any other name.

### 8.5 `x` — close pane (safe for background sessions only)

```
1. degraded -> flash "not inside tmux — close unavailable" (Warn); return
2. sel = selected_session() or return
3. pane = app.pane_of_any(sel.session_id)      // detached panes included
   none -> flash "not open" (Warn); return
4. pane is ANY tab's sidebar -> flash "refusing to close the sidebar" (Warn); return
5. tmux::kill_pane(session, pane)   [R2-gated; the session gate spans every window]
6. if the pane was in MY tab's map: map.remove(pane); map_dirty = true; flush
   otherwise write NOTHING — that window's option has one writer and it is not
   this process. Its owner reconciles the entry away on its next tick, and
   until then every process already hides it, because `open` is rebuilt as
   `union(maps) ∩ live panes` (§11.2).
7. tmux::pin_sidebar(...)
8. flash "closed pane <index>[ in tab <N>] — agent still running" (Info)
```

Steps 4–6 are `App::kill_owned_pane` and step 7 — with the refresh and the
map flush around it — `App::settle_after_kill`. Those two ARE the kill path:
§8.2's delete closes a session's panes through the same pair, once per pane and
one settle, so the sidebar refusal, the R2 gate, the own-window-only unmap and
the `killed_here` gate on the even-layout are written exactly once in the crate.
Both verbs reach `tmux::kill_pane` through `App::kill_pane`, a seam of the
`respawn` kind, so a hermetic test can prove WHICH panes a verb kills.

**`x` is unconditionally safe here, and only because of what is listed.**
PROBE-FINDINGS §3 verified that killing a pane leaves the agent running — *for
background sessions*, which are daemon-owned and whose pid is not a descendant
of any pane (§4 of the same document). Interactive sessions are the opposite:
they **are** descendants of their pane's process, so `kill-pane` would SIGHUP
Claude and end the session. Earlier drafts carried a refusal step for that case.
It is now **gone, not relaxed**: §3.5's `apply_poll` excludes interactive rows,
so no such row can ever be selected, and the refusal had nothing left to fire
on. This keeps `Ctrl+X` the only destructive binding in v1 (§8.2).

Step 3 is `pane_of_any`, not `pane_of`, and that is the one place the two
differ. A pane whose attach has exited is no longer "open" —
nothing marks it, `Enter` will not jump to it, `R` will not respawn it — but it
is still a pane ccmux opened, and `x` is the only way ccmux can close what ccmux
opened. Refusing there would leave the operator to go find the pane and `exit`.

Step 8's wording matters: it is the operator-facing statement of
PROBE-FINDINGS §3, shown every time, so nobody ever confuses `x` with `Ctrl+X`.
ONE wording, for attached and detached panes alike. A version that said
"— shell" for a detached one read `PaneInfo::detached` out of an inventory
`tick` refreshes and a keypress does not, so it announced the wrong thing for up
to a `tick_interval` after a `Ctrl+Z`, and `x` has no other reason to re-read
tmux. The sentence is true in both cases anyway: the agent is a background one,
daemon-owned, and closing its pane never touched it.

### 8.6 `n` — dispatch a new background session

`Mode::Prompt(NewBackground)`, two fields:

```
   ┌─ new background session ───┐
   │  cwd  ~/projects/shared    │
   │ > task  regenerate the ...  │
   │  Tab: cwd  ⏎ run  Esc: ✕   │
   └────────────────────────────┘
```

- Field 0 `cwd` prefills with the selected session's `cwd`, or `$PWD` when the
  list is empty. Field 1 `task` starts empty and is focused.
- `Tab` from the task field moves to the cwd field; `BackTab` cycles backwards
  from either field. **In the cwd field `Tab` path-completes instead of
  cycling**: the text — trimmed of surrounding whitespace, exactly as `Enter`
  trims it, so a value Enter would accept always completes — is split at its
  last `/`, and the final component is
  prefix-matched against that directory's SUBDIRECTORY names (read-only —
  one `read_dir`, `is_dir` per surviving name; a symlink to a directory
  counts). A unique match completes to `.../name/`; several matches extend to
  their longest common prefix, or flash `N matches` (Info) when already there;
  dot-directories only match a typed `.` prefix; an unreadable directory, a
  relative path, or no match at all degrade to a no-op. The task field stays
  one `BackTab` away, and `Enter` submits from any field, so completion costs
  the common case nothing. The hint line tracks focus: `Tab: cwd` on the task
  field, `Tab: complete dir` on the cwd field.
- `Left`/`Right`/`Home`/`End`/`Backspace` edit; printable chars insert at
  `cursor`. `Esc` cancels, discarding both fields.
- Validation before dispatch, in order:
  1. `task.trim()` non-empty — else flash `task cannot be empty` (Warn), stay.
  2. The cwd input is trimmed of surrounding whitespace and `~`-expanded
     against `App::home` — the input-side twin of `shorten_cwd`'s display
     rule, so the `~/x` the detail block renders is typeable. Only a LEADING
     tilde is syntax: `~` and `~/x` expand; `/data/~backup` is a literal name;
     `~user/...` flashes `~user paths are not supported — use an absolute
     path` (Warn). An empty cwd (empty list AND unreadable `$PWD` at open —
     the degraded corner) flashes `cwd cannot be empty` (Warn), never arms.
  3. The expanded cwd must be an existing directory (`Path::is_dir`) — else
     the mkdir offer below.
- **The mkdir offer.** A cwd that does not exist is created on request, one
  level deep, via an inline arm — there is no confirm modal. Every `<path>` in
  the flashes below is elided to `CWD_FLASH_MAX` (40) columns via
  `shorten_cwd` — the same rule the detail block renders every cwd under, so
  the FINAL, identifying components survive — because the overflow carve is at
  most 4 rows of the 28-column default and the actionable tail of the arm flash
  must never wrap off the bottom. Word wrap can spend most of a row on a path
  with spaces in it, so the bound is measured, not divided: 40 is the largest
  that keeps the whole arm flash in those 4 rows for every path shape tested,
  with the `[codex!]` marker in front of it too. The other path flashes use the
  same elision; those with longer fixed text (`could not create …`,
  `created … — dispatched background session`) wrap through the carve as any
  long message does. A trailing `/`, the shape Tab completion leaves, is not a
  component: the final name survives it. The elision is display-only: arming,
  creation, and dispatch all use the full expanded path.
  - An entry that EXISTS but is not an enterable directory (a plain file, a
    dangling symlink, a symlink to a file — probed with `symlink_metadata`,
    which does not follow the final component) flashes
    `not a directory: <path>` (Warn). Nothing is followed or overwritten.
  - A missing PARENT flashes `parent does not exist: <parent>` (Warn): one
    level only, a typo'd deep path must never materialise a tree. A relative
    cwd is refused with `no such directory` — creating relative to the
    sidebar's own cwd would put the directory somewhere the operator never
    named.
  - Otherwise the first `Enter` ARMS creation: `Prompt::pending_create`
    records the expanded path, the footer flashes
    `<path> does not exist — ⏎ again to create it` (Warn), and the prompt's
    hint line switches to `⏎ create cwd + run` for as long as the arm stands
    (the flash expires in 4s; the hint is the durable statement). The arm
    dies with the prompt (`Esc`, any mode change) and on ANY edit to either
    field — keystroke, paste, or completion — and the second `Enter`
    re-expands and compares before acting, so a stale arm can never mkdir a
    path no longer on screen. A keypress that edits NOTHING — `Backspace` at
    the start of a field, `Delete` at its end — is not an edit and keeps the
    arm.
  - The second `Enter` runs `std::fs::create_dir` (never `create_dir_all`;
    `mkdir(2)` EEXISTs on any pre-existing entry, dangling symlinks included)
    and dispatches. A failed create flashes
    `could not create <path>: <os error>` (Error), names the path, disarms,
    and keeps the prompt — nothing was made, nothing dispatched. The success
    flash names what now exists:
    `created <path> — dispatched background session` (Info) — and if dispatch
    then fails, `created <path>, but dispatch failed: …` (Error), because the
    mkdir half did happen and the directory stays. **This mkdir is the ONLY
    filesystem write in ccmux.**
- Dispatch: `agents::dispatch_background(cwd, task)` — pure argv (Q4), the
  expanded cwd and the task text never touch a shell. It returns the new
  session's 8-hex short id when the CLI's first line can be read, else `None`.
- On success: leave the prompt, flash `dispatched background session` (Info),
  arm the cursor jump below, force a refresh. ccmux does **not** auto-open the
  session — the operator decides with `Enter`.
- **The cursor jump.** The CURSOR follows the new session onto its row as soon
  as the row exists; the PANE still does not. It cannot be a plain selection at
  submit time: `claude --bg` returns as soon as the daemon accepts the task, and
  the forced poll usually runs before the session is listed — and pointing
  `selected_key` at an absent key would hand the cursor to
  `reanchor_selection`'s nearest-index fallback and park it on an unrelated row.
  So `App::pending_jump` carries the intent across polls:
  - The key it carries is the SHORT id, because that is all `--bg` gives back.
    `tick_pending_jump` finds the session by `Session::id` and then drives the
    ordinary `selected_key` / `reanchor_selection` path with its `session_id`.
    There is no second selection mechanism, and the selection still only ever
    lands on a `Row::Session`.
  - It expires after `JUMP_POLLS` (8) polls that did not settle it, counted in
    POLLS and not in wall-clock: the idle ladder, the failure backoff and the
    §4.2 gate all stretch the cadence, so a tick that spawned no
    `claude agents` learns nothing and is charged nothing. Nor does a poll that
    RAN but FAILED — `poll_step` reports the spawn, and `apply_poll`'s `Err`
    path leaves `sessions` untouched, so `tick_pending_jump` reads `poll_error`
    and charges only an ANSWER. Expiry is silent — the dispatch already
    flashed, truthfully, and only the cursor move is owed.
  - It is cancelled the moment the operator takes the cursor, by
    `cancel_pending_jump` in `key_normal`, on the KEYPRESS; `claims_the_cursor`
    is the table. Two populations: every cursor move (`j` `k` `↓` `↑` `g` `G`
    `Tab` `S-Tab` `Ctrl-d` `Ctrl-u` `Ctrl-j` `Ctrl-k`), **including one that hits the end of the
    list and moves nothing**, and every verb that acts on the row under the
    cursor (`Enter` `v` `s` `t` `x` `Ctrl-x` `L` `d` `u`). Not `n` (it arms the
    next one), not `r` (the refresh that lands this one), not `/` or `a` (view
    toggles, answered below). Cancelling on the resulting MOVE was wrong twice
    over: `select_prev` on the top row and `select_next` on the bottom one find
    no target and never reach `set_selected`, and `Ctrl+X`'s two presses
    straddle the poll its own first press forces — a jump landing between them
    retargeted the cursor, and `arm_second_press` then refused the delete with
    `moved off <name> — nothing deleted`, blaming the operator for a move ccmux
    had made. A jump that yanks the selection out from under a keypress is
    worse than no jump.
  - When `/` or `a` hides the new session there is no row to move to, and the
    operator's filter is not ccmux's to clear: flash
    `dispatched <name> — filtered out` (Warn) instead, the precedent `u` set.
    A just-dispatched session is Working, Blocked or Idle, so `a` does not hide
    it; the flash is for `/`, and for the rare task that is already Done.
    The flash waits for a footer that can carry it: while `footer_is_covered()`
    — `/` open, an overlay up, a prompt on screen — the intent is HELD rather
    than spent, because `draw_footer` gives the line to the filter input without
    ever consulting `footer_message`, and `check_message_timeout` would then
    drop the unread message after `MSG_TTL`. The wait costs no budget: the
    budget's question ("does this session exist") is already answered by then,
    and charging the wait made the hold worthless — ~20s of thinking with `/`
    open at the default interval spends it, and the operator gets neither the
    move nor the reason. It is safe to be unbounded because a covered footer is
    a covered keymap: `key_filter`, `key_help`, `key_logs` and `key_prompt`
    touch no selection, so nothing can move the cursor while it is held. The
    first return to Normal settles it on the next tick; an operator who edits
    the filter into one the new row matches gets the jump itself instead; and a
    session that LEAVES the list while held puts the intent back on the budget.
  - `None` from the dispatch arms nothing, so a CLI whose banner changes shape
    loses the cursor jump and nothing else.

### 8.7 `c` — new interactive session in a chosen cwd

**Removed.** The `c` binding, `Mode::Prompt(NewInteractive)`, and
`agents::interactive_pane_cmd` are gone. ccmux does not start interactive
sessions because it does not list them (§3.5, `apply_poll`): `c` would have
opened a pane and then had no row to show for it. Start interactive Claude in a
tmux pane the ordinary way.

The section number is kept so §8.8 and §8.9 do not move.

### 8.8 Filter mode (`/`)

- `/` enters `Mode::Filter` with the existing `filter` preserved (so `/` then
  `Enter` re-opens the last filter).
- Printable chars, `Backspace`, `Ctrl-w` (delete word), `Ctrl-u` (clear) edit
  live; `rows` rebuild on every keystroke and the selection re-anchors.
- `Enter` commits and returns to `Mode::Normal`, keeping the filter active. The
  header shows `4/7`.
- `Esc` clears the filter entirely and returns to `Mode::Normal`.
- Matching is case-insensitive substring against
  `Session::filter_haystack()` = `name + " " + cwd + " " + short_id`, lowercased.
- In `Mode::Normal`, `Esc` with a non-empty filter clears the filter instead of
  quitting; `Esc` with an empty filter quits.

### 8.9 Mode key precedence

`on_key` dispatches on `self.mode` **first**; only `Mode::Normal` sees the §8.1
table.

- `Mode::Help` — any key returns to `Normal`, except `j`/`k`/`Ctrl-d`/`Ctrl-u`
  which scroll the overlay.
- `Mode::Logs` — `j`/`k`/`Ctrl-d`/`Ctrl-u`/`g`/`G` scroll; `q`/`Esc` closes.
- `Mode::Prompt` — text editing; `Enter` submits; `Esc` cancels.
- `Mode::Filter` — text editing; `Enter` commits; `Esc` clears.
- `Mode::PickPane` — a label (either case) opens beside that pane; any other
  key, `Esc` included, cancels. Either way the labels come down first (§8.4).

`Ctrl-c` quits from **any** mode, immediately, without confirming and without
touching a session — the sidebar owns no agent state, so there is nothing to
lose.

### 8.10 `t` — open in a new tab

**AMENDED BY §§12.2, 12.8–12.9:** propagate Codex settings and pre-write the matching map version.

```
1. degraded -> flash "not inside tmux — tabs unavailable" (Warn); return
2. sel = selected_session() or return
3. !sel.is_attachable() -> flash "no short id — cannot open this session" (Warn); return
4. no sidebar command -> flash "sidebar command unknown — cannot open a tab" (Error); return
5. (win, index, claude) = tmux::new_tab(session, agents::attach_pane_cmd(short_id))
6. tmux::write_tab_map_uncached(session, claude, {claude -> PaneEntry})   [R2-gated]
7. sidebar = tmux::split_left_of(session, claude, <SIDEBAR_CMD>)          [R2-gated]
   tmux::set_tab_sidebar(session, sidebar)                                [R2-gated]
   tmux::pin_sidebar(session, sidebar, requested_width())
8. tmux::select_pane(session, claude)                                    [R2-gated]
9. refresh_panes; pin_sidebar; flash "opened <label> in tab <index>" (Info)
```

Guards 1-3 mirror `v`/`s` exactly, and all four refusals happen before any tmux
command is issued.

**Steps 5-7 are ordered by necessity, not by style.** The Claude pane is created
FIRST, as the new window's only pane, and that window's `@ccmux_tab_map` is
written through it before the sidebar exists. Create the sidebar first and its
process is already running when the map is written, so its own next flush —
built from the map it loaded BEFORE that write — clobbers the entry, orphaning a
Claude pane from every map permanently and leaving it unclosable by `x`. This
ordering makes the write provably precede the existence of any process in that
window, which is what keeps `@ccmux_tab_map` a single-writer option (§11.1).

**`t` writes `@ccmux_tab_sidebar` itself, in step 7, the moment the split
returns.** It used to leave that to the new process, which registers itself from
`$TMUX_PANE` on its first tick 30-40 ms later — and in that gap the window was
identifiable as a ccmux tab (its map was already seeded) while carrying no
marker, so a launcher run in the same instant split a SECOND sidebar into it.
Two ccmux processes then wrote one window's `@ccmux_tab_map` and
`@ccmux_tab_hidden`, the exact state §11.1 exists to make unrepresentable: they
render permanently different session lists, `adopt_own_state` runs once so
neither re-reads, and the in-process `LAST_SAVED` cache suppresses the re-write
that might have converged them. It never self-heals.

The gap is now closed from BOTH ends, and the second end closes it by
construction: `@ccmux_tab_sidebar` is the launcher's sole test for "this window
is a ccmux tab" (§1.2 step 5b), so at every instant of `t` the new window is
either unidentifiable — bare, then map-seeded-but-unmarked — and skipped, or
marked and merely re-pinned. There is no third state. Writing the marker from
`t` is safe under §11.1's own rule for this key: nothing about the window is
read to compute the value, which is simply the id of the pane the call just
created for the purpose, so `t` and that process compute the same answer.

The price is deliberate: a window whose `t` failed at step 7's split keeps its
seeded map and will never be healed by a later launch. The seed stays anyway —
it is what keeps that live, attached Claude pane visible to `Enter` and closable
by `x` from every other tab.

Step 8 moves the client, and it is the ONLY thing that does. It rides on the
existing R2-gated `select_pane`, which has always issued `select-window -t
<pane>` before `select-pane`, so no new capability is added. Focus lands on the
Claude pane, matching `Enter`'s jump — with `t` the operator is leaving for the
session they asked for, where `v`/`s` keep them driving the list.

There is deliberately **no close-tab verb and no `kill-window` anywhere in the
crate**. A tab ends when its last pane does, which tmux already handles, and
every pane death goes through the R2-gated `kill_pane`. There is likewise no
tab-cycling key: `Enter` on a row in another tab already switches, and tmux's
own bindings remain.

### 8.11 `R` — restart the binaries in place

**AMENDED BY §§12.2, 12.8:** propagate Codex settings but skip all Codex panes/threads.

For the moment after `cargo install` replaced `ccmux` or `claude` on disk: every
ccmux process in the session restarts, every AGENT that is not busy is brought
onto the `claude` that is installed now, and nothing else changes. Windows,
panes, pane ids, geometry and the layout are all preserved.

```
THE IMAGE THAT PRESSES `R` KILLS NOTHING.
1. degraded -> flash "not inside tmux — restart unavailable" (Warn); return Redraw
2. exe = restart::exe_path() or flash "cannot find the ccmux binary — not restarting" (Error); return Redraw
3. restart::probe(exe): RUN it with --codex-url= --codex-token-file= --version;
   it must accept those propagated flags, spawn and exit 0 within
   PROBE_TIMEOUT (3 s) and name itself `ccmux`; otherwise flash
   "<why> — not restarting" (Error) and return Redraw
4. pending_restart = { exe }; return Action::Restart
5. main::event_loop, in this order and no other:
       drain buffered input   (type-ahead would survive the exec)
       restore_terminal()     (leave the alt screen, drop raw mode, drop paste + focus reporting)
       app.shutdown()         (the deferred @ccmux_tab_map / @ccmux_tab_hidden / @ccmux_tab_unread writes)
       exec(exe, argv[1..], CCMUX_RESTART=<this pid>)
6. exec returns only on FAILURE: re-enter raw mode + the alt screen, then flash
   "restart failed: <err>" (Error) and keep running. Every pane in the session
   is still exactly as it was, because none of them was touched.

THE IMAGE THAT COMES UP DOES THE REST — it is the proof the binary runs.
7. main::run_sidebar, when restart::is_handoff(), in this order and no other
   (main::finish_handoff):
       flash "restarting the session…" (Info) and DRAW ONE FRAME
           the pass below blocks for about one `claude stop` per STOP_WIDTH
           in-scope agents and reads no input; without this the pane is
           blank for all of it
       app.finish_restart():
           refresh_panes()                     fresh panes + every tab's records

           PHASE 0 — NO EVIDENCE, NO PLAN.
           if not panes_fresh or not tabs_fresh:
               flash "cannot read this session's panes — restarted this
                      sidebar only" (Warn); STOP HERE
               # this image's inventory starts EMPTY, so a failed tmux read
               # leaves a blank picture, not a stale one — and every rule
               # below reads absence as a decision

           tabs := list-windows, with MY window's map replaced by self.map
           plan := restart::plan(tabs, panes, own_pane)

           deadline := now + AGENT_BUDGET (60 s), one for the whole pass

           PHASE 1 — the paned agents' verdicts, from ONE read.
           ids := plan.agent_ids()              # the Claude targets, deduped
           past the deadline -> all ids failed, SKIP PHASE 3
           agents::poll()                       # ONE read, immediately before the stops
               Err  -> all ids failed, SKIP PHASE 3
           for id in ids:
               id absent -> failed += 1
               restart::agent_verdict(session):
                   Busy       -> busy += 1                  # Working | Blocked
                   NotRunning -> nothing at all             # state == stopped
                   Restart    -> to_stop += session

           PHASE 2 — the panes, unconditional on phase 1, each session's
           after its own stop:
           for t in plan.targets not holding a to_stop session:
               respawn(t)                       # sidebars, busy, stopped, unreadable
           restart::for_each_bounded(to_stop, STOP_WIDTH (6), deadline):
               agents::stop(id)                 # in parallel; STOP_TIMEOUT (10 s) each;
                                                # the deadline is checked as each is pulled
                   Ok  -> owed a resume
                   Err, or never started -> failed += 1
               as each returns, on the sidebar's thread:
                   respawn(t) for every target holding that session
           respawn(t) := tmux::respawn_pane(session, t.pane, cmd | attach_pane_cmd(short_id))  [R2-gated]
                   Ok on a Claude target -> that short_id is RESUMED
                   Err -> failed += 1

           PHASE 3 — THE PANELESS AGENTS, last: they touch no pane. Live
           workers with NO CLIENT ANYWHERE; one call does both halves.
           agents::attached_ids()               # every `claude attach <id>` on the box
               None -> blind = true, SKIP         # could not look != looked and found none
           agents::poll()                       # ENUMERATE; Err -> skip, count nothing
           for t in restart::headless_targets(fleet, plan.held, attached):
               past the deadline -> count the rest as failed, stop
               agents::poll()                   # RE-READ, immediately before this act
                   Err  -> count the rest as failed, stop
                   uuid absent, or pid gone -> nothing at all, continue
               restart::agent_verdict(session):
                   Busy       -> busy += 1
                   NotRunning -> nothing at all
                   Restart    -> agents::respawn(t.short_id)  # RESPAWN_TIMEOUT (10 s)
                                   Ok  -> restarted += 1
                                   Err -> agents::poll()      # WHAT ACTUALLY HAPPENED?
                                            row gone      -> nothing at all
                                            has a worker  -> failed += 1
                                            no worker     -> stranded += 1
                                            Err           -> stranded += 1, rest failed, stop

           PHASE 4 — close the paned books, which only phase 2 can. Phase 3
           settled its own: `claude respawn` does both halves in one call.
           for id in stopped:                   # the PANED ids only
               resumed  -> restarted += 1
               not      -> stranded += 1        # halted, nothing will resume it

           flash restart::note(Report { sidebars+1, panes, failed, skipped, agents })  (Info)
       drain buffered input   (every key struck at the frozen pane above)
8. event_loop draws ONE frame before its first tick, so that note is on screen
   before `claude agents --json` blocks the loop.
```

**Five populations, five mechanisms.** This sidebar is replaced by `exec(2)`,
which keeps the pane by construction — tmux is never told anything happened, so
there is no geometry to restore and no layout to rebuild. The other tabs'
sidebars are separate processes this one cannot `exec`, so they are restarted
with `respawn-pane -k`, which keeps the pane id and the layout. The Claude panes
are respawned the same way; the AGENT survives, because every session ccmux
lists is a daemon-owned background one (PROBE-FINDINGS §3) and an attach client
is disposable. The AGENTS BEHIND THOSE PANES are restarted by `claude stop <id>`,
whose resume is that pane's own respawned `claude attach <id>`. And the LIVE
AGENTS NOBODY HAS OPEN are restarted by `claude respawn <id>`, the CLI's own
verb for "run the current Claude Code version", which needs no terminal at all
— see *The agents* below.

**THE AGENTS.** An agent surviving its attach client is exactly why restarting
the client changes nothing about the version doing the work: a background worker
is a separate, daemon-owned process, and it keeps the `claude` it was launched
with until it dies. Measured on the author's host with 2.1.258 / 2.1.259 /
2.1.260 installed and 2.1.260 current: of 7 live workers, 4 were on 2.1.251 and
1 on 2.1.247. `R` closes that, and the mechanism is `stop` + `attach`
(PROBE-FINDINGS §2) — the resumed worker is a genuinely NEW process that
resolves `claude` at launch.

*Scope, in one sentence* — **`R` restarts agents that have a LIVE WORKER, that
ccmux can bring back, and that are neither working nor blocked nor already
stopped.** Two populations answer "can bring back" two different ways, and they
are disjoint by construction.

*Scope: the paned agents* — `Plan::agent_ids`: exactly the panes this same
plan is about to respawn with `claude attach <id>`, deduped by session. The
pane's attach IS the resume. A pane parked after `Ctrl+Z` (`@ccmux_detached`) is
out: that pane is not respawned, so nothing would re-attach its session and the
"restart" would be a permanent stop. Liveness is not tested here and need not
be — the pane is respawned either way, and its attach resumes the session
whether a worker was up or not.

*Scope: the paneless agents* — `restart::headless_targets`: a LIVE WORKER,
NO CLIENT ANYWHERE, and the shape the command needs (a background kind, a
non-empty short id). The verb is `claude respawn <id>` (PROBE-FINDINGS §2),
which needs no terminal, so for the first time a session ccmux never opened can
be brought onto the current binary instead of keeping the `claude` it was
dispatched with for ever.

**ONE VERB, NOT A STOP/RESUME PAIR.** This population was first built on
`claude stop <id>` + `claude --bg --resume <sessionId>`, and that pair had two
defects `respawn` does not. `--bg --resume` has a documented FORK branch —
"starts a copy and says so when the session is already running" — which exits 0
and prints the notice on stdout; ccmux issued it immediately after its own stop,
inside exactly the window where the daemon still called the session running, and
roughly one resume in twenty came back as a COPY: an extra live agent and a
duplicated conversation, counted as a success. And two calls meant a stop could
land with its partner never sent. `respawn` halts and restarts inside the daemon
in one call, takes the same short id `stop` and `attach` take, and has no copy
branch (measured: same short id, same `sessionId`, one row before and after, a
new worker pid). `respawn --all` is never built — it would hit every dormant,
stopped and working session at once, which is the opposite of a pass built on
per-session gates.

**IT CHECKS NOTHING ITSELF**, so §8.11's gates are load-bearing rather than
belt-and-braces. Measured 2026-09-09 on throwaways: `claude respawn` on a
`stopped` session UN-STOPS it, and on a `working` session interrupts the work
mid-flight (`working`/`busy` becomes `blocked`/`idle`). `has_worker` and
`agent_verdict` are what keep it off both.

**WHAT EVERY RESTART COSTS, AND IT IS THE CLI'S, NOT CCMUX'S.** A resumed worker
comes up WITHOUT the session's display name and with `startedAt` reset to now,
so while it runs the sidebar draws the bare 8-hex short id in place of the task
text and the age reads as seconds. Measured on a throwaway, 2.1.266:

```text
dispatched     name='PLFIX-A: reply with exactly the word ALPHA…'  startedAt=…072902  pid=1486602
claude respawn name='e77b0ddc'                                     startedAt=…083178  pid=1491316
claude stop    name='PLFIX-A: reply with exactly the word ALPHA…'  startedAt=…072665  pid=null
```

The PERSISTED name is intact — the third line is the same session after a stop —
so this is the live worker's display name, not a lost record, and it comes back
whenever the session next stops. It is also not new and not specific to this
population: `stop` + `attach`, the paned mechanism that has shipped since `R`
learned about agents, does exactly the same thing. What IS new is the reach,
which is the whole point of the paneless pass, so it is stated here and in the
README rather than discovered.

ccmux cannot put the name back. There is no rename verb in the CLI, and `--name`
alongside `--resume` does not set one — it FORKS: "background session <id> keeps
its own saved options, so the flags you passed started a copy as <other id>"
(measured). Passing flags to get the name back would cost a duplicated
conversation, which is strictly worse than a row that reads as its short id
until it next stops.

**LIVENESS IS THE WHOLE GUARD HERE.** `pid` present ⟺ a worker is running
(PROBE-FINDINGS §1); 9 of the operator's 16 rows carry `pid: null` and are
DORMANT — finished, running nothing, old binary or otherwise. Stopping and
resuming one does not restart it, it STARTS it, so a single `R` scoped on state
alone would have spawned nine background workers nobody asked for. Presence
only: the value stays forbidden as an identity, and `model::Session::pid` is
read solely through `has_worker()`.

*Disjointness* — TWO SUBTRACTIONS, because the fleet is MACHINE-WIDE while
every tmux record ccmux holds is scoped to its own session (R2, R3).

* `Plan::held` — every session a LIVE ccmux pane in THIS workspace names,
  respawned or not, keyed by BOTH the short id and the uuid. So no session
  collects two acts for one restart, and a pane the footer calls `skipped`
  really was left alone: being restarted behind the operator's back is not what
  "skipped" means. The second key matters for a map entry written by a build
  with no `short_id` field — without it, that pane's session would read as
  paneless.
* `agents::attached_ids` — every session a live `claude attach <id>` names
  ANYWHERE ON THE MACHINE, read from `/proc/<pid>/cmdline`. `held` cannot see a
  second ccmux workspace (`--session NAME`, `-L socket` are both documented), a
  `claude attach` the operator ran by hand — even in ccmux's own window, where
  it is in no `@ccmux_tab_map` — or an attach on another tmux server. Both
  `claude stop` and `claude respawn` KILL that client: the pane prints
  `Session <id> has exited.` and latches `@ccmux_detached`, and without this
  subtraction the footer counted it `restarted`.

Neither implies the other, which is why there are two. A pane ccmux owns whose
attach has already EXITED (parked by `Ctrl+Z`) has no client process left to
find, so only `held` shields it; an attach outside this tmux session is in no
map, so only `attached_ids` does.

This is a READ-ONLY, flat argv match — argv[0]'s file name is `claude`, argv[1]
is `attach`, argv[2] is the id — and it can only ever REFUSE to act. It is not
§5.4's deleted /proc ancestry walk returning: no ppid chain, no `list-panes -a`,
no resolving a session to a pane, and nothing it produces authorises touching a
pane, a session or a process. R2 and R3 are untouched. What it cannot see is
stated rather than assumed: an attach against a shared daemon on ANOTHER
machine, one started in the instant after the scan, and a client launched
through a wrapper whose argv[0] is neither `claude` nor `CCMUX_CLAUDE_BIN`'s own
file name.

*Blind* — a scan that could not RUN (`attached_ids` returns `None`: no readable
`/proc`) is not a scan that found nobody. The paneless pass is skipped entirely and
the footer says `paneless pass skipped`. The alternative is the fail-open
reading, and the act it would have authorised is stopping every attach client
on the machine.

*No evidence, no plan* — the same rule one level up. `refresh_panes` keeps the
previous inventory when a tmux read fails, which is right for every drawing
reader and wrong here: the process that runs this pass is a FRESH image whose
previous inventory is EMPTY, so a failed `list-panes` or `list-windows` leaves a
blank picture rather than a stale one. `plan` then yields no targets AND no
`held`, and the paneless pass read the whole machine's fleet as nobody's — it halted and
restarted the very sessions this window had open in panes and respawned none of
them, while reporting success. Renaming the tmux session out from under a
running ccmux produces it. `panes_fresh` and `tabs_fresh` gate the whole of
`restart_others`: this sidebar has already restarted by `exec`, and the operator
is told the reads failed instead of being handed counts computed from a blank.

*State* — `restart::agent_verdict`, the same function for both populations,
applied at the RE-POLL rather than at enumeration, because a snapshot's state
may report but never authorise. Three answers:

* **Restart** — a row under **Idle**, or a `done` row.
* **Busy** — **Working** or **Blocked**: a running worker deliberately left on
  its old version, counted as `N busy`.
* **NotRunning** — `state: "stopped"`: counted nowhere, because a halted
  session is not on the old binary, it is on no binary.

The Restart/Busy line is stated in `Group`, not in `State`, so it reads the same
verdict `Session::group` drew the heading with: the footer's counts are
explainable from the screen, "idle" (which is not a `state` the CLI emits) is
expressible at all, and a blocked session is refused from EITHER axis —
`status: "waiting"` groups as Blocked under any state THAT IS STILL RUNNING,
which is the belt that catches a CLI that stops emitting `state: "blocked"`.

**`stopped` is the one verdict the group cannot supply, and it is checked
first.** `Session::group` files `done` AND `stopped` under **Completed**, both
correctly — they are both terminal — while `R` must treat them opposite ways: a
`done` session's worker is up and idle, a `stopped` session's worker is gone.
Reading the group alone made a single `Ctrl+X` reversible by a keypress named
"restart": the operator stopped a session on purpose, pressed `R` for an
unrelated upgrade, and got it back running. It is refused on both counts — there
is nothing stale to refresh, and resuming it would be an un-stop nobody asked
for — and it is refused in BOTH populations, since a rule applied to only one
would revive a stopped session when it happened to have a pane and not
otherwise.

**That refusal composes with the panes, and has to.** A stopped session's attach
is dead (`claude stop` kills its clients, PROBE-FINDINGS §2), so its pane has run
its post-attach path and latched `@ccmux_detached` — which puts it in `skipped`,
never in `targets`. Nothing re-attaches it, so skipping the agent stop actually
achieves something rather than being undone one phase later. Verified live: a
working session stopped with one `Ctrl+X` parked its pane, and the `R` that
followed neither stopped it nor respawned that pane —
`restarted 1 sidebar, 1 pane, 2 agents (1 busy, 1 skipped)`, with the session
still `state: "stopped", pid: null`.

Where the belt stops is `Session::group`'s terminal-exclusion rule, and it is
in the matrix rather than left to be found: `done` outranks the waiting status,
so `done` + `status: "waiting"` groups as **Completed** and IS restarted.
Deliberate. A finished session is waiting on nobody, and a stale status on a
`done` row is a live shape — 5 of the 14 `done` rows on 2026-08-31 carried one —
so refusing them would report real finished sessions as `busy` and leave them on
the old binary. The uncovered case is therefore a CLI that reports a
HUMAN-BLOCKED session as `done`; no rule here can catch that, because such a
build would file the row under Completed on screen too and `x`, `Ctrl+X` and
`Tab` would all follow it there. The cost is bounded: `claude stop` on a session
that has already finished exits 0 and changes nothing (PROBE-FINDINGS §2), and
it is resumed straight after.

*The race* — the state is a SNAPSHOT and `claude` has no conditional stop, so
the window cannot be closed, only narrowed. `App::sessions` is up to a poll
interval old and is EMPTY in the process that runs this pass (`finish_restart`
precedes the first `tick`), and one snapshot taken at the top of the loop would
age by ~0.66 s per session ahead of the current one if the stops ran in turn.
So the fleet is read once, immediately before the paned stops are launched
together: each decision rests on data about one `claude agents --json` round
trip old (~0.15 s measured) plus its queue wait behind at most
`ceil(N / STOP_WIDTH) - 1` earlier stops, and what remains is a session that
goes idle -> working inside that window. It is stopped, and the
work in flight is lost — the same exposure `Ctrl+X` has always had, one poll
wide instead of one poll interval wide.

*Failure* — one failed `claude stop`, or one failed `claude respawn`, costs
that agent and nothing else: it is counted and the pass continues. A failed POLL
ends the pass instead, because without it ccmux cannot tell working from idle
and every later act would be a guess; a failed ENUMERATION poll skips the
paneless pass and counts nothing, because unlike the paned one ccmux cannot
name a single agent it missed and a made-up number in the footer is worse than
silence. `AGENT_BUDGET` (60 s) caps the whole pass, both populations inside it
— the per-call bounds multiply, and the pane pass must not be lost to a wedged
daemon. It is a START GATE: the deadline is checked before the paned read, as
each parallel stop is pulled, and before each paneless poll+act group, and no
call can be cut short once begun, so the true worst case is
`AGENT_BUDGET + POLL_TIMEOUT + RESPAWN_TIMEOUT + POLL_TIMEOUT` = **80 s**, once
per pass. In every one of those cases the panes are still respawned.

**A FAILED `respawn` IS NOT A FACT ABOUT THE WORKER.** `run_bounded` SIGKILLs
the client at `RESPAWN_TIMEOUT` while the daemon carries the restart out
regardless, so the error alone cannot be filed. One poll settles it, on
`has_worker` and nothing finer: a worker still there is `not restarted` (the
agent is running and ccmux could not change it — exactly what that word
promises), no worker is `left stopped` (the halt landed and nothing will resume
it — the outcome that needs a human), and a row that has left the fleet is
counted nowhere. The residual imprecision is on the safe side: a respawn that
LANDED and lost only its report also shows a worker, so it reads as `not
restarted` and the operator may press `R` again, which restarts an idle agent
that was already fine. Filing a halted agent under a word that says it is
running is the failure that strands work silently, and it is the one this
rules out.

*Counting the restarts* — a `claude stop` that returned Ok is HALF a restart.
The resume is the other half and it can fail on its own: for a paned agent it is
the pane's respawned `claude attach` (kill that pane before it is respawned and the
agent is halted with nothing left to resume it). So it is not counted at the
stop; a paned session's verdict waits for PHASE 4. A paneless one has no such
split — `claude respawn` is both halves — and settles in the paneless pass. Running again
either way it is `restarted`; halted with nothing to bring it back either way it
is `stranded` — reported as `N left stopped`, its own word
because it is the only outcome of `R` that asks the operator to do something
(press `Enter` on the row). Rolled into `restarted` it would claim an upgrade
for a worker that is not running; rolled into `not restarted` it would read as
"still on the old binary", which is the one thing it is not.

`busy` stays a claim about a RUNNING worker, in both populations — including a
live paneless agent that is working, which `R` now wants and still refuses.
Sessions that are not running are counted nowhere: a `stopped` row and a
`pid: null` row are not on the old binary, so there is no exception to report
about them, and calling either `busy` would tell the operator an agent is
working when it is halted.

*The blocking window* — the pass reads no input, so the restarted sidebar draws
ONE FRAME under a `restarting the session…` note before it starts, and DRAINS
buffered input after it ends. Without the frame the pane is blank for the whole
pass (measured: 1.5 s for two agents, 30.5 s against a `claude stop` that hung)
— the exact failure `main::first_frame` exists to prevent. Without the drain
every key struck at that frozen pane is replayed against a list the operator
never saw: a buffered `Ctrl+X` arrives with `cx_last_press == None`, so the
burst guard does not fire, and it stops whatever is on row 0 — the top of the
Blocked group, which is the agent `R` had just refused to touch.

*Ordering* — each session's stop lands before ANY of its panes is respawned.
`claude attach` is what resumes a paned session, so `stop` then `attach`
composes (the pane comes up holding a live session on the new binary) while
`attach` then `stop` does not (the pane re-attaches the old worker, draws it,
and is then halted underneath itself). Two panes may hold one session, so the
unit is the session: all of its panes wait for its one stop. Panes owed no
stop — sidebars, and sessions that are busy, stopped or unreadable — wait for
nothing and are respawned first.

The paned stops run in parallel, up to `STOP_WIDTH` (6) at once — each is a
~155 MB `claude` process, so 6 caps the burst near 1 GB — and each session's
panes come back the moment its own stop returns rather than after the slowest.
Serial, the pass cost a poll and a stop per session (~0.8 s each) with every
pane dead until the last; now it costs about one stop per `STOP_WIDTH`
sessions.

The paneless work runs LAST, after every pane is back: those sessions touch no
pane and so have no ordering relationship with the respawns in either
direction, and every second spent on them first would be a second longer that
every paned session sat halted with no attach. Each headless halt is still
followed AT ONCE by its own resume, in one `claude respawn`: there is no pane
fallback for these, so if the process died between the halves nothing anywhere
would bring that session back.

**NOTHING IS KILLED UNTIL THE NEW IMAGE IS RUNNING.** `respawn-pane -k` has no
undo: the pane is killed, the replacement command runs, and if that command
exits at once the pane closes and the window layout collapses with it. Spending
one on a binary that has not yet been shown to run is how a half-finished
upgrade costs the operator every sidebar in the session — measured, with a file
that had an execute bit and a `#!` line naming an interpreter that did not
exist: the other tab's sidebar pane was gone and its layout had collapsed by the
time `execve` returned ENOENT, and the only surviving process could say nothing
but `restart failed: No such file or directory`. So the order is inverted. This
process `exec`s FIRST, and the image that comes up — running, drawing, provably
the new binary — is what respawns everyone else. A refusal, a bad path or a
failed `exec` now costs one flash and no pane at all.

The `exec` is still not taken on trust: `restart::probe` RUNS the candidate
first (§ *Which file to exec*), because the one pane an `exec` can still cost is
this one.

**`R` restarts the SESSION, not the tab.** The verb exists so that nothing is
left running the replaced binary, and a per-tab `R` would leave the other tabs
on it with no way to reach them — a process cannot `exec` another process, so
respawn is the only mechanism available, and it works across tabs exactly as
well as within one.

**THE OWNERSHIP RULE (`restart::plan`, pure and tested).** A pane is respawned
if and only if ccmux can prove it created it: it is some window's
`@ccmux_tab_sidebar` and that marker names a live pane **of that window**, or it
appears in some window's `@ccmux_tab_map`, is still live, **and is still running
the attach that put it there** (`PaneInfo::detached` is false). Everything else
is the operator's. A ccmux session may hold unmanaged panes — a shell, an editor,
another agent — and respawning one would destroy what was running in it with no
undo, so the test is positive evidence of ownership and never the absence of
evidence against it. This process's own pane is excluded: it restarts by `exec`.
A mapped pane whose entry carries no `short_id` has no `claude attach` to
rebuild, so it is counted as skipped and left running rather than respawned into
a guess.

The `detached` clause is not a refinement; it is the difference between `R` and
a data-loss bug. Since §3.3's attach pane outlives its attach — parked on the
resume prompt, or handed on to the operator's shell from there — a mapped, live
pane is quite normally a shell the operator has been working in for an hour. The
map entry is still correct about who created the pane and no longer says
anything about what is in it. Respawning that with `claude attach <id>` destroys
whatever was running there, which is the exact harm the ownership rule exists to
prevent, arriving through a record that used to be proof. Such panes are counted
as skipped alongside the `short_id`-less ones (`Plan::skipped()`), so the footer
owns up to them — once per PANE, however many tabs' maps name it, which is what
`seen` is for in every arm and not only the respawning one.

**Which file to exec.** `current_exe()` is the wrong answer here, and wrong in
the worst way. `cargo install` renames a new file over the old path, so the
running image's inode loses its last name and, measured on tmux 3.4 / Linux
6.8:

| source | after the binary was replaced | exec result |
|---|---|---|
| `std::env::current_exe()` | `"…/bin/ccmux (deleted)"` | `ENOENT` |
| `readlink /proc/self/exe` | `"…/bin/ccmux (deleted)"` | `ENOENT` |
| `exec("/proc/self/exe")` | the dead inode, still open | **runs the OLD binary**, silently |
| `argv[0]` | `"…/bin/ccmux"` | **runs the NEW binary** |

So `R` re-resolves the binary from `argv[0]` — a PATH the kernel resolves fresh
at exec time — falling back to a `$PATH` lookup for a bare argv[0] and, last, to
`current_exe()` with the kernel's `" (deleted)"` suffix stripped. The same
freshly resolved path builds the command the other tabs' sidebars are respawned
with: `App::sidebar_cmd` was built at launch from a `current_exe()` that may now
name the deleted inode, and respawning with it would leave those panes running
nothing at all.

**And then it is RUN, not stat'd.** An execute bit is not an `execve`. A
truncated download, an ELF for the wrong architecture, a script whose
interpreter is not installed and a build linked against a `.so` that is no
longer on the system are all regular files with the execute bit set, and all of
them are exactly what "the binary was replaced seconds ago" produces.
`restart::probe` spawns `<exe> --codex-url= --codex-token-file= --version`
— stdin `/dev/null`, stdout a pipe,
stderr discarded, so nothing can write over the alternate screen — and requires
that it spawn at all (where `execve`'s own ENOENT / ENOEXEC / EACCES land), exit
within `PROBE_TIMEOUT`, exit **0** (where a missing shared library's 127 and a
startup panic's 101 land), and print a first word of `ccmux` (so a `$PATH`
lookup that found a namesake is refused rather than `exec`d). A build too old to
accept the propagated Codex flags, even when OFF, or answer `--version` is
refused; that is the conservative direction, and under the
ordering above a refusal costs one flash.

**No confirmation and no arm.** `Ctrl+X` has a two-press window because its
second press deletes a session and its git worktree, which has no undo. `R`
kills attach clients, sidebars whose entire state is in tmux window options, and
workers that are provably not working — and it puts every one of them straight
back. The verbs it runs on an agent are the RECOVERABLE ones: `claude stop`,
whose conversation is kept and whose pane's attach resumes it, and
`claude respawn`, which halts and restarts a worker in one call and keeps the
conversation likewise (PROBE-FINDINGS §2). What both of them DO cost is stated
under *The agents*: the CLI drops a resumed session's display name and start
time, so a restarted row reads as its own short id until it next stops. `claude rm` is `Ctrl+X`'s second press and is reachable
from nowhere else. The worst an accidental `R` costs is the panes' scrollback
and a few seconds. An arm on a recoverable verb is a tax on the common case,
and the confirm modal it would revive was deleted outright (§8.2). `R` also
requires Shift, so no adjacent binding reaches it by a slip — `Ctrl-R` falls to
the `_ if ctrl` catch-all and stays inert.

**State across the restart.** The pane map and the dismissal set live in
`@ccmux_tab_map` and `@ccmux_tab_hidden`, which are tmux **window** options: they
belong to the window, not to the process, and survive both the `exec` and the
respawn. This process's own deferred writes are flushed by step 6 before the
`exec`, exactly as they are at `q`. The one accepted loss is another tab's
deferred write: `respawn-pane -k` gives that process no chance to flush, so a
`d` or `u` pressed there within the last tick interval reverts. Everything in
memory only — the poll-quiescing ladder, the `Ctrl+X` window, the filter, the
scroll position — starts fresh, which is what a restart means.

**Which records `R` plans from.** Every OTHER window's, from a `list-windows`
taken inside `finish_restart` — a fresh read in a fresh process, so a tab that
appeared or healed since the last tick is seen. For **this** window, `self.map`,
not the snapshot of `@ccmux_tab_map` that read returns: the in-memory map is
what this process writes and the option is a lagging shadow of it, and `act_open`
inserts, refreshes, and only THEN saves — so straight after a `v` the snapshot
provably lacks the pane just opened. Planning from the shadow left that pane
running the `claude` binary the operator had just replaced while the footer
counted it as restarted. This does not widen ownership: every entry in
`self.map` was written by ccmux when it created the pane, and `plan` still
requires the pane to be live.

**What the operator sees.** The new image counts what it restarts and flashes
it: `restarted 3 sidebars, 4 panes, 2 agents (1 busy, 1 skipped)`. Successes in
the head, exceptions in one parenthesis, and every exception has its own word —
`N failed` (a pane that did not come back), `N not restarted` (an agent still on
the old binary), `N left stopped` (an agent that was halted and that nothing
came back to resume), `N busy` (an agent deliberately left alone),
`N skipped` (a pane deliberately left alone), and `paneless pass skipped` (a
whole population ccmux could not see well enough to touch — not a count,
because nothing was attempted). Those could have shared "failed"
and must not: a lost pane, a stale agent and a halted agent with nothing to
resume it are three different problems, and only the last one needs the operator
to act. When the tmux reads themselves failed there is no report at all, only
`cannot read this session's panes — restarted this sidebar only`: counts
computed from a blank inventory would be worse than none. The agent clause is
omitted entirely when nothing was in scope, so a session with no Claude panes
reads exactly as it did before agents were part of `R`. A line wider than the
sidebar wraps into §6.8's overflow carve rather than truncating; the ordinary
note is two rows at the 28-column default, and the carve's four rows hold about
100 columns, so a note carrying most exception clauses can still lose its
tail. The count
includes this sidebar. It is a report, not a promise
made before the fact — which is only possible because the respawns happen after
the `exec` rather than before it. `event_loop` draws one frame before its first
tick so that the note cannot expire against `MSG_TTL` while `claude agents
--json` blocks the loop on the cold start an upgrade guarantees.

`CCMUX_RESTART` carries the handoff, and its value is the **pid** of the process
that set it. `exec(2)` preserves a pid, so the image that comes up matches and
knows it owes the session a restart pass, while any process that merely
inherited the variable — a sidebar `respawn-pane` started from a tmux
environment carrying it — does not, and does nothing. Without that, one stray
variable would have every sidebar respawn every other one on startup, forever.

---

## 9. Error and edge handling

**AMENDED BY §§12.5–12.6, 12.10:** partial Codex observations, degradation,
and evidence limits. Claude-only users also get one-line standing errors and
guarded, rate-limited diagnostic flashes (§9.1); standing errors do not wrap.

Governing principle: **the sidebar never dies and never blanks.** Every failure
degrades to a message in the footer over the last known-good list. `unwrap()`,
`expect()`, and `panic!` are forbidden in `sidebar` code paths outside of
`Mutex` poisoning that cannot occur single-threaded.

### 9.1 `claude agents --json` exits non-zero

**AMENDED BY §12.6:** even with Codex OFF, standing Claude `poll_error`
stays on one truncated footer line, superseding §6.8's blanket overflow rule.
First failure, recovery-to-failure, and category changes queue guarded,
rate-limited diagnostics; failed explicit `r` bypasses the cooldown. The
existing Claude success/error and row-retention policies below remain.

- Keep `app.sessions` and `app.rows` exactly as they are — the previous list
  stays on screen and stays navigable.
- `fail_streak += 1`; `poll_error = Some(first non-empty stderr line, or
  "exit <code>")`, truncated to 120 chars.
- Footer shows `agents: <msg>` in red; header indicator turns red.
- `fail_streak >= 3` → interval widens to 10 s (§4.2).
- Any success clears `poll_error` and resets `fail_streak`.
- Verbs that need fresh data (`Enter`, `v`, `s`, `Ctrl-x`) still act on the
  stale list. `Ctrl-x`'s delete re-validates the CAPTURED short id against
  `app.sessions` (§8.2), so a stale entry fails closed with
  `session <id> is gone — not deleted`.

### 9.2 Invalid JSON

`parse_sessions` returns `ParseError::Json { msg, excerpt }` where `excerpt` is
the first 80 chars of the output with control characters escaped. Handled
identically to §9.1; the footer shows `agents: bad json: <excerpt>`. A partially
valid array does **not** fail: rows missing `sessionId`, `name`, or `cwd` are
skipped individually and the rest render.

### 9.3 The daemon is down

Two shapes, both non-fatal:

- `claude agents --json` prints `[]` and exits 0 → a **valid empty result**, not
  an error. `sessions` becomes empty, `rows` empty, and the list area renders a
  centred `no sessions` in `p.dim`. `poll_error` stays `None`; the indicator
  stays healthy. Do not invent an error here — "no agents running" is a normal
  state.
- `claude agents --json` errors or hangs → §9.1.

`n` remains available with an empty list (it falls back to `$PWD`), so the
operator can bootstrap from zero sessions.

### 9.4 A session vanishes between poll and open

Unavoidable: the poll is up to 2.5 s stale.

- **`Enter`/`v`/`s`** — ccmux splits the pane anyway; `claude attach <id>` fails
  inside it. The pane command keeps the pane alive and says so:
  `[ccmux] attach exited (rc=1). resume: claude attach <id>`
  above §3.3's prompt, where enter retries the attach, `s` gives a shell and `q`
  closes the pane carrying that same rc out as its exit status. The rc is on
  screen and unswallowed; the map entry stays (§5.3) so `x` still closes the
  pane, though it is now a detached one. ccmux does not pre-validate by polling
  again — the race is unclosable and the readable pane is the correct handling.
- **`Ctrl-x`** — the first press may find the session already gone; `claude
  stop` fails and its stderr surfaces via `stop failed: <msg>`, and a failed
  stop does **not** open the delete window. The second press re-validates the
  captured id against `app.sessions` before `claude rm` and fails closed with
  `session <id> is gone — not deleted`.
- **`x`** — targets a pane, not a session, so a vanished session is irrelevant.
  A vanished *pane* is caught by `assert_in_session` returning `BadTarget`, and
  `reconcile` drops the entry on the next tick.

### 9.5 tmux is not running / ccmux is running outside tmux

**AMENDED BY §12.8:** degraded `Ctrl-x` works on Claude rows only; a Codex row
refuses `not inside tmux — archive unavailable`.

- **Launcher, `tmux` binary absent** → `eprintln!("ccmux: tmux not found on
  PATH")`, exit 1.
- **Launcher, tmux present but no server** → `has_session` exits non-zero, which
  reads correctly as "does not exist", and `new-session` starts the server. No
  special case needed.
- **`ccmux sidebar` outside tmux** (`$TMUX` unset) → **degraded mode**, not an
  error. `app.degraded = true`.
  - Works: polling, list, grouping, `/`, `a`, `r`, `L`, `?`, `j/k/g/G/Tab`, `n`
    (dispatch is pure `claude --bg`, no tmux involved), `Ctrl-x` (pure
    `claude stop` / `claude rm`).
  - Refuses with `flash("not inside tmux — <verb> unavailable", Warn)`:
    `Enter`, `v`, `s`, `x`.
  - `PaneMap` is held in memory only; `load_map`/`save_map` are skipped.
  - Header indicator is a yellow `○`.
  This is what makes `ccmux sidebar` runnable standalone for development without
  a tmux server.

### 9.6 ccmux launched from inside its own session

`tmux::inside_tmux() && current_session_name() == Some(cli.session)` →
print `ccmux: already inside session 'ccmux'` and **exit 0**. Not an error, and
emphatically not a second `new-session`: re-running `ccmux` inside `ccmux` must
be a no-op, never a duplicate. Launched from a *different* tmux session →
`switch-client -t ccmux` (§1.2 step 6).

### 9.7 Sessions with `id` absent

`Session::is_attachable()` is `false` and gates every verb that needs the 8-hex
short id. Interactive sessions never have one — but they are never listed
(§3.5, `apply_poll`), so they are not what this gate is for any more. It is
still live: `parse_sessions` honours an explicit `kind: "background"` even when
the CLI omits `id`, so a **listed** row can reach it.

| Verb | Behaviour with no short id |
|---|---|
| `Enter` / `v` / `s` | refused: `no short id — cannot open this session`. There is no `claude attach` without one, so a split would have nothing to run |
| `x` | unaffected — it targets the *pane*, and `pane_of` is keyed on `session_id`, not on the short id |
| `Ctrl-x` | refused: `no short id — cannot stop this session` (§8.2 step 1). No window opens, so the delete is unreachable too |
| `L` | refused: `no short id — no logs for this session` |
| grouping | unchanged: `group()` reads `state`/`status`, never `id` |
| rendering | detail block line 2 reads `id      —  background  <status>` (§6.5) |

### 9.8 Other edges, each with a pinned answer

**AMENDED BY §12.9:** an owner can overwrite an unreadable map on its next map change.

| Edge | Handling |
|---|---|
| The user manually splits a pane inside `ccmux` with tmux keys | The pane is unmapped; ccmux ignores it. The tick re-pin keeps the sidebar at its width. Never adopted, never killed. |
| The user resizes the sidebar with tmux keys | Reverted within one tick by the unconditional `pin_sidebar`. To change it for real, restart with `--width`. |
| `@ccmux_map` holds a pane id that no longer exists | Dropped by `reconcile` on the first tick. |
| `@ccmux_map` is corrupt, empty, or `v != 1` | `load_map` returns `PaneMap::new()`. Never an error, never a crash. |
| `@ccmux_tab_sidebar` is missing or stale | The sidebar re-registers itself from `$TMUX_PANE`; if that stays `None`, `pin_sidebar` no-ops and `split_anchor` falls back to `leftmost_pane`. |
| `list-windows` fails on the tick that first resolves identity | `refresh_panes` swallows it, so `tabs` stays empty while `own_window` resolves from the successful `list-panes`. `adopt_own_state` does NOT latch on an enumeration that does not carry my window, and no flush is issued from an un-adopted base — the dirty flags are kept, not cleared, and the write happens on the tick adoption lands. Adoption then MERGES the stored state with anything pressed in between, so neither side is lost. |
| A tab's sidebar was quit with `q` while its Claude panes live on | That tab is sidebar-less until the next `ccmux` launch heals it (§1.2 step 5b). Its `@ccmux_tab_map` goes unreconciled meanwhile — invisible, because every reader intersects it with the live pane list. Re-running `ccmux` from INSIDE the session is still the §9.6 no-op, so healing means detaching and relaunching, or driving from another tab's sidebar in the meantime. |
| A tab's last pane dies | tmux destroys the window and its window options with it. Its map described panes that died with it, so there is nothing to preserve; its dismissal fragment is adopted by the lowest live tab (§11.3). |
| Every sidebar is gone when a tab closes | Nobody adopts the orphaned fragment, so the rows that tab dismissed reappear. Nothing else breaks and `d` restores them. This is the one residual hole in §11.3, and it is a deliberate ceiling on how much machinery a view filter is worth. |
| A session is open in two tabs at once | The badge, `Enter` and `x` all name the pane in the ASKING sidebar's own tab, falling back to the lowest-numbered pane when it has none there (§5.5). So each tab's badge is blank while its own pane is on screen, and `x` never kills a pane in a window the operator is not looking at. The other pane is reachable by switching to its tab. Double-attach is legal (PROBE-FINDINGS §3). |
| The binary is rebuilt and `t` pressed | The new tab runs the NEW build beside OLD sidebars in the existing tabs. A fragment carrying a schema version a build does not recognise reads as empty rather than being rewritten, so the two cannot flap an option between shapes. |
| The sidebar pane is killed by the user | The ccmux window keeps its Claude panes. Re-running `ccmux` heals it via §1.2 step 5b. |
| The window shrinks below `sidebar_width` columns | tmux clamps `resize-pane`; the sidebar renders per §6.4's `< 6` rule and does not panic. |
| Two `ccmux sidebar` processes in one tmux session | EXPECTED now, one per tab, and safe by construction: each writes only its OWN window's options (§11.1). Two in the SAME window is still pathological — the second adopts the first's marker rather than stealing it, so it pins and anchors against the real sidebar. |
| `claude` is not on `PATH` | Every verb returns `AgentsError::NotFound`; the footer shows `agents: claude not found on PATH`. The sidebar still runs. `CCMUX_CLAUDE_BIN` overrides the path. |
| Terminal is resized mid-modal | `Event::Resize` only sets `needs_draw`; all overlays recompute their `Rect` from `f.area()` each frame. |
| `format_age` on a future `startedAt` | Clamps to `"0s"`. |
| A session string contains terminal controls or ANSI | A ratatui `Span` is NOT an escaping boundary: raw controls can reach the terminal backend. `shorten_cwd` strips controls and CSI/OSC payloads from both providers' displayed cwd before elision; the stored cwd stays unchanged for identity and filtering. `truncate_end` alone does not sanitize names. Shell isolation remains Q1/Q4. |

---

## 10. Acceptance criteria and tests

**AMENDED BY §12.11:** Codex fixture/unit tests and separately opted-in ignored live tests.

### 10.1 Unit tests (no tmux, no `claude`; run in CI)

**AMENDED BY §12.11:** add parser, mapping, union, compatibility, verb-routing,
and five-group fixtures. The glyph/group equivalence below applies to Claude;
blocked Codex rows keep `▲` inside their own provider group.

**model.rs (Scaffold)**
- `parse_sessions` on the exact 4-element payload in PROBE-FINDINGS §1 yields 4
  sessions; the interactive one has `id == None`, `state == None`.
- `parse_sessions` on a payload with one row missing `sessionId` yields
  `len - 1` sessions and no error.
- `parse_sessions("{}")` → `ParseError::NotAnArray`; `parse_sessions("oops")` →
  `ParseError::Json`.
- `group()`: `state=working, status=idle` → `Working` (state wins over status);
  `state=done` → `Completed`; `state=blocked` → `Blocked` whatever the status
  says, including `status=idle` (a live blocked row does not have to carry
  `waiting`), and `Blocked` sorts above `Working`; `status=waiting` → `Blocked`
  at every non-terminal state, `working` included; `state=done`/`stopped` with
  `status=waiting` → `Completed` (terminal outranks the status axis);
  interactive+busy → `Working`; interactive+idle → `Idle`.
- glyph/group agreement: `status_glyph` returns `▲` for a session if and only if
  `group()` returns `Blocked`, swept over the whole state x status matrix.
- `build_rows` emits no header for an empty group; sorts newest-first; a filter
  matching nothing yields an empty `Vec`.
- `format_age`: `0 → "0s"`, `59_000 → "59s"`, `120_000 → "2m"`,
  `61_200_000 → "17h"`, `259_200_000 → "3d"`, negative → `"0s"`.
- `shorten_cwd("/home/dev/projects/shared/Foundation", Some("/home/dev"), 24)`
  starts with `~` and is ≤ 24 chars; `max = 0` → `""`.
- `truncate_end` at `max` 0 and 1 does not panic and respects char boundaries on
  multi-byte input.

**tmux.rs (Tmux)**
- `PaneId::parse`: `"%25"` → Some; `""`, `"25"`, `"%"`, `"%2a"`,
  `"agents:2.1"` → None.
- `sh_quote` — the full §7 table.
- `PaneMap::reconcile` drops absent panes, keeps present ones, returns the right
  `changed` flag; round-trips through serde byte-identically.
- `SplitDir::Vertical.tmux_flag() == "-h"`, `Horizontal → "-v"`.
- `parse_pane_line` reads all THIRTEEN fields, including `#{@ccmux_detached}`:
  `1` reads as `detached`, `shell` as `detached` AND `shell`, an empty or any
  other value is "no latch"; a twelve-field row is short and fatal.
- A unit test that has not called `set_socket` cannot spawn `tmux` at all —
  `$CCMUX_TMUX_SOCKET` in the environment does not open the gate.

**agents.rs (Agents)**
- `attach_pane_cmd("1c45d64f")` equals the §3.3 template exactly; it ends in
  `exec "$SHELL" -l` and contains no `read _`; `$rc` is captured immediately
  after the attach, printed, and carried out by `q`; the latch names
  `OPT_PANE_DETACHED`, targets `"$TMUX_PANE"`, is guarded by
  `[ -n "$TMUX_PANE" ]` at the set, the unset and the `shell` re-write, and
  comes BEFORE the prompt; the `shell` re-write sits after `done` and before
  the `exec`, exactly once, and is a different value from the parked `1`; the
  resume path clears it before looping back into the attach; every
  path from the attach's exit to the `exec` passes through the `read`; a hostile
  id is `sh_quote`d and the printf format string stays a fixed literal with
  exactly three `%s`; the PRINTED copy is quoted twice, so a value needing
  quotes reaches the screen as a single shell word.
- `strip_ansi` removes CSI/OSC/two-char escapes and keeps `\n`; a raw
  alt-screen preamble (`\x1b[?1049h\x1b[H\x1b[2J`) strips to empty.

**ui.rs (UI)**
- `ui::draw` into a `TestBackend` at **20x8, 28x76, 30x24, 34x76, 40x76, 5x3,
  1x1, and 0x0** does not panic, in every `Mode`, with 0 sessions and with 40.
- `list_viewport_rows(0..=12)` matches the §6.1 table.
- A mapped pane that latches `@ccmux_detached` loses BOTH the `▌` and its tab
  badge, while the map entry it came from stays.

**app.rs (Integrator)**
- `apply_poll` on a payload containing a `kind: "interactive"` row leaves that
  row out of `app.sessions` — the §3.5 listing policy, and the test that stops
  someone "simplifying" the filter away.
- A detached pane stops being reported open (`is_open` false, `pane_of` `None`)
  while `pane_of_any` still finds it and `reconcile` still keeps it: MAPPED BUT
  NOT ATTACHED, §5.3.
- `Enter` on such a session takes `act_open`'s branch, not the jump.
- `R` does not respawn it: `restart::plan` skips it, counts it in
  `Plan::detached`, and the footer reports it as skipped — once per pane, even
  when two tabs' maps name it.
- `Enter` re-reads the pane inventory before it chooses between jumping and
  opening (§8.3), so a `Ctrl+Z` inside the poll interval cannot send it into the
  shell the operator just left.
- `Ctrl-x` on a row with no short id leaves `mode == Normal`, sets a Warn
  message, opens no delete window, and spawns nothing.
- `on_key('c')` is inert: no mode change, no prompt, no message (§8.7).
- `pane_of` resolves a session through `map` and returns `None` for one that is
  not in it.
- `Ctrl-x` is reached through `on_key` — proving it sits ABOVE `key_normal`'s
  `_ if ctrl => Action::None` catch-all, below which any Ctrl arm is dead.
- `Ctrl-x` captures the short id: mutate `app.sessions` between the two presses
  and the captured id is still the one deleted.
- A burst of `Ctrl-x` in one instant stops once and deletes nothing; a held key
  (a qualifying press followed by a repeat stream) deletes nothing.
- The delete window does not survive `/`, `n`, `?`, `q`, `Esc`, a moved cursor,
  or two seconds passing.
- `j`/`k` never land on a `Row::Header`; `G` on an empty list does not panic.

### 10.2 Integration checks (manual, against a throwaway session)

**AMENDED BY §12.11:** Codex live tests use only registered probes and `ccmux-probe`.

Run **only** against `--session ccmux-test-<something>`. Never against `ccmux`
while the operator is using it, and never against `agents` or `dev`.

1. `ccmux --session ccmux-test-a` from outside tmux → attaches; sidebar is
   leftmost, 28 cols, full height.
2. Re-run the same command from another terminal → attaches the **same** session;
   no second window, no second sidebar.
3. From inside it, re-run → prints `already inside session 'ccmux-test-a'`,
   exit 0.
4. `v` three times, then `s`, answering each picker with `A` (§8.4) → sidebar
   still exactly 28 cols (§1.3's verified
   geometry table was recorded at `--width 34`: compare the invariant, or run
   this step with `--width 34` to compare the numbers).
5. `x` on an open session → pane closes; the session stays in the list; the next
   poll still shows it under Working with no open marker.
6. `q`, then re-run `ccmux --session ccmux-test-a` → sidebar is re-inserted on
   the left at 28 cols and `@ccmux_map` still resolves the open panes.
7. `tmux kill-session -t ccmux-test-a` to clean up.

### 10.3 Explicit non-goals for v1

Do not build these; do not leave hooks for them.

- Any use of `~/.claude/daemon/roster.json`, `ptySock`, `rendezvousSock`,
  `dispatch/`, `attach-journal/`, or `CLAUDE_CODE_MESSAGING_SOCKET`
  (PROBE-FINDINGS §5 — three CLI versions already coexist and internals move).
- `claude resume` / `claude list` — **not subcommands**; they fall through to
  generic help (PROBE-FINDINGS §2).
- Multiple ccmux windows, saved layouts, session reordering, drag-resize.
- A live log preview pane in the sidebar (`L` is an on-demand overlay only).
- Any background thread, async runtime, or IPC.
- Neovim-as-host or a hand-written terminal emulator. Both were evaluated and
  rejected: nvim terminal buffers do not survive detach/SSH-drop, and a custom
  VT parser means rebuilding zellij. Not open for relitigation.

---

## 11. Tabs — per-window state and its concurrency model

**AMENDED BY §§12.2, 12.9:** Codex settings propagation and mixed-version wire compatibility.

A **tab** is a tmux window of ccmux's own session, and **every tab carries its
own pinned sidebar pane running its own ccmux process**. That is a deliberate
trade: N processes each polling `claude agents --json`, bought so the session
list is on screen wherever the operator is. No threads, no shared daemon, no
change to the poll interval.

N sidebars means N concurrent writers, and every option §5.2 described was
session-scoped, written with `set-option -t <session>`. The in-process
write-dedupe cache is a `static` and gives ZERO protection across processes.
Measured on tmux 3.4: two concurrent read-modify-writes of one session option
left `{"v":1,"ids":["A"]}` — the other writer's dismissal silently gone.

### 11.1 The invariant

**No option is ever read-modify-written, and no option has two writers that
could disagree.** The key space is partitioned so a collision is not
representable, rather than made unlikely.

| option | scope | writer | readers |
|---|---|---|---|
| `@ccmux_tab_map` | **window** | that window's own sidebar, addressed through its own pane. One documented exception: `t`'s pre-write, provably ordered before that window has a process (§8.10). | every sidebar, as a union |
| `@ccmux_tab_hidden` | **window** | that window's own sidebar | every sidebar, as a fold |
| `@ccmux_tab_unread` | **window** | that window's own sidebar | every sidebar, as a fold (§11.6) |
| `@ccmux_narrow_saved` | **window** | that window's own sidebar, while it is in the narrow layout (§13.6) | that window's sidebar |
| `@ccmux_title` | **pane** | the sidebar of the pane's window, while it is narrow (§13.4) | tmux's `pane-border-format` |
| `@ccmux_tab_sidebar` | **window** | the launcher's heal, `t` (§8.10 step 7), AND that window's own sidebar — the only multi-writer key, and safely so: all three write the same function of ground truth, the pane id of the process that IS that window's sidebar. Nobody reads the value to compute the value, so there is no read-modify-write to lose and every writer converges. | every sidebar, the launcher |
| `@ccmux_width` | session | the launcher only | every sidebar, every tick |
| `@ccmux_map` | session | `configure_session` once, and the one-time migration | `main::run_launcher`'s ownership guard |
| `@ccmux_hidden` | session | LEGACY — read once by the migration, then cleared to `""` | migration only |

Two sidebars acting in the same tick therefore issue `set-option` against
DIFFERENT options. The tmux server executes commands serially and each
`set-option` is atomic, so both land.

The per-tab options carry NEW names because `#{@name}` format expansion falls
back window -> session -> global (Appendix A): a leftover session value under a
reused name would be reported as every window's value. The same inheritance is
what lets `@ccmux_width` ride along free in the `list_tabs` window read, which
is why a steady tick costs exactly what it cost before tabs — the window read
REPLACES the per-tick `show-options @ccmux_width`.

### 11.2 `@ccmux_tab_map` — conflict-free by disjoint key spaces

A pane belongs to exactly one window, so the union of all windows' maps is a
disjoint union. `App::open` is rebuilt every refresh as
`union(every tab's map) ∩ live panes`, and that intersection is what makes a
cross-tab `x` correct in the same frame it happens: the killer writes nothing of
the other window's option, and every process — killer, owner, and any third tab
— already hides the entry, because the map is a cache over ground truth only
tmux can supply, and everything derivable from tmux is re-derived every tick.

A window that dies takes a map describing panes that died with it: nothing to
preserve. A window whose sidebar was quit keeps an unreconciled map: invisible,
by the same intersection, and cleaned by the sidebar the launcher heals in.

The write-dedupe cache key gains the WINDOW (`"{key} {session} {window}"`), and
that is load-bearing: one process can write two windows' copies of the same
option — the `t` path — and without the window one window's value would suppress
the other's write inside its own cache. `t`'s write is additionally uncached, so
a one-shot foreign-window write can never seed an entry the owner would trust.
The cache hit-check runs BEFORE the R2 gate, deliberately: a hit means no write,
so there is nothing to gate and no tmux spawn — which is what keeps the unit
suite's seeding seam hermetic now that writes are pane-targeted.

### 11.3 `@ccmux_tab_hidden` — a shared set, still one writer per option

**AMENDED BY §12.9:** optional provider, identity-based dedup, and Codex retirement exclusion.
**REUSED BY §11.6:** the unread log is this log under version 3, without tombstone GC, and with
its own cap rule (oldest tombstones evicted before adds; an op my own fragment outranks is refused).

A dismissal is about the SESSION LIST, which is the same list in every tab, so
its effect must be session-wide. Session-wide and single-writer are reconciled
by making each window's option an op-log FRAGMENT and the shared set a pure fold
of every fragment.

**Fold.** Group ops by id; the winner for an id is the op with the greatest
`(seq, org)`. The hidden set is the ids whose winner has `add == true`, ordered
by winning stamp ascending — exactly `HiddenSet`'s existing "oldest first"
contract, so `model::build_rows` and every dismissal test are unaffected and
`HiddenSet::undo` still pops the newest. It is a last-writer-wins register per
id keyed by a total order: a standard convergent structure, not an ad-hoc merge.
`org` is `WindowId::num()`, the parsed integer — not the string, because
`"@9" > "@10"` lexicographically is the same trap `PaneId::num` documents.

**Clock.** `seq = max(now_ms, seq_seen + 1)`, a Lamport clock over a wall clock
on one host, monotonic per process even across a backward NTP step.

**`d`** appends `{id, add: true, …}` to my fragment and applies it locally.
**`u`** resolves the newest dismissal from the fold — by IDENTITY, never by
position — and appends a tombstone `{id, add: false, …}`. Keyed removal commutes
with another process's append, so no intent is lost and no reordering can
misapply an undo. A tombstone's stamp is strictly greater than the dismissal it
targets — guaranteed, not hoped: that dismissal came out of the fold `seq_seen`
was just computed from.

Both stay in memory: `d` and `u` still issue **no tmux command at all**, and the
write is deferred to the next tick or to `shutdown`, exactly as before. This is
a constraint, not an accident — a pane-targeted write drags `assert_in_session`'s
`list-panes` into the keypress path, and the unit suite must never reach a tmux
server, because the default socket is the operator's live one.

The fold runs over every other tab's STORED fragment plus my own IN-MEMORY log,
never my stored copy: I am the authority on my fragment, and folding a read
taken before my own last write would flicker a dismissal back onto the screen.

**Same-tick cases.** Different rows in different tabs: two fragments, both
survive. The same row in both: identical effect either way. A dismisses X while
B undoes X: the later stamp wins, and a true same-millisecond tie breaks on the
origin window, identically for every reader. Convergence follows from the fold
being a pure function of the multiset of ops, and every process reading every
fragment each tick.

**The one visible anomaly**, stated plainly: press `u` in tab A, switch to tab B
and press `u` again within one poll interval, and B — which has not yet seen A's
tombstone — undoes the same dismissal. That is idempotent on convergence (two
tombstones for one id, the later wins, the row is restored exactly once).
Nothing is corrupted and no dismissal is lost; press `u` again for the next one.

**Adoption.** A window option dies with its window, so a closed tab would take
every dismissal it made with it. Each sidebar keeps the previous tick's
fragments; a window id that disappears is orphaned, and the adopter — the live
tab with the lowest `WindowId::num()`, where LIVE means its marker names a pane
that still exists — merges the orphan's ops into its own VERBATIM. Ops carry
their own stamp and origin, so adoption changes only where an op is stored and
nothing about the fold, and a race between two would-be adopters resolves to a
byte-identical duplicate that `push` drops. If EVERY sidebar is gone when a
window dies, nobody adopts and those rows reappear — the residual hole in §9.8.

**Pruning**, each process only ever on its own fragment: compact to my
highest-ranked op per id; drop mine when another fragment holds a strictly
higher-ranked op on that id; drop my tombstone once no other fragment holds any
op on that id at all, since there is then nothing left for it to suppress. A
settled disagreement garbage-collects to empty in two ticks. The two-strike
absence rule retires the OPS as well as the folded view — a surviving op would
re-hide the id at the next fold — and a per-fragment cap bounds a pathological
tab, failing in `HIDDEN_MAX`'s safe direction: the row reappears.

**Migration.** A session written by a build with no tabs is imported once: the
legacy `@ccmux_map` entries for panes in this window become this tab's map and
`@ccmux_map` is reset to `EMPTY_MAP_JSON` — not unset, because the ownership
guard reads its presence — and the legacy `@ccmux_hidden` ids become dismissal
ops with tiny stamps, after which that option is cleared to `""` to mark it
consumed.

### 11.4 Blast radius (RULE R1-R4 under tabs)

Tabs add three would-be capabilities, each closed off by construction:

1. **`new-window`** — the target is built by `session_target` ALONE. There is no
   parameter through which a window target can be passed, and `new-window`
   refuses a pane target outright, so the call is structurally incapable of
   naming a window or a session that is not ccmux's own.
2. **Window-option writes** — addressed by an `assert_in_session`-gated `PaneId`,
   never by a window id. `set-option -w -t %N` resolves to %N's window and a
   stale pane fails loudly; the only thing it could otherwise reach is a pane in
   another session, which the R2 gate has always blocked. **Window-id targets
   are banned outright**: a bare `-t '@2'` reaches a foreign session's window and
   a session-qualified `-t '=ccmux:@99'` silently retargets the current one, so
   `WindowId` is an in-process identity and is never rendered into a `-t`
   argument. A grep for `-t` next to a `WindowId` must return nothing — that is
   the invariant a reviewer can check mechanically.
3. **`select-window`** — no new helper. `t` and `Enter` both go through the
   existing R2-gated `select_pane`, which issues `select-window -t <pane>` on a
   pane already proven in-session, which proves the window it names is too.

`list_panes_in_session` keeps `-s` and already spans every window of ccmux's
session, never the server. `list_tabs` is a read and is session-targeted with
the same exact-match form. `kill-window` never enters the crate.

### 11.5 What the sidebar shows

Two places, neither of which adds a row, and both needed because ccmux runs its
session with `status off` — tmux's own window list is not on screen, so the
sidebar is the ONLY place tab identity can appear.

- **Gutter column 2** is the tab a session's pane lives in, inked only when that
  is not the tab you are looking at: `▌ ` = open here, `▌5` = open over in tab
  5, `  ` = not open. The badge used to be `#{pane_index}`, which is per-window
  and so named nothing once "pane 2" existed in every tab; the actionable
  question became "where is this", and the answer is the tab. Blank for the
  current tab is the other half: a digit that could mean "here" would have to be
  read against a tab number the operator must remember, whereas with this rule a
  digit ALWAYS means "somewhere else", and a single-tab session renders exactly
  the ink it rendered before. The exact pane index survives where it is
  actionable — the `opened <label> in pane N` flash.
- **A header chip `tab N`**, rendered only from two ccmux tabs up, so all tab UI
  is invisible until there is a second tab to name. `N` is tmux's own
  `#{window_index}`, so `prefix-3` goes exactly where a `tab 3` chip — or a `3`
  badge — points. There is deliberately **no denominator**: a window INDEX and a
  window COUNT agree only while the indices happen to be a contiguous `1..M`,
  and tmux's `renumber-windows` defaults to OFF (`configure_session` never turns
  it on), so closing a middle tab left a permanent gap and the chip rendered
  `tab 4/2` — tab four of two. A count cannot be reconciled with an index; the
  index is the actionable half, so the count is what went. The two-tab gate
  counts windows carrying `@ccmux_tab_sidebar`, the same sole criterion §1.2
  step 5b uses — not windows that merely have panes, or the operator's own bare
  `prefix-c` window summons a chip and inflates it while heal correctly refuses
  to treat it as a tab.

**The gutter does not widen.** `GUTTER` stays 4 and the name column keeps its
fixed left edge on column 5: at W=34 the name budget is
`34 - 4 - (1 + 3) - 1 = 25`, unchanged. A two-column badge would push this row's
glyph and name right while its neighbours stayed put, and the eye reads a broken
left edge as broken far faster than a short name. A window index of ten or more
clamps to `+`, the same rule and the same reason as before. Because
`renumber-windows` is OFF, indices are not a contiguous `1..M`: `+` needs ten
windows to have EXISTED at once, not ten to be alive now.

A session open in two tabs shows the tab `Enter` would take you to, which is also
the one `x` acts on — this sidebar's own tab whenever the session has a pane
there (§5.5), so the badge is blank exactly when the pane is on screen in front
of you. The digit therefore never lies about where the verbs go.

### 11.6 `@ccmux_tab_unread` — the unread marks

A row whose agent FINISHED A TURN that nobody has looked at since carries
§6.4's green row ground. Marks must show in every tab and survive a sidebar restart (`R`,
respawn), and only the on-screen sidebar polls, so they live in a shared log,
built exactly like §11.3's: each window's sidebar writes only its own
`@ccmux_tab_unread` fragment, and the unread set is a fold of all of them.

**Shape.** The same op (`{provider?, id, add, seq, org}`), the same push
(except at the cap, under Retirement), fold, compaction, P1, adoption, deferred flush (tick step 6 and `App::shutdown`,
which also runs before `R`'s exec), cached writer and error flash as
`@ccmux_tab_hidden`; `tmux::OpLog<V>` is one type for both. `add: true` is a
mark, `add: false` is "seen". The version tag is **3** (hidden is 2, the legacy
set 1), so a fragment read through the wrong field folds to empty. It is the
seventh `TAB_FMT` field; a line that lacks it, or carries garbage there, still
yields the tab, with an empty unread fragment.

**Detection**, in memory, per process. `last_running[id]` is the wall-clock ms
of the latest poll that saw the row RUNNING: Claude with a non-terminal state
(not done/stopped/unloaded/blocked) and `status == busy`; Codex `active`
without a waiting flag. Note `Group::Working` is not "running" — it includes
`working`/`idle`. When a later poll shows the row:

| new state | effect |
|---|---|
| running | `last_running[id] = now`, never lowered (a look may have raised it, under Seen) |
| finished: Claude `done`, or `working`/absent/unmodelled state with `status: idle`; Codex `idle`, `notLoaded`, `systemError` | entry removed; mint an ADD stamped with the entry's ms — or, if the session is on screen right now, a SEEN instead (below) |
| stopped, blocked, waiting, unmodelled | entry removed, nothing minted |

A failed poll, a skipped one, a row absent from the poll, and (Codex) a row an
incomplete observation did not return leave the entry alone (until Retirement
below). A fresh process
has no entries, so startup never invents a mark. `/clear`'s re-key
(`carry_renames`) moves the entry and copies the id's winning op to the new id
verbatim, stamp and origin kept. A Codex turn that `Ctrl+X` interrupts is
ended by the operator, as Claude's `stopped` is, but Codex reports it only as
`idle`: a successful stop removes the entry, and the thread takes no new one
until an observation finds it not running, so a poll that still says `active`
after the interrupt does not re-arm it.

**Stamps — the one place this log differs from §11.3.** An ADD's `seq` is the
back-dated last-running ms (or the raise under Seen), NOT a Lamport stamp; a
SEEN's is the Lamport `next_seq`, and `seq_seen` folds in every unread fragment, so a seen always
outranks every add folded so far (`(seq, org, add)` would otherwise let an add
win an exact tie). A sidebar that comes back on screen holding an older
running stamp therefore mints an add that loses to the seen already in the
log. For the same reason **seen tombstones are not garbage-collected** (no P2):
the late add can arrive after every other op on the id is gone. A tombstone
lives until its session retires or the cap evicts it.

**Seen.** Each tick, after the poll, an id in the folded set is read when any
live pane mapped to it in ANY tab's map is on screen: its window is rendered
(`window_viewers > 0`, or `session_clients > 0 && window_active` on a tmux
without the format — the `App::watchers` expression) and, in a zoomed window,
it is the active pane. A pane latched `@ccmux_detached` (parked by `Ctrl+Z`,
or handed to a shell) does NOT count: its attach has exited, so it shows the
resume prompt or a shell, never a turn that ends after it — and "park it, let
it run, mark it when it finishes" is the case the mark exists for. This is
the same reading `rebuild_open` gives such a pane. No tmux call is added; the
tick's own inventory answers, and a stale one (`panes_fresh == false`)
answers no. `Enter`, `v`,
`s` and `t` also mark the selected row seen at the keypress, whatever the verb
then does. A poll that finds a row finished while its pane is on screen mints
a SEEN rather than nothing — when it saw the turn end, and once per look
otherwise (edge-triggered: an id re-arms when its pane leaves the screen).
A look that begins between two polls at a row the latest poll found finished
gets the same once-per-look seen from tick step 4c, but only from a TRUSTED
snapshot: the sidebar's poll gate is open (an off-screen sidebar's snapshot is
too old), and the row's provider's most recent poll succeeded and returned it.
After a failed poll, or for a Codex row an incomplete observation kept from
cache, the look mints nothing and keeps its edge, so the next good poll takes
it. That watermark is what stops another tab's older running stamp from
marking a turn the operator has already read. Otherwise a seen is minted only
for an id in the folded set.

A look at a row whose trusted snapshot has it RUNNING (a seen minted here, or
its pane on screen at a tick) reads an earlier turn's mark, not the turn in
progress: it raises `last_running[id]` strictly above every stamp folded so
far, so the add that closes that turn outranks the look's seen, whichever tab
minted it. An untrusted snapshot raises nothing, so an off-screen sidebar
still holding an older running stamp keeps losing to the seen.

**Retirement.** An id of either provider in my fragment (or in
`last_running`, or a stopped Codex thread) absent from two consecutive
COMPLETE observations of its own provider loses its ops and its entry, as
§11.3. Strikes are kept per provider,
so a Claude poll never resets a Codex strike or the reverse; an incomplete,
failed or skipped observation neither adds nor clears one. A Codex thread is
absent when the provider's row cache after a complete observation lacks it:
a thread deleted from ccmux but still returned by the server counts as absent,
and a hidden import is never listed. Codex unread ops retire, unlike Codex
dismissals (§12.9): retiring one costs at most a mark on a thread that has left
the listing window, while keeping them would fill the fragment with
tombstones.

`UNREAD_OPS_MAX` (128 ops, about 13.5 KB worst case under the ~16 KB
`set-option` wall) bounds a fragment. Overflow evicts the OLDEST seen
tombstone, and an add — the lowest-ranked other than the op being pushed —
only when no tombstone is left. Tombstones accumulate in normal use (one per
finished session viewed), so evicting adds first would leave a full fragment
holding about one live mark at a time; an evicted tombstone costs only the
rare re-mark under Limits below. An incoming op that one of my own ops on its
id outranks is refused (it can never win the fold, and would only cost a
slot), and one that is accepted first drops my own ops on its id.

**Degraded** (no tmux): the log and the fold are in memory only, nothing is
flushed, there is no pane inventory, and only `Enter`/`v`/`s`/`t` clear a mark.

**Limits**, stated plainly:
- A mark lags the real turn end by up to one `claude agents` poll interval.
  The idle ladder (§4.2) climbs while a row stays busy — the fingerprint does
  not change between two busy polls — so on a still fleet that is up to
  `IDLE_MAX` (30 s). Codex's ladder behaves the same. Poll policy is
  deliberately unchanged.
- A turn that starts and ends between two polls is never seen running and is
  never marked. With no ccmux window on screen nothing polls at all, so the
  lag is then unbounded and a turn wholly inside that gap is never marked.
- Running stamps are in memory: a turn that ends between a sidebar's exit (or
  `R`'s exec) and the new process's first poll is not marked.
- A turn watched to its end can still be marked. The on-screen tab's last
  poll saw the row running and its ladder had grown (up to `IDLE_MAX`); the
  turn ended during the look, and the operator left before that tab polled
  again. Nothing then knows whether the end fell inside the look, so no seen
  is minted, and a tab that saw the row running EARLIER mints its add when it
  next polls. Minting a seen on leaving instead would lose every mark for a
  turn left running and ended before the next poll; closing the gap either
  way needs a poll on leaving, which poll policy does not take. The raise
  under Seen errs the same way: a turn that ended after the last poll but
  before a look at it is marked when the operator leaves before the next one.
  With two sidebars polling at once (two clients), the raise can also lift
  one sidebar's ladder-stale running stamp past the watermark the other
  minted on finding the row finished, so the watermark does not stop that
  mark either. The same lift can carry that sidebar's stamp past a seen for a
  mark already read, so the row is marked again when that sidebar next polls
  it finished.
- A seen another tab mints for a look after the on-screen sidebar's last tick
  inside it (or for a look too short to hold one) is not raised past: the
  turn running during that look is not marked when it ends.
- A Codex thread stopped with `Ctrl+X` that starts a new turn before any poll
  finds it not running is not marked when that turn ends.
- A pane latched `@ccmux_detached` never reads a mark, even when its last
  output is the end of the turn (parked after the turn ended): `Enter`, or
  resuming the pane, clears it.
- An evicted seen tombstone (the cap takes the oldest first) or a retired
  one can let a sidebar still holding an even older running stamp for that
  session mark a row the operator has already read — after eviction, or if a
  retired session (a Codex thread back inside the listing window, say)
  reappears.
- Reaching `done` does not end a `claude attach`: a `done` row keeps its
  worker (`pid` present, PROBE-FINDINGS §1), and the measured ways the client
  ends are `Ctrl+Z`, `claude stop` and `claude respawn` (`Session <id> has
  exited.`, PROBE-FINDINGS §§2–3). Whether the worker's later exit to dormant
  (`pid: null`) also ends it is unmeasured; a pane latched `@ccmux_detached`
  never counts as viewed either way.

---

## 12. Codex sessions — v1 amendment

**This section amends §§0–11 where it says so; the remaining Claude contract
stands.** It is grounded in [PROBE-FINDINGS §9](PROBE-FINDINGS.md#9-codex-app-server-probes--2026-09-16)
and [§10](PROBE-FINDINGS.md#10-codex-archive-probes--2026-09-17), including
the reviewed corrections, and describes the implemented branch contract.

### 12.1 Scope and ownership (§§2, 3.3, 8, 10.3)

**Session actions update (2026-10-21):** This paragraph supersedes the
archive-only and Claude-only creation rules below, including their acceptance
criteria. Codex `Ctrl-x` interrupts an active turn with `turn/interrupt`, using
`thread/read` and the latest `thread/turns/list` entry to address it. Idle and
unloaded rows arm directly. The second press permanently removes the captured
thread through `thread/delete` after the existing fresh idle/unloaded check,
then closes its mapped panes through the shared provider-aware pane cleanup.
Mapped panes no longer refuse deletion. The existing repeat/window protections
remain. Deleted IDs are suppressed until a complete poll omits them; there is
no unarchive action. In the Codex section, `n` captures Codex in the existing
cwd/task form, prefills the selected cwd, and sends `thread/start` followed by
`turn/start`. It uses server defaults and selects the returned full thread ID
on a later poll. Other sections keep Claude creation. Start/stop RPCs have a
10-second deadline; polling and deletion retain their one-second deadline.

Codex uses ONE configured app-server endpoint per ccmux workspace. Local
defaults enable it when the default token file exists (§12.2); an explicit
empty URL disables it.
v1 adds listing, grouping, filtering, navigation, `a`, `d/u`, `r`,
`Enter/v/s/t` remote attach, `x`, and the two-press guarded archive in §12.8.
The official Codex TUI owns every other conversation mutation. The sidebar
owns its pane and dismissal records.

**The production Codex write set is exactly `thread/read` plus
`thread/archive`.** The read is a mandatory fresh precondition check; it is
not a mutation. There is no Codex creation, stop, interrupt, hard delete,
logs, restart, or undo verb.
No filesystem database/session-index reader, daemon discovery/start, service
management, Unix transport, persistent subscription, poll thread, async runtime,
or external websocket-helper process. In particular, `thread/start`,
`turn/start`, `turn/interrupt`, `thread/resume`, `thread/unsubscribe`,
`thread/unarchive`, and `thread/delete` are NOT sidebar RPC methods.
The lifecycle probes used mutations on disposable threads; production v1 does
not inherit authority beyond the one archive transaction.

R1–R3 and §11.4 apply unchanged to both providers. All pane actions stay on the
configured tmux socket and inside the ccmux session. No process discovery or
`/proc` scan is added for Codex. Client termination is limited to the mapped
pane-close path (§12.8); never kill a client by PID or touch its server.
R4's Claude confirmation gates remain. Codex uses the separate local arm,
fresh-read gate, and mutation ceiling in §12.8.

### 12.2 Configuration and propagation (§§1.1, 3.5, 8.10–8.11)

Add these global CLI options, accepted by the launcher and `sidebar`:

| Option | Environment fallback | Default / precedence |
|---|---|---|
| `--codex-url <URL>` | `CCMUX_CODEX_URL` | `ws://127.0.0.1:8965`; flag, environment, default |
| `--codex-token-file <PATH>` | `CCMUX_CODEX_TOKEN_FILE` | `$XDG_CONFIG_HOME/agents/codex-serve.token`, else `$HOME/.config/agents/codex-serve.token`; flag, environment, default |
| no new binary flag | `CCMUX_CODEX_BIN` | `codex`; one executable, not shell text |
| no new flag | `CCMUX_CODEX_IMPORTS` | `hide`; exactly `show` lists Claude-transcript imports |

**Unprompted threads are hidden.** `codex --remote` without `resume` starts
a thread on startup, and the server keeps it loaded after that client quits,
with no name, no preview and no history row: a row with nothing to open. A
loaded thread read through `thread/read` that is idle with a blank `name` and
`preview`, and whose `updatedAt` is inside the history window, is skipped.
The state DB holds a thread once it has a user message, so history would
have returned a prompted one; a history row, or a read row older than the
window, is never skipped. A skip is not a cached exclusion: the thread is
read again every poll, and a name, a preview or a non-idle status lists it.

**Claude-transcript imports are hidden by default.** Codex Desktop imports
Claude Code conversations as threads. They record no `model` and no
`reasoningEffort` — every thread a Codex client works in records both — and
they duplicate rows the sidebar already lists from Claude, under the same
names. A row whose `model` AND `reasoningEffort` are absent or null is
excluded as `Imported`, after the ephemeral, parent and source rules so a
source exclusion still outranks it, and the exclusion is contradicted the
moment the row records either field. `CCMUX_CODEX_IMPORTS=show` lists them;
any other value, including unset and an empty string, hides them. The
resolved answer is carried to panes and restarts in the launch environment
beside `CCMUX_CODEX_BIN`, so a child never re-decides from its own
environment. Hiding is a listing rule only: it changes no verb, no dismissal
record and no pane map.

Resolve URL and token path independently. A PRESENT flag wins over a PRESENT
environment value, including an empty string; only an absent value falls
through to its default. An empty effective URL means OFF. Return canonical
OFF before constructing or probing a default token path: do not read a token,
resolve a hostname, inspect Codex state, prepare a client, connect, or show a
Codex error, even if a token-file variable is present.

The default token root is a non-empty `XDG_CONFIG_HOME`, then a non-empty
`HOME` plus `.config`. With neither root, fully defaulted settings resolve to
OFF without an existence probe. When BOTH URL and token path came from their
defaults, probe only whether that token path exists. A missing path resolves
to the same canonical OFF: no preparation, DNS, credential read, diagnostic,
Codex help, or Codex polling. This existence probe is not a credential read.
If either option was explicit, do not apply the quiet gate: an explicit URL
with a missing default token, or an explicit token with the default URL,
remains enabled and reports the normal configuration/credential failure.
A present default token also enables Codex, so a down server remains loud.

Run this gate once when `main` resolves settings. Propagated child settings
are explicit and do not re-probe or re-decide the defaults. A default token
created after resolution takes effect in a newly launched process, not by an
automatic poll in the existing process. Claude-only windows keep byte-identical
v1 maps (§12.9). Two §12.6 changes ALSO apply to Claude-only users: standing
poll errors occupy one truncated footer line, and first
failure/recovery-to-failure/category changes queue guarded, rate-limited
diagnostic flashes, with failed explicit `r` exempt from the cooldown. Other
Claude polling, row-retention, and verb behavior remains.

**v1 accepts only loopback `ws://`.** URL syntax validation requires a host
that is either `localhost` (case-insensitive, NO trailing dot), an IPv4
literal in `127.0.0.0/8`, or IPv6 `[::1]`. Reject other hostnames even if
they resolve to loopback: the official CLI rejects their authenticated
`ws://` attach too. Reject userinfo, query, and fragment. No `wss://`, TLS
stack, server discovery, or alternate endpoint fallback is added in v1.

An invalid URL is a Codex configuration error BEFORE DNS, credential-file IO,
a connection, or an attach command. Its diagnostic is
`codex url must be loopback ws:// (localhost, 127.0.0.0/8, or [::1])`;
Claude keeps working. `prepare` must also reject an empty resolution or ANY
non-loopback address returned for `localhost`, before reading/sending the
token. A known non-loopback resolution also refuses attach until a successful
`r` preparation; report `codex localhost resolved outside loopback — open unavailable`.
Ordinary credential/read/resolver failures keep §12.8's TUI retry path.

Codex 0.154.0 allows its token option only with loopback `ws://` or
`wss://`; accepting arbitrary cleartext hosts would make listing and attach
disagree and expose the sidebar's bearer. For a remote server, the operator
can run `ssh -N -L 8965:127.0.0.1:8965 host` and configure ccmux with
`ws://127.0.0.1:8965`. ccmux does not start or manage the tunnel.

Loopback limits routing; it does not authenticate the listening process. If
the configured app-server is down, another process that binds that loopback
port receives the `Authorization: Bearer` header on the next automatic poll
and roughly every 10 seconds once failure backoff engages. A same-uid process
could already read the token file, but on a shared multi-user host another user
may be able to claim the unbound port. Run shared-host sidebars with
`--codex-url ''` or `CCMUX_CODEX_URL=` unless that endpoint is trusted.

The token-file path defaults as above and is otherwise required for an enabled
configuration. Thus `--codex-url X` without a token flag or environment value
uses the default token path. Make the path absolute against the launching
process's cwd once and carry it as a path. During preparation, reject a
non-regular or unreadable file, or an empty credential, as a Codex failure.
Remove trailing LF as shell command substitution does; reject any remaining
CR/LF. No credential bytes may enter Debug/Display, errors, argv, tmux options,
logs, or fixtures.

The non-secret configuration surface is authoritative:

```rust
// src/codex.rs
pub struct CodexConfig {
    pub url: String,
    pub token_file: std::path::PathBuf,
    pub bin: String,
}

/// Private prepared addresses, credential, and polling bookkeeping (§12.5).
/// Never serialized or Debug-printed.
pub struct CodexClient { /* private */ }

/// Carries only a bounded, redacted diagnostic, never a raw transport error.
#[derive(Debug)]
pub struct CodexError { /* private */ }
impl CodexError {
    pub fn diagnostic(&self) -> &CodexDiagnostic; // category + text (§12.5)
}
impl std::fmt::Display for CodexError {}
impl std::error::Error for CodexError {}

pub fn prepare(config: &CodexConfig) -> Result<CodexClient, CodexError>;
pub const POLL_TIMEOUT: std::time::Duration =
    std::time::Duration::from_millis(1000);
pub const HISTORY_DAYS: i64 = 7;
```

**Prepare lazily inside the first due Codex attempt in `tick()` (§12.5).**
`main` resolves only non-secret settings; it does no DNS or credential-file
IO. `first_frame` must already have drawn before preparation. Only Codex's
PROCESS-START force is gate-conditioned: an offscreen/detached process started
by the launcher, `t`, heal, or `R` waits for the visibility wake-up edge unless
another force intervenes. Explicit `r`, post-verb, and wake-up forces outrank
the gate and backoff; they may trigger first preparation too. `prepare` opens
no app-server connection. Claude's forced first poll is unchanged.

Memoize the preparation result, success OR failure. Automatic attempts never
prepare again: a prepared client retries on the normal poll backoff; without
one, a due attempt reports the memoized preparation failure. Skips do neither.
This keeps automatic retries free of DNS/file IO, including auth failures.

**Explicit `r` requests fresh preparation before its forced Codex poll.**
Set a pending reload flag in the key handler; consume it inside the next
tick, not in the key handler or inline `act_force_refresh`. This force runs
through a shut gate. Coalesce repeated pending requests. Post-verb refreshes
and visibility wake-ups force polling but do not reload preparation. A
successful reload atomically replaces the client's prepared addresses/credential
while preserving its §12.5 polling bookkeeping for this fixed endpoint. A
failed reload keeps the previous client, if any, and reports the preparation
failure for that attempt; do not immediately hide it with a poll using the old
client. Later automatic attempts may use that old client's verified loopback
addresses. A rejected non-loopback reload reads no new token and connects to
none of the new addresses; its attach refusal survives a successful old-client
poll and clears only after successful `r` preparation. Without a prior client,
a rejected initial preparation makes no connection. `r` can retry that too.

Both initial preparation and explicit reload are OUTSIDE the 1,000 ms RPC
deadline but INSIDE the tick's elapsed-time measurement. DNS/filesystem
latency remains unbounded. The existing `SLOW_TICK` drain must cover
preparation plus both providers' polls, discarding keys buffered during a slow
tick before they can act on the refreshed list. Never move preparation before
`first_frame` or outside that measured window. No optional automatic token
re-read is included in v1. `R` is still the global restart; its new process
prepares lazily as a consequence of exec, not as the credential-recovery verb.
The pane wrapper independently reads its token file on each attach attempt.

**Propagate the resolved answer, not the ambient environment.** Launcher
creation/heal, `t`, self-`R` exec, and other-sidebars' `R` respawns carry the
effective URL, absolute token-file path, and binary choice. Generated commands
pass URL/path as quoted `--flag=value` CLI words, so a leading `-` in a
value cannot become an option. Validate the URL before forwarding: replace any
rejected non-empty URL with the fixed invalid value `invalid`, preserving the
Codex configuration error without exposing userinfo/query credentials in argv.
Set the resolved `CCMUX_CODEX_BIN` for the child. With `env`, use a fixed
`/bin/sh -c 'exec "$0" "$@"'` trampoline before the executable and argv: `env`
otherwise mistakes executable paths containing `=` for assignments.
OFF is explicit: `--codex-url=` overrides a stale URL in tmux's environment.
`R` probes support for these flags before exec (§8.11), so pre-Codex binaries
are refused even when OFF; dropping the flags would lose that override.
Defaults which pass the quiet gate propagate as explicit URL/token flags;
quietly gated OFF propagates the explicit empty URL and token path. A child
therefore never re-evaluates the parent process's default-file decision.
No token value is forwarded. Existing width/theme/socket/interval and restart
handoff rules remain. Self-exec canonicalizes these Codex options instead of
relying on the original argv having contained environment-derived settings.
As today, `R` gives other sidebars the invoking sidebar's effective settings.

The endpoint is fixed for the workspace. Changing it is not a pane migration;
use a separate ccmux session for another endpoint. `R` never rewrites the
commands of already-open Codex panes.

### 12.3 Provider, identity, and state (§§0, 3.1–3.5)

The module boundary changes are explicit: `model` owns `Provider`;
`tmux` may now consume that model type. New `codex` consumes `model` and owns
configuration types, the bounded transport, Codex parsing, and guarded archive
transaction. New `settings`
consumes `CodexConfig` and `tmux::sh_join`; it owns non-secret resolution and
propagation. `agents` may consume `CodexConfig` and `PaneEntry` for the
provider-dispatch builders below, alongside its existing model types and
`sh_quote`. `app` integrates both poll sources and consumes resolved settings;
`main` resolves those settings; `app::tick` owns lazy preparation. Neither
`model` nor `codex` imports `tmux`, `agents`, `app`, or `settings`; no dependency
cycle or new process/thread owner is added.

The following additions are authoritative; existing fields remain:

```rust
// src/model.rs
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash,
         serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider { #[default] Claude, Codex }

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
    pub updated_at: i64,             // epoch milliseconds; window eligibility
    pub runtime: CodexStatus,        // preserves known AND unknown flag strings
}

// Session gains:
// pub provider: Provider,
// pub codex: Option<CodexMeta>,
// State gains:
// Unloaded,

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Blocked = 0,
    Working = 1,
    Idle = 2,
    Completed = 3,
    Codex = 4,
}
impl Group {
    pub fn title(self) -> &'static str; // adds "Codex"
    pub fn all() -> [Group; 5];        // Blocked, Working, Idle, Completed, Codex
    pub fn next(self) -> Group;        // same order, Codex wraps to Blocked
    pub fn prev(self) -> Group;        // reverse, Blocked wraps to Codex
}
```

Every Claude parser result has `provider=Claude, codex=None`. Every Codex
result has `provider=Codex, codex=Some(...), kind=Background, pid=None`.
`Background` here permits the shared row/pane UI; it is not evidence of a
Claude worker. `has_worker()` remains the Claude pid-presence question and
returns false for Codex. No Codex eligibility decision calls it.

**Keep `session_id: String` as the key.** For Codex it is the full
`Thread.id`, preserved for addressing. NEVER copy `Thread.sessionId` into
it: that value is shared by threads in a session tree. Never address by a
short ID or infer provider from a UUID version. A non-empty UUID-form
`Thread.id` is required; a malformed address drops the row and makes the
observation incomplete. The displayed/filterable `Session.id` is the last
eight hex digits, lowercased, with UUID separators excluded. UUIDv7 heads were
shared on the probed host. Claude keeps its existing short ID.

Provider accompanies every session, pane entry, captured verb target, and
hidden op. A lookup for a Session/PaneEntry must match its provider as well
as its full key. A same-key/different-provider conflict is refused and reported,
never overwritten or routed to Claude. This adds routing checks, not a new
composite key throughout app.rs.

**Provider grouping precedes every state/status rule.**
`Session::group()` returns `Group::Codex` for `provider == Codex`,
including blocked, unloaded, unknown, and systemError rows. Claude retains
§3.1's resolution order. Walk the groups as Blocked, Working, Idle, Completed,
Codex. Empty groups emit no header or spacer, so a Claude-only list is
unchanged. A blocked Codex thread stays in Codex; it is never hoisted into
the Claude Blocked group.

Within Codex, sort by the state rank below ASCENDING, then `started_at`
DESCENDING, then full `session_id` ASCENDING. This puts requests for the
operator first and unloaded rows last without splitting the provider section.
Claude keeps its existing creation-time/id ordering.
Codex normally uses `started_at = Thread.createdAt * 1000`; §12.5's
step-3-only display anchor is the exception for read-time fallback metadata.
Displayed age and the within-rank time ordering are creation-based, not
last-turn age. The seven-day window uses fresh `Thread.updatedAt * 1000`
separately, with checked integer conversion.
Display `Thread.cwd` exactly through the existing path shortener. Do not
substitute the pane cwd, launch thread's cwd, or the last turn's cwd.
Use nonblank `Thread.name`, else the first nonblank line of `Thread.preview`,
else `Codex <display-id>`; strip terminal controls before rendering.

State mapping is resolved in this order. Flag arrays are sorted/deduplicated
for stable equality/fingerprints, while every unknown value remains available
to drift reporting.

| Codex runtime value | Shared status / state | Group | Rank | Glyph / meaning |
|---|---|---|---|---|
| `notLoaded` | Idle / Unloaded | Codex | 4 | `◇`, unloaded; resume via TUI |
| `idle` | Idle / None | Codex | 2 | `○`, ready for input |
| `systemError` | Unknown("systemError") / None | Codex | 3 | `?`, runtime error |
| `active` with either known blocking flag | Waiting / Blocked | Codex | 0 | `▲`, needs the operator |
| `active` with an empty flag array | Busy / Working | Codex | 1 | `●`, working |
| `active` with only unknown flags | Unknown(raw flags) / Working | Codex | 1 | `?` in `p.purple`, unrecognized active refinement |
| unrecognized status tag | Unknown(raw tag) / None | Codex | 3 | `?`, unrecognized state |

Known blocking flags are exactly `waitingOnApproval` and
`waitingOnUserInput`. **A known blocking flag wins even when unknown flags
are also present.** The row keeps state Blocked/`▲` and rank 0 inside
Codex; report the unknown flags separately through `note_drift`.
Unknown-only flags must not become Blocked; the known `active` tag keeps
the Working rank (1) inside Codex. Pin the representation to
`Status::Unknown(raw flags)` plus `Some(State::Working)`, so drift labels it
as status, not state. Blocked still wins before the glyph's `?` fallback.
A missing/malformed status object or malformed active flag array is a dropped
row, not `idle`; extra unrelated JSON fields are ignored.

`State::Unloaded` stays in Codex, last by state rank, with its own glyph
and text. It asserts only “not loaded in this server”.
It says nothing about the last turn's success or a writer in another runtime.
`systemError` keeps a visible `?` and a provider-labelled warning; it is a
valid row, not a failed poll and not a stopped thread.

### 12.4 RPC contract (§3.3)

Use a small synchronous Rust WebSocket JSON-RPC client (tungstenite's
synchronous API with explicitly constructed TCP connections/timeouts).
One new connection per Codex poll or archive transaction, closed/dropped
before returning. Do not call a library convenience connector that performs
unbounded DNS or hides a per-request timeout reset on the UI thread.

The only outbound request methods and their complete v1 parameters are:

| Method | Parameters |
|---|---|
| `initialize` | `{"clientInfo":{"name":"ccmux","version":<ccmux version>},"capabilities":{"experimentalApi":true}}` |
| `thread/loaded/list` | `{"limit":100,"cursor":null}`; replace cursor on subsequent pages |
| `thread/list` | `{"limit":100,"cursor":null,"sortKey":"updated_at","sortDirection":"desc","archived":false,"sourceKinds":["cli","vscode","exec","appServer","unknown"],"modelProviders":[],"useStateDbOnly":true}`; replace cursor on subsequent pages |
| `thread/read` | `{"threadId":<full Thread.id>,"includeTurns":false}` |
| `thread/archive` | `{"threadId":<full Thread.id>}`; successful response is exactly `{}` |

Send the `initialized` notification with `params:{}` after successful
initialization. No `cwd`, `searchTerm`, `sectionId`, or `originators`
filter is sent: this is the configured server's fleet, not the launching cwd.
No `model/list`, turn/item-history read, resume, unarchive, or unsubscribe is needed.
Bearer authentication is an HTTP upgrade header from the private prepared
credential; it is never a URL parameter.

Dispatch by FIELD PRESENCE, not truthiness: `method+id` is a server request,
`method` without `id` a notification, `id` without `method` a response.
ID `0` and string IDs are valid. Match responses to requests; an error response
is not data. Ignore notifications as a source of session rows. Neither the
lister nor archive connection EVER answers a server request: write no reply,
whether result, error, approval,
auth refresh, or tool output. Never run a requested tool. Ignore the request
and continue awaiting our own read responses within the SAME deadline.
The request alone does not make valid listing data incomplete; a flood that
uses up the budget does. Do not log raw messages/headers in an error.

An error reply is not neutral: app-server pending callbacks can resolve on
the first response, and an approval error is treated as denied. Broadcast
`account/chatgptAuthTokens/refresh` can reach non-subscribing clients too;
either connection's error could defeat the owning client's answer. Sending
nothing preserves the owner’s chance to answer. This is why the usual JSON-RPC
unknown-method error is deliberately NOT sent.

The archive transaction opens a fresh connection and performs, in order:
`initialize`, `initialized`, `thread/read(includeTurns:false)`, and only when
the returned thread has the captured ID and a status tag that still matches the
row re-checked at settle — exactly `idle` for an Idle row, exactly `notLoaded`
for an Unloaded row — one `thread/archive`. `notLoaded` -> `idle` is the only
visible sign that a client attached outside ccmux since the last poll, and an
attached TUI breaks silently on archive. The reverse, an Idle row whose fresh
read is `notLoaded` after the idle unload, is refused too; the operator retries
after the next poll. `active` with any flags, `systemError`, an
unknown/malformed status, a status that does not match the row, or a
mismatched thread identity is a state change and reaches no archive request.
A matching read without a valid `updatedAt`, or any error, also reaches none.
Do not parse RPC error message text and never retry `thread/archive`
automatically. Ignore broadcast notifications and server requests exactly as
the poll connection does. A successful archive response removes the row from
the local provider cache immediately and tombstones the ID with the fresh
read's `updatedAt`; clear its immutable exclusion/read-order bookkeeping so
cached metadata cannot resurrect it. Archive leaves `updatedAt` unchanged,
drops the ID from `thread/list archived:false` at once, and unarchive bumps
`updatedAt` (PROBE-FINDINGS §10). The tombstone therefore suppresses every
row for that ID, including a lagging loaded/read result, until a complete
authoritative union omits the ID, or until any observation, complete or not,
lists the ID in the `archived:false` history with a different `updatedAt`,
which is a rediscovery. Only a confirmed `{}` creates a tombstone.

Require the server identity/version supplied by `initialize` to be a string,
but production v1 does not retain or display it. The opt-in live harness records
it separately as compatibility evidence. The installed CLI's generated schema
is NOT a capability test: probes used
CLI 0.154.0 with server 0.153.4, whose `thread/list` lacked `originators`.
Use the actual responses to the subset above; an unsupported method/parameter
degrades Codex. Do not retry with a scan-and-repair listing, private storage,
another endpoint, or an implicitly started daemon.

### 12.5 Poll budget, union, and completeness (§§4.2, 9)

`CodexClient::poll` and the observation it returns are authoritative:

```rust
// src/codex.rs; Session remains in model.rs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexFailureKind {
    Configuration, Credential, Connection, Authentication,
    Timeout, Protocol, Incomplete,
}
#[derive(Debug, Clone)]
pub struct CodexDiagnostic {
    pub kind: CodexFailureKind,      // assigned at the failure's origin
    pub message: String,             // redacted, at most 120 characters
}
pub struct CodexObservation {
    pub sessions: Vec<Session>,      // eligible rows actually observed
    pub complete: bool,              // complete for THIS window + loaded union
    pub cutoff_ms: i64,
    // Provenance for start-time stabilization, including the cutoff page.
    // Contains only IDs whose metadata came from this attempt's thread/list.
    pub history_metadata_ids: BTreeSet<String>,
    pub diagnostic: Option<CodexDiagnostic>, // present iff incomplete
}
impl CodexClient {
    // Same effective endpoint; no IO. Keep exclusions and read-attempt order.
    pub fn replace_prepared(&mut self, prepared: CodexClient);
    pub fn poll(&mut self, now_ms: i64) -> CodexObservation;
}
```

**One 1,000 ms monotonic deadline for the whole Codex poll.** Start it before
TCP connect, after any §12.2 preparation. Charge every address attempt,
WebSocket upgrade, initialization, request write, response/notification/request
handling, page, metadata read, and close against the SAME deadline.
Socket read/write/connect timeouts use only the remaining budget. A
deadline-aware stream must re-check it before EACH underlying read/write,
including inside upgrade/frame decoding loops; a peer sending fragments must
not renew the budget. A per-call one-second timeout is not this contract.
At expiry, stop sending, drop the connection without waiting for a close
handshake, and return incomplete with the rows already decoded. No additional
grace period is added for cleanup. Decode/response handling must check the
deadline too; apply bounded WebSocket message sizes.

Measured cold-connection p95 was 422.5 ms. One second gives more than twice
that headroom while capping the new provider's recurring contribution to a
synchronous input stall. With the measured 210 ms Claude poll, an ordinary
combined pass costs about 0.63 s. Codex being enabled accepts that cost.
A timed-out Claude child can still consume its existing 5 s budget before
this one-second budget. Preparation has NO latency bound: DNS/filesystem IO
is outside that RPC deadline but inside the timed tick (§12.2). Keep the
existing slow-tick buffered-input drain over the WHOLE tick.

The fresh archive connection uses the same single **1,000 ms** deadline from
TCP connect through upgrade, initialization, read, optional archive response,
and close. Preparation/DNS/credential IO remains outside that deadline. A
timeout after sending archive is still a failure, never inferred success; the
next forced poll settles the visible state. The UI thread performs this bounded
transaction only after the second qualified `Ctrl-x` press.
No background thread is introduced to hide the stall.

**The existing ladder applies per provider; forces have explicit precedence.**
The tmux visibility inventory and flat tick cadence are shared. Each enabled
provider has its own last-attempt time, force state, fail streak, idle streak,
fingerprint, and last good rows. Use §4.2's same idle ladder (four unchanged
complete observations, then doubling to 30 s) and failure interval (10 s after
three failures);
its effective interval is `max(idle_interval, fail_interval)`.
When both are due in one tick, poll Claude then Codex, including any pending
Codex preparation in its turn. A failure of either does not skip the other.
A partial Codex observation or preparation failure counts as a failure for
its backoff and resets its idle ladder; a complete observation clears only
its own failure. A skipped provider attempt changes none of these counters.

For enabled Codex, the due predicate is, in this order:

1. A pending explicit `r`, post-verb refresh, or visibility wake-up force
   makes the attempt due, THROUGH a shut gate and either backoff.
2. Otherwise, `watchers()` other than `Onscreen` or `Unknown` makes it
   not due. Do not consume the process-start force on this skip.
3. Otherwise, a pending process-start force makes it due; without a force,
   compare time since its last attempt with its effective interval.

Track the process-start force separately from the other causes. On any actual
attempt consume the forces it satisfies, including startup; an initial `r`
prepares only once. A hidden `R`-respawned sidebar therefore defers Codex's
startup preparation/poll while Claude still takes its forced first poll.
The next visibility wake-up forces an attempt. An explicit `r` or post-verb
force arriving first also runs while hidden. This is the ONLY departure from
§4.2's force-before-gate rule; automatic timer attempts remain gated.

An ordinary keypress collapses both idle ladders but does not force either
connection. Only explicit `r` also owes a preparation reload and a diagnostic
if the attempt fails (§§12.2, 12.6). Carry that user-request flag until its
forced attempt runs; do not gate it away. Refreshing panes, rebuilding rows,
pinning width, and flushing tab state still run when neither provider is due.

**Codex's idle fingerprint is a projection, not `Session::hash`.** Order rows
by full `Thread.id`, then hash provider, full ID, parsed name, cwd, shared
status/state, and normalized `CodexStatus` (including sorted unknown flags).
Leave out `started_at`, `CodexMeta.updated_at`, cutoff, age text, metadata
provenance, and display-only group/row ordering. Apply every returned row
even when the fingerprint is unchanged: this hash controls only the ladder.
A timestamp-only change does not reset it; a row/name/cwd/status/flag change
does. Claude retains its existing fingerprint.

**One attempt constructs this union, in this order:**

1. Fix `cutoff_ms = now_ms - 7 * 24 * 60 * 60 * 1000` for the entire attempt.
   Follow `thread/loaded/list.nextCursor` to null; keep the unique full IDs
   as `L`. A first page is not a complete loaded census. Only a COMPLETE
   loaded traversal permits evicting per-ID bookkeeping for IDs absent from
   `L`; a partial traversal supplies no such evidence.
2. Follow the DB-only `thread/list` cursors in `updated_at desc` order.
   Keep the fetched metadata, including any old rows on the last fetched
   page, for reuse and record its provenance in `history_metadata_ids`.
   Stop at null or after a valid descending page crosses strictly below the
   cutoff. Rows exactly at the cutoff are in-window. The eligible history
   half `H` contains only rows at/after the cutoff.
   Seven days is a product choice: a week of reviewable work survives both the
   historical 30-minute and current approximately 60-second measured idle
   unloads, while the history walk has a fixed horizon.
   There is no extra history-window flag in v1.
3. For IDs in `L` without fetched metadata or a cached exclusion below, call
   `thread/read(includeTurns:false)`. Order reads LEAST-RECENTLY-ATTEMPTED
   first: never-attempted IDs first, then an increasing attempt sequence;
   break ties by full ID. Advance the sequence when a request is actually
   attempted, including one that fails or exhausts the deadline. Unread IDs
   keep their place for the next attempt. Do not load or subscribe.
4. Deduplicate by valid full `Thread.id`; apply this persistent/top-level
   filter to BOTH `L`'s metadata and `H`, BEFORE validating eligible-row
   fields. An affirmative `ephemeral == true` OR non-null `parentThreadId`
   is sufficient immutable exclusion, even with an unfamiliar source.
   Otherwise classify `Thread.source` by its outer branch:

   - Eligible source: exactly one of the strings
     `cli|vscode|exec|appServer|unknown`. Eligible rows must also have
     `ephemeral == false` and absent/null `parentThreadId`.
   - Deliberate exclusion: an object whose ONLY key is `subAgent`, WHATEVER
     its value, or whose only key is `custom` with a string value. Never
     require a current-schema `SubAgentSource` subtype to exclude a subagent;
     a newer subtype is still outside scope. `ThreadSourceKind` cannot return
     custom sources in history; including them through `L` alone would make
     them disappear on idle unload. All these exclusions are cacheable and
     cause NO parser loss, drift, failure backoff, or degradation.
   - Unrecognized, absent an earlier sufficient exclusion: any other string,
     unknown/extra source-object key, or malformed branch, including
     `{"custom":1}`, `{"custom":"x","extra":1}`, and
     `{"subAgent":"review","extra":1}`. Report drift, skip, and mark
     incomplete. Unknown nested subAgent values alone NEVER take this path.

   A sufficient exclusion does not need otherwise-unused row fields to parse;
   a malformed identity/envelope still cannot supply exclusion coverage.
   `forkedFromId` alone does NOT make a thread a subagent: an ordinary TUI
   fork is eligible.
5. Convert the remaining union to Sessions using §12.3. Loaded membership is
   an inclusion reason, not a status value: use the latest returned
   `Thread.status`, even if a thread unloaded between steps 1 and 3.

**Cache only immutable exclusion verdicts as coverage.** `CodexClient` keeps
a process-local cache keyed by valid full ID for any sufficient exclusion
in step 4: `ephemeral == true`, non-null parent, any sole-key subAgent object,
or a sole-key custom object with string value. A cached exclusion covers that
loaded ID without a new metadata read. A parser error, failed read, or
unrecognized source WITHOUT sufficient exclusion evidence never covers an ID.
Fresh fetched metadata still undergoes step 4; evidence contradicting a cached
verdict invalidates that verdict and makes the attempt incomplete. An
unfamiliar nested subAgent value or source on an independently excluded row
is not such a contradiction.

Drop an exclusion and its scheduling record when a complete `L` no longer
contains its ID. Do not infer that from a partial census. A new process starts
without this bookkeeping; successful `r` preparation for the fixed endpoint
preserves it through `replace_prepared`. Otherwise repeated manual refreshes
could reset the fair-read order forever. The UI row cache is separate. Never reuse an eligible row's old status/timestamps as THIS poll's
coverage. Every eligible loaded ID missing fetched history metadata needs
a fresh read for a complete attempt. A complete attempt must cover every ID
in `L` through current metadata or an immutable exclusion. When attempts reach step 3 with time for a read, fair scheduling lets pending
IDs advance. It does not turn readings from different attempts into a complete
snapshot.

**Stabilize read-only fallback start times, without hiding rows.** When a
row's only metadata in this attempt came from step 3, keep its existing
`started_at` while it remains in the UI's Codex row cache; use the first
observed start for a new ID. Accept an earlier server `createdAt` immediately.
Once `thread/list` supplies metadata (in `H` or the fetched cutoff page),
use that server `createdAt`. This is a display-age anchor, not metadata
coverage. Always apply fresh `updated_at` and status. Loaded rows absent
from history remain eligible: an empty thread, empty fork, or index lag is
not a scope exclusion. The fingerprint above cannot mistake read-time fallback
timestamps for work.

Missing/invalid IDs, failed metadata reads, malformed envelopes/JSON,
repeated or invalid cursors, non-descending history, conflicting duplicate
rows, protocol errors, and deadline expiry make the attempt INCOMPLETE.
For rows not covered by a sufficient step-4 exclusion, missing/invalid
cwd/timestamps/ephemeral/source and other required fields do too. Identical
duplicate rows are coalesced. An exclusion does not authorize a cutoff:
early history termination still requires valid descending timestamps.
Unknown status/flag STRINGS are retained under §12.3, not dropped.
An ignored server request alone is not incompleteness (§12.4).

**Applying an incomplete Codex observation is an upsert, never a replacement.**
Update/add the valid eligible rows it did return; preserve every other known
row of that provider. Do not age a cached row out merely because time advanced
while observations are incomplete. No new row is invented from a failed read.
A complete observation may replace that provider's row cache, including
removing rows now outside its declared scope; it says nothing about global
deletion. Claude keeps its existing payload-application policy within its
own cache, including the rule that parse loss supplies no absence evidence.
A complete Claude snapshot cannot remove a Codex row or retire a Codex
dismissal, and vice versa. Pane records are reconciled only against
tmux pane existence, never against either provider's listing.

Successful pagination is not a transactional snapshot of a changing server.
Detectable inconsistent results become incomplete; no claim is made that
undetectable concurrent changes cannot transiently alter membership. There is
no destructive action based on such an absence in Codex v1.

### 12.6 Rows, detail text, and errors (§§6.3–6.8, 9)

Keep the four-column gutter and every existing width threshold. When any
Codex rows are visible, the last group is titled `Codex`, using §6.3's
header geometry with
`p.aqua` for its two-cell chip. Title/count styles remain `p.gray` BOLD
and `p.dim`. Its count is the number of visible Codex rows after `/`,
`d`, and `a` filtering. No header is emitted when none remain.

Remove the former two-cell `> ` provider marker: the group identifies the
provider, and those two columns return to the name at every width that draws
one. Gutter/glyph/age rails and ordinary truncation remain unchanged.
`Session.name`, `PaneEntry.name`, captured/flash labels, and fingerprints
are untouched; a literal `>` in a name is still ordinary name content.
Unselected Codex names keep state contrast: Blocked/Working use `p.fg`,
Idle/unknown/systemError use `p.gray`, and Unloaded uses `p.dim`.
Selection still promotes every name to bold `p.fg` (§6.4).

Codex's filter haystack contains `codex`, name, `Thread.cwd`, tail-eight
display ID, and full `Thread.id`; Claude keeps its existing haystack.
Filtering must not require a unique short-ID suffix.

`Unloaded` uses the one-cell hollow diamond `◇` (U+25C7), `p.gray`,
inside the Codex group. It never uses `■` or `✓`.
The selected row's middle detail line is
`id      <tail-eight> codex unloaded`; other Codex states replace the last
word with `idle`, `working`, `blocked`, `systemError`, or `unknown`. When the
line does not fit, `codex` is dropped first — the state is the only place
`systemError` and `unknown` differ, since both draw `?` — so at the 28-column
default every state but `idle` reads `<tail-eight> <state>`, and from 27
columns the state is never cut.
Active with unknown-only flags uses `unknown` here but retains Working
rank inside Codex with a purple `?`. The name and cwd occupy the existing
other two detail lines. Preserve full unknown status/flag values in the
provider-labelled drift warning.

Unloaded rows are always listed (§8.1 amendment: `a` removed); `◇` does not
assert the unloaded turn's outcome. A Codex group emptied by `/` or `d` has
no header or spacer.

Show Codex-specific help additions only when Codex is enabled. Explain the
last Codex group with blocked rows first,
unloaded as “not loaded in this server; Enter resumes; last-turn outcome
unknown”, and the launch-target map limitation (§12.7).
Say “n creates a Claude session; create Codex threads in the Codex TUI”.
Add `C-x ×2  archive ○/◇ thread`. The ordinary footer's pair reads
`C-x archive` while a Codex row is selected; it fits or drops as a whole pair
under the existing width rules. With a Claude row selected, or no Codex row
listed, the footer stays byte-identical with `C-x stop`.

Codex archive messages use the existing transient slot and wrapping rules.
The first eligible press is Warn `Ctrl-x again to archive <label>` and opens
the shared two-second destructive window without RPC. Local refusals are Warn:
`running — not archived`, `state unknown — not archived`,
`close its pane first (x) — not archived`, or the provider's configuration
refusal; outside tmux `not inside tmux — archive unavailable`, and with an
unread pane inventory `pane map unavailable — not archived`.
A window that closes without archiving, and any press refused for
the rest of its two seconds, is Warn `archive window closed — nothing archived`;
`Esc` keeps its own Info `archive window closed`.
A fresh-read rejection is Warn `state changed — not archived`.
RPC/timeout failure is Warn `archive failed: <bounded redacted diagnostic>`.
Success is Info `archived <label>` after the row has already been removed.

Each enabled provider starts `NotYetObserved` in a fresh process: neither
healthy nor degraded, with no standing error. Codex becomes degraded when
preparation/polling fails or its observation is incomplete; OFF has no provider
state or diagnostic. Retain rows and pane actions on degradation.
Missing/down server, authentication refusal, unsupported RPC, and bad payload
do not fall back to Claude or clear Claude's errors. A complete Codex poll
makes it healthy; a Claude poll cannot change that state. Claude retains its
existing `Ok`/`Err` health policy, including successful partial-payload handling.
A first failure from `NotYetObserved` IS diagnostic-worthy, but only queues a
message under the delivery rules below; it never overwrites an existing flash.

Valid `systemError`/unknown-state rows are row warnings, not provider failures.
Known `systemError` warns `codex runtime error: <tail-eight>`; do not call it
unmodelled or advise updating ccmux for that known value. Key it by
`(Provider::Codex, full Thread.id, systemError)` in `note_drift`'s
pending/seen delivery machinery. Deliver each keyed runtime warning separately.
A full uncovered warning window must elapse before its key counts as seen;
a covered/overwritten warning remains pending.
Repeated polls in the same error episode neither re-post nor reset its timer.
An observed transition of that ID to a non-`systemError` state clears its
pending/seen key and invalidates that episode's in-flight delivery, so an old
flash cannot mark a later error as seen. Do not clear an unrelated message.
Missing rows, skipped polls, and failed reads do not establish that transition. Do not deliver a
pending row warning while the row is absent from the current row cache.
Actual unknown status/flag strings retain the provider-labelled drift path.

**Separate standing errors from transient messages.** The header poll
indicator is red if either enabled provider is degraded. While Codex is
degraded, reserve `[codex!] ` in red, then apply the existing footer-body
priority: filter, destructive window, flash/drift message, provider errors,
hint. The following overrides §6.8's blanket overflow wording for BOTH
providers, including when Codex is OFF:

- Standing errors read `agents: <reason>`, `codex degraded: <reason>`, or
  `agents: <reason>; codex degraded: <reason>` when both failed. Render
  exactly ONE footer line, truncated to the width left after the prefix.
  They NEVER enter `overflow_message`/`overflow_rect`, replace the detail
  block, or carve rows from a short list.
- An explicit flash and the armed `Ctrl-x` warning keep the existing
  transient wrap/carve behavior. When wrapping with a Codex degraded marker,
  the prefix is the FIRST red span of the wrapped paragraph, counted once
  in its width; do not also reserve/repeat it on the footer or each line.
  For an unwrapped body it occupies the normal footer prefix. Truncate
  safely when even the prefix cannot fit.
- Provider diagnostics use the SAME transient wrapping and Error level,
  but must be queued and delivered through the guard below. This applies to
  Claude's poll errors even when Codex is OFF.

**Compare reason categories, never diagnostic text.** Assign a finite
category at the failure's origin, separate from its bounded display reason:

| Provider | Category | Origin |
|---|---|---|
| Codex | `Configuration` | Invalid settings or a rejected non-loopback resolution |
| Codex | `Credential` | Token-file/read/format failure |
| Codex | `Connection` | Resolver, connect, or transport IO failure |
| Codex | `Authentication` | Authentication refusal |
| Codex | `Timeout` | Whole-poll deadline expiry |
| Codex | `Protocol` | WebSocket/RPC/envelope incompatibility or failure |
| Codex | `Incomplete` | Remaining listing/metadata loss or inconsistency |
| Claude | `CommandUnavailable` | `AgentsError::NotFound` |
| Claude | `CommandFailed` | `AgentsError::Cmd`, including the existing timeout representation |
| Claude | `InvalidPayload` | `AgentsError::Parse` |

Do not create categories from stderr, exit codes, RPC text, IDs, or addresses.
Preparation errors expose their `CodexDiagnostic`; incomplete observations
carry one (§§12.2, 12.5). Claude keeps its existing bounded reason construction.
Varying text within a category updates the standing reason and an already
pending automatic diagnostic, but is NOT a new diagnostic event.

**Queue diagnostics; never overwrite the message slot.** First failure,
healthy-to-degraded, and a change of failure CATEGORY are automatic candidates.
A failed explicit `r` is a candidate regardless of prior health/category.
Keep at most one pending diagnostic per provider. Coalesce automatic candidates
to the latest category/reason. A pending explicit-`r` result takes precedence:
only a later failed explicit `r` replaces it; later automatic failures still
update standing state. Recovery clears a pending AUTOMATIC diagnostic; a
pending explicit-`r` result remains labelled `agents refresh failed: <reason>`
or `codex refresh failed: <reason>` so it describes that operation, not current
health. An unchanged failure alone never creates another candidate.

**Automatic diagnostic cooldown = 30 seconds per provider.** Record monotonic
time whenever that provider's diagnostic is actually posted. No later
automatic candidate may post before that time plus 30 s, even across recovery
or category changes. Keep/coalesce an eligible candidate pending during the
cooldown; if it remains degraded, retry delivery when the cooldown expires.
Time passing alone creates no candidate and no periodic reminder. Explicit
`r` bypasses this cooldown, but still records its posting time and obeys the
message/coverage guard. Post-verb and wake-up forces do NOT bypass it. Thirty
seconds limits repeated four-second detail-block interruptions from a flapping
provider without suppressing the standing error or an operator's retry.

Post only when `app.message` is empty, the footer is uncovered (`Mode::Normal`),
and no `Ctrl-x` warning owns it. Use the same empty-slot guard as drift;
otherwise leave diagnostics pending, without starting their `MSG_TTL`.
Retry from the event-loop tick beside message expiry/drift delivery, not only
on provider polls. Coalesce providers ready to post in the same tick in
Claude/Codex order; a provider still in cooldown stays pending. A posted
message gets the existing full `MSG_TTL`; polling cannot replace it or reset
its timer. Later user messages may still replace it, and `r` can recall a
missed reason. Cooldown counts from posting even if later covered/replaced.

In particular, `FinishRestart`'s summary, including `Codex panes skipped: <N>`,
keeps its full `MSG_TTL` when the fresh process's first preparation/poll fails.
That failure is pending until the summary expires and the footer is uncovered.
The same protection applies to all existing operation and drift messages.
Row warnings retain their own delivery/seen guard; a higher-priority body or
overlay covering one has not “seen” it. Long-lived or flapping provider failure
must leave detail/list space available between these bounded transient flashes.

Use bounded, redacted diagnostics such as `connection refused`,
`authentication failed`, `unsupported thread/list`, `incomplete listing`,
or `poll timed out after 1000ms`. Never log request bodies, token-bearing
commands, credential bytes, or raw response/header excerpts.

### 12.7 Attach command and parked panes (§§3.3, 5.3, 7)

The provider-dispatch signatures replace the bare-ID public verb surface:

```rust
// src/agents.rs; private Claude-only command builders may still use short IDs.
pub fn stop(session: &Session) -> Result<(), AgentsError>;
pub fn respawn(session: &Session) -> Result<(), AgentsError>;
pub fn delete(session: &Session) -> Result<(), AgentsError>;
pub fn logs(session: &Session, lines: usize) -> Result<String, AgentsError>;
pub fn dispatch_background(
    provider: Provider, cwd: &str, task: &str
) -> Result<Option<String>, AgentsError>;
pub fn attach_pane_cmd(
    session: &Session, codex: Option<&CodexConfig>
) -> Result<String, AgentsError>;
pub fn attach_entry_cmd(
    entry: &PaneEntry, codex: Option<&CodexConfig>
) -> Result<String, AgentsError>;
```

Add `AgentsError::UnsupportedProvider { provider: Provider, verb: &'static str }`
and `AgentsError::NotConfigured(Provider)`. Provider guards run BEFORE any
Claude short-ID lookup or subprocess. All Claude stop/delete/respawn gates
still apply; `R` cannot bypass the provider guard. Dispatch requires an
explicit provider even when no row is selected. Pure string builders must not
read a token or connect.

For Codex, the attach invocation constructed INSIDE the pane is exactly this
shape, with `<bin>`, `<url>`, `<token-file>`, and `<Thread.id>` independently
quoted by §7:

```sh
CODEX_REMOTE_TOKEN="$(cat <token-file>)" <bin> --remote <url> \
  --remote-auth-token-env CODEX_REMOTE_TOKEN resume <Thread.id>
```

Do not evaluate the command substitution while building the string or when
calling tmux. The tmux command contains the token FILE path only. Never use a
literal token flag, a tmux environment option, or a persisted token value.
The configured `CCMUX_CODEX_BIN` is the executable word, not a shell fragment.
No `--cwd`, model, approval, or sandbox override is added by attach: resume
keeps the thread's settings. An attach is attempted for any valid Codex row,
including Unloaded, Unknown, or stale rows; only the official TUI can settle
writer contention or an empty-history error.

The Codex wrapper uses §3.3's same loop, latch, and park contract, substituting
the remote invocation and a provider-labelled outcome:

1. Immediately before EACH attempt, validate the pane's own `TMUX_PANE`
   as a nonempty `%<digits>` target and clear `@ccmux_detached`.
   Use the configured tmux socket. An invalid target exits 2 before any tmux
   call; never fall through to an empty target.
2. Run the remote invocation, capture `rc=$?` immediately, set the pane's
   latch to `1`, and print
   `[ccmux] Codex attach exited (rc=<rc>). resume: <safe command>`.
   The printed command contains the literal `$(cat <quoted path>)`, never
   its expansion; supply it as an argument to a fixed printf format.
3. Print `[ccmux] enter=resume  s=shell  q=close pane: ` and `read ans`;
   EOF means `q`. Enter/any unlisted answer repeats the SAME launch target.
   `q/Q` exits with the attach's rc. `s/S` sets the latch to `shell`,
   then explicitly hands off to the existing `$SHELL -l` fallback.
   Never start an interactive shell automatically, and never `cd` in the
   wrapper. No credential is exported into that shell.

The parked pane remains mapped; it loses open marker, badge, and Enter jump
eligibility until its own loop clears the latch. `x` can close it. Failed
attach, missing binary, missing/rotated token, writer contention, and empty
rollout follow this same park path. The sidebar does not repair a failed
resume by starting a turn or deleting the map entry.

**The pane map records the launch target, not the current TUI thread.**
`/resume`, `/fork`, and `/new` can change the displayed thread without
changing PID or argv. ccmux does not scrape `/status`, inspect processes, or
retarget its map. Enter's jump and `x` continue to refer to the pane launched
for that row; resuming a parked wrapper returns to its original target.
The help text must state this limitation. It is why the displayed open marker
is a claim about a ccmux launch, not proof of current thread attachment.

### 12.8 Verb routing and restart (§§8–9)

The following table is authoritative for a selected Codex row. Guards for
unsupported session-targeted verbs precede short-ID checks, modal creation,
and every Claude call. `n` and `R` remain global verbs.

| Verb | Codex behavior / exact footer text |
|---|---|
| `Enter` | refresh pane inventory, jump to an attached matching launch record, else open with §12.7 |
| `v/s` | new vertical/horizontal split with §12.7, through §8.4's picker when two or more panes are beside the sidebar; retain §8.4 geometry/focus rules |
| `t` | new tab with §12.7; pre-write a v2 map containing its Codex entry before starting its sidebar, then propagate §12.2 settings |
| `x` | close one mapped live pane, including a parked pane, through the existing R2-gated kill path; `closed pane <index>[ in tab <N>] — Codex work stays on server` |
| `d` | append a Codex dismissal; no RPC or immediate tmux write |
| `u` | undo the newest folded dismissal by identity/provider; no RPC |
| `r` | existing layout refresh, pending Codex re-preparation, and forced polls for both enabled providers; a failed attempt flashes its diagnostic |
| `Ctrl-x` | two-press guarded archive for eligible Idle/Unloaded rows, under the rules below; never stop, interrupt, or hard-delete |
| `L` | Warn: `Codex logs unavailable in v1 — use the Codex TUI`; no log overlay or history RPC |
| `n` | open the ordinary Claude new-background prompt (§8.6), capturing `Provider::Claude` and the sidebar's local cwd; no Codex RPC |
| `R` | global ccmux/Claude restart under the rules below; never a Codex restart |
| navigation, `/`, `w`, `?`, `q/Esc` | existing behavior, including Codex rows and provider-specific help |
| `Tab` / `Shift-Tab` | cycle non-empty groups in Blocked, Working, Idle, Completed, Codex order, forward/reverse, wrapping |
| `c`, `S`, other unbound keys | remain unbound; no new aliases |

Navigation walks the visible header/row list, never a fixed four-element
array. Tab lands on the first visible Codex row (blocked first if present).
Filter/dismiss can empty that group; both directions skip it as they
already skip any other empty group. Claude-only navigation is unchanged.

`n` always creates a Claude session, whatever the selection. With a Codex
selection or no selection, prefill from the sidebar's local working directory
(`std::env::current_dir()`, its local `$PWD`), retaining the existing empty
field fallback on failure. Do not use `Thread.cwd` or seed mkdir-arming from
it. A Claude selection keeps its existing cwd prefill. The prompt captures
`Provider::Claude`; cursor changes cannot change that provider. No Codex
ID or provider decoration reaches dispatch. There is no provider toggle.

`u` uses the hidden winner's provider, never the currently selected row's.

Codex `Ctrl-x` reuses §8.2's one destructive-window state machine and its
750 ms repeat guard, two-second window, settle delay, and mode/quit disarms.
The first press stamps the repeat guard before any return and sends no RPC.
It refuses, as Warn, tmux-degraded mode (`not inside tmux — archive
unavailable`, ahead of every other refusal), an unconfigured provider,
Working/Blocked row (`running — not archived`), unknown/systemError row
(`state unknown — not archived`), a pane inventory whose last `list-panes` or
`list-windows` read failed (`pane map unavailable — not archived`; an unread
map is not evidence that no pane is attached), or any ccmux PaneMap record for
that full Thread.id in any window (`close its pane first (x) — not archived`).
Otherwise
it captures provider plus full Thread.id and warns
`Ctrl-x again to archive <label>`. Moving to another row, crossing providers,
the row vanishing, leaving Normal mode, expiry, or a repeat burst disarms it.
A later Claude selection can never inherit a Codex arm or pending action.

A disarm other than expiry protects the rest of the original two-second
window: the repeat guard is dated so that every press before the window's end
reads as a burst, and no press ever moves the guard backwards. The same holds
for EVERY ending that archives nothing, not only a disarm: a refused second
press, a settle-time refusal or configuration error, `StateChanged`, an RPC
failure or timeout, and a row that left before the settle. Each can leave the
cursor on a Claude neighbour once the forced poll drops the row. A burst, a
refused first press, and every press refused inside that remainder, warn
`archive window closed — nothing archived` and never invite another press;
that wording lasts as long as the guard the refused press itself set
(`CX_MIN_GAP` past it), so it never lapses into Claude's
`too fast — press ignored` while that press's guard still refuses. A
successful archive keeps Claude's post-delete behavior. A tick that blocks for
at least `SLOW_KEY` while a Codex window is open re-dates the guard to the
tick's end, so a double tap typed during a tick shorter than `SLOW_TICK` (which
drains nothing) reads as a burst and closes the window rather than as the
second, confirming press.
When any Codex window closes without archiving, a footer message still
showing its `Ctrl-x again to archive <label>` invitation is replaced by that
same line, so the invitation cannot outlive the window. Claude's burst
behavior, including its surviving arm, is unchanged.

The second qualified press must still select that exact provider/full ID and
reapply every local refusal to the current row. After the settle guard it
re-reads the pane and tab inventory, exactly as `Enter` does, and applies every
local refusal again to the row as it is now; a failed inventory read refuses
through the inventory refusal above. A row that is no longer locally eligible
at either point repeats that local refusal and sends nothing. Otherwise it runs
§12.4's fresh read-before-archive transaction on the captured ID with the
settle-time row's runtime as the expected status. Fresh `active` (including
empty/known/unknown flags), `systemError`, unknown or malformed status, a
status that no longer matches the row, or identity mismatch sends no archive
and warns `state changed — not archived`. Success
removes the row before flashing `archived <label>` and forces a poll. Error or
timeout warns `archive failed: <bounded redacted diagnostic>` and forces a
poll; it never infers success. The §12.4 tombstone keeps lagging copies of the
archived thread hidden; a later unarchive is rediscovered from the
`archived:false` history by its new `updatedAt`, even while polls stay
incomplete.

Open/tab refusals in tmux-degraded mode remain exactly
`not inside tmux — open unavailable`,
`not inside tmux — tabs unavailable`, and for `x`,
`not inside tmux — close unavailable`.
A Codex open without enabled, syntactically valid `CodexConfig` says
`codex not configured — open unavailable`. Ordinary credential/DNS failure
or a failed poll does not prohibit opening the official TUI from valid
non-secret settings; the pane performs its own fresh token read/connection.
The known non-loopback resolution refusal in §12.2 takes precedence.
No-match `x` still says `not open`; all sidebar-protection and foreign-window
map-write rules remain. Codex `x` never sends an interrupt, unsubscribe,
archive, or stop RPC, even for a Working or Blocked row. The gate probes
established survival of active work and pending approval after client loss.

**`R` skips every Codex pane before considering attachment or worker state.**
The fresh-image restart plan may target sidebars and Claude panes only.
Count live Codex pane IDs once in a separate skipped count, including parked
ones; do not also count them as detached/unattachable Claude panes. Append
`Codex panes skipped: <N>` to the restart summary when N is nonzero.
Do not stop/respawn a Codex thread, re-run its pane command, inspect its client
process, or touch its server/service. `restart::headless_targets` and each
fresh pre-action check require `Provider::Claude` BEFORE `has_worker()`.
A mapped Codex `short_id` must never enter `Plan::agent_ids`.
Selecting a Codex row does not turn this global sidebar restart into an error.

The low-level stop/delete/respawn/log/dispatch façade independently returns
unsupported-provider for Codex, even if a caller missed the UI guard.
If accidentally requested directly, restart refusal is
`Codex restart unavailable in v1`. Tests must prove no Claude command can
receive a Codex display ID or full Thread.id.

### 12.9 Conditional PaneMap versions and hidden-op compatibility (§§3.2, 5, 9.8, 11)

**Use one map option, writing v1 for Claude-only content and v2 for mixed/Codex
content. HiddenLog keeps its version.** This is the minimal compatibility fix:
it preserves the old wire bytes for windows that gain nothing from v2, without
a second map option, reader path, or pair of state writes. A separate Codex map
would protect mixed windows from old owners too; that stronger migration is
outside v1. The residual limit below is part of this choice.

```rust
// src/tmux.rs; existing fields retain their types.
pub struct PaneEntry {
    pub provider: Provider,
    pub session_id: String,       // full native identity / launch target
    pub short_id: String,        // Claude address OR Codex display-only tail
    pub name: String,
    pub opened_at: i64,
}
pub struct PaneMap {
    pub v: u32,                  // writer derives 1 or 2 from entry providers
    pub panes: BTreeMap<String, PaneEntry>,
}
```

1. A v1 map is readable by new code: every entry becomes Claude, regardless
   of any extra provider field; preserve the existing defaults for absent
   `short_id`, `name`, and `opened_at`. Provider is explicit in memory.
2. Derive the wire version from the entries on EVERY write. With no Codex
   entry, serialize byte-identical old v1: `v:1`, no provider keys, same
   field order/default fields. The empty value remains `EMPTY_MAP_JSON` v1.
   With at least one Codex entry, write v2 with `provider:"claude"` or
   `provider:"codex"` REQUIRED on every entry. Removing the last Codex
   entry returns the owning window to v1 on its next write. Enabled settings
   alone do not select v2; an existing Codex entry keeps v2 even with Codex OFF.
3. The legacy `@ccmux_map` ownership marker stays empty v1. `t`'s uncached
   pre-write follows the same content rule: empty/Claude-only is v1; a map
   seeded with a Codex entry is v2 BEFORE the sidebar starts. Never put a
   Codex entry in a v1 pre-write, whose reader would treat it as Claude.
4. Read v1 and v2 in both `load_map` and `list_tabs`. Missing/unknown provider
   in v2 is invalid, not an implicit Claude entry. Keep the corrupt/unsupported
   map fail-safe: read it as empty, never reinterpret it as v1. Reject a
   malformed v2 Codex full ID before it becomes a pane-action target.
5. All single-writer, adoption, marker-presence, live-pane intersection,
   attached-first/own-tab tie-breaking, and own-window-only map mutations
   remain. A writer changes version only for its OWN map. Every map lookup
   also checks provider (§12.3). A provider failure or an aged-out history
   row does not delete a live pane's record.

**An unreadable map is NOT write-protected.** This corrects §9.8's claim
that an unrecognized fragment is not rewritten. An old sidebar reading
ANOTHER tab's v2 map sees empty and does not write that option, but loses
cross-tab visibility of ALL its records, including Claude panes. It shows no
open marker/badge for them, and `Enter`/`v` can open duplicate Claude panes
instead of finding the existing ones. An old-image `R` also omits those
records from `Plan::held`, losing that map-derived protection against its
headless-agent restart pass; other restart guards still apply.

An old sidebar that OWNS the mixed window adopts empty; its first subsequent
map change writes v1 over the option and loses ALL that window's records,
including Claude records. The surviving panes then remain unmapped under
§5.3. Conditional versions preserve Claude-only windows, but neither make a
mixed v2 window fully visible to old peers nor safe to hand back to an old owner.

**HiddenOp adds an OPTIONAL wire field, defaulting only an absent field to
Claude.** `HiddenLog.v` remains **2**. Keep the existing log caps, rank, clock,
and window ownership; do not replace the log with a new format that an old
adopter would read as empty.

```rust
pub struct HiddenOp {
    pub id: String,
    pub add: bool,
    pub seq: u64,
    pub org: u64,
    // serde default = Claude; omit Claude when serializing, emit "codex" otherwise.
    pub provider: Provider,
}
impl HiddenOp {
    pub fn identity(&self) -> (&str, bool, u64, u64); // (id, add, seq, org)
}
// HiddenSet retains ids() / undo ordering and gains provider lookup:
impl HiddenSet {
    pub fn provider_of(&self, id: &str) -> Option<Provider>;
}
```

A present malformed/unknown provider is a parse error, not a Claude default.
Legacy session-wide hidden IDs and provider-less existing ops import as Claude.
A Codex `d` writes `provider:"codex"`; a new `u` copies the effective
provider of the dismissal it restores, even when that row is no longer listed.
The fold retains provider alongside the winning ID so reconciliation and undo
never have to guess from the current sessions.

**Duplicate identity excludes provider.** For copies with the same
`(id, add, seq, org)`, merge provider as
`Claude ⊔ Claude = Claude`, all other pairs `= Codex`.
This merge is commutative, associative, and idempotent; enumeration order cannot
turn a Codex dismissal into a retirable Claude dismissal.

- `HiddenLog::push` coalesces exact identities, upgrades a held copy to Codex
  if either copy is Codex, and returns dirty on that metadata upgrade.
- `fold_hidden` merges duplicate metadata BEFORE choosing the per-ID winner.
  Winner rank remains `(seq, org, add)`; provider is not an ordering component.
  A newer restore or dismissal still wins regardless of provider.
- Before `prune_hidden_log` compacts or compares ranks, a process upgrades
  its own same-identity copies from any Codex-tagged duplicate visible in the
  fold/adoption inputs. Mark its own fragment dirty; never write another
  window's fragment. Orphan adoption uses the same `push` merge and preserves
  `id/add/seq/org`, so re-offering a stripped copy cannot undo the upgrade.
- Recompute provider metadata before any absence reconciliation and remove
  Codex IDs from any previously accumulated Claude absence-strike set.

**No automatic retirement of Codex dismissals in v1.** Neither absence from
the seven-day window nor a complete loaded/list traversal, an error, a
`notLoaded` read, or even a separately observed archive/deletion retires one.
Do not add targeted reads to decide retirement. Explicit `u`, a newer
winning op, existing cap eviction, and the existing fragment/session lifetime
rules remain the ways it can cease to hide a row; ordinary tombstone GC still
works. Claude retains two complete Claude observations of absence before
retirement. Codex snapshots cannot advance that counter; incomplete/skipped
Claude observations cannot advance it either.

**The conflict rule's limit is explicit.** It protects an identity whenever
at least one Codex-tagged copy remains available to the new reader. An old
binary may adopt a fragment, strip the optional field when serializing, and
retire its own copy as Claude; if EVERY surviving copy lost the tag before a
new reader observed it, a merge cannot reconstruct that evidence. Do not infer
provider from UUID shape. During that mixed-version window a Codex dismissal
can still reappear and be restored with `d`; this does not erase unrelated
Claude dismissals. The rule is not a claim that old binaries obey the new
retirement policy.

### 12.10 Measured limits (§9 and PROBE-FINDINGS §§9–10)

The following are part of the contract's scope, not details an implementation
may silently “fix” by expanding its authority. The schema/source review
refines the contract; it does not turn unrun experiments into live findings.

- The attach gate passed for CLI **0.154.0** / server **0.153.4**. The archive
  probes ran after the server upgraded, with CLI and server both **0.154.0**.
  Both components were re-probed at **0.155.1** (PROBE-FINDINGS §11): every
  RPC the sidebar uses is schema-identical, and archive semantics, the abort
  of an active turn, the unload boundary and the unprotected external TUI all
  held. Older §§9–10 findings not listed there stay qualified to their
  version.
  Generated installed-CLI bindings still do not prove a running server
  capability. Parse responses defensively; unsupported protocol degrades only
  Codex.
- The three supported last-client completion tests are `active-pane-valid`,
  `active-sigkill`, and `active-graceful-valid`. The initial `active-pane`
  attempt showed zero-client progress but completed AFTER reattach; it is not
  a fourth completion proof and has no RPC `completion_check`.
- Follow-up probes on the same CLI/server pair established that an immediate
  post-ack `thread/turns/list` snapshot can transiently return
  `interrupted, error:null, items:[]` for a healthy turn (PROBE-FINDINGS §9):
  A hit this at +2 ms before any close, then completed after creator loss.
  B closed at +43 ms with zero items and completed without a subscriber.
  Early graceful creator-only close did NOT cause interruption in those
  trials; it is no longer a suspected explanation for the harness failures.
  D's close-plus-live-archive trial recorded a real abort at +13 ms.
  Together with the old harness control flow, this supports the sequence:
  false history status → failed case → creator drop → archive cleanup →
  actual abort. A cleanup-file timestamp does not independently timestamp
  socket close. D combines close/archive in one trial; no abrupt RST or TUI
  was involved, C supplied no new late-close evidence, and one clean early
  read cannot rule out the race. Keep creator terminal notifications as the
  harness's completion signal and distinguish teardown aborts from results.
  v1 starts no turns; this does not change its attach contract.
- The CLI's authenticated remote guard rejects non-loopback `ws://`.
  v1 therefore uses loopback only, with an operator-owned SSH tunnel for a
  remote server (§12.2). TLS/`wss://` operation and a live SSH-tunnel path
  were not part of the §9 lifecycle probes: **UNMEASURED** here.
- Both generated schemas define the custom-source branch. It is excluded
  because history's `ThreadSourceKind` cannot return it, not because it is
  malformed. Any sole-key subAgent object is also excluded, without testing
  its value against today's subtype schema. Ephemeral/non-null-parent evidence
  independently excludes unfamiliar sources. These are scope decisions, not
  server capability tests. No live custom-source or future-subtype thread was
  probed; fixtures must verify classification, not server lifecycle behavior.
- Loaded empty threads can fail remote resume before a rollout exists.
  The two empty `tui-new` reads returned read-time fallback timestamps;
  materialization restored its earlier creation time. That behavior was not
  established for every empty fork. Keep those rows; anchor step-3-only
  display starts and omit both timestamps from the Codex idle fingerprint.
  Do not create a turn to make a row resumable or use timestamps as identity.
- Attach did not advance `updatedAt` on server 0.153.4. **Server 0.155.1
  rewrites `updatedAt` on a load or an attach**, by RPC resume, by a remote
  TUI resume of an unloaded thread, or by the first remote TUI attaching to an
  already-loaded one; a concurrent second attach did not, and metadata reads
  never do (n=1 per condition, PROBE-FINDINGS §11). So it orders by last
  attach, not by last conversational activity: opening a Codex pane moves that
  row up an `updated_at` ordering and resets its displayed age. The archive tombstone is unaffected, because it compares `updatedAt`
  only for IDs the `archived:false` history still lists.
  On server 0.153.4, unsubscribed idle threads unloaded after about **30
  minutes**. Server 0.154.0 unloaded them after approximately **60 seconds**:
  60.009–60.014 s in the state probe (n=3) and 60.006/60.012 s in the
  attached-TUI probe (n=2; PROBE-FINDINGS §10); server 0.155.1 measured
  60.03 s (n=3; §11). Every version requires the recent-history half of the
  union.
- On servers 0.154.0 and 0.155.1, `thread/read` and DB-only `thread/list`
  return `cwd` as the symlink-resolved real path, while scan-mode
  `thread/list` returns it as given; a `cwd` filter given the unresolved path still matched
  (PROBE-FINDINGS §10). Compare a live `cwd` only after canonicalizing both
  sides, and never treat lexical cwd as identity.
- `thread/archive` has no expected-status, idle-only, or force precondition.
  Archiving active/waiting threads aborts their turn; a fresh status read is
  therefore the only available client-side guard. A different client can
  start a turn in the one-round-trip interval between ccmux's read and archive;
  that turn would be aborted. The measured read-response-to-archive-request gap
  was below 1 ms, but the protocol cannot close this race.
- ccmux can refuse every pane in its maps, but cannot detect a Codex TUI
  attached outside ccmux. Archiving such an idle thread leaves the TUI silent;
  its next message fails `thread not found`. A standalone non-remote Codex
  writer is also outside this endpoint: mid-turn it appears `notLoaded` but
  archive was refused by the server's active-writer lock in 4/4 attempts on
  3 threads, only one of which (2 attempts) was mid-command.
  A standalone process between turns is invisible and archivable; that exact
  case is **UNMEASURED**. Archive under an externally attached TUI mid-turn is
  also **UNMEASURED**.
- Archive is soft, not a hard delete: the rollout moves to archived storage,
  turns remain, and `thread/read` still succeeds. Recover with the official
  `codex unarchive <id> --remote ws://127.0.0.1:8965
  --remote-auth-token-env CODEX_REMOTE_TOKEN` command, or run
  `codex --remote ws://127.0.0.1:8965 --remote-auth-token-env
  CODEX_REMOTE_TOKEN resume <id>` and choose “Unarchive and resume”.
  Recovery works only while the archived thread still exists. Codex Desktop's
  “Delete all archived” UI path sends `thread/delete` plus filesystem removal
  and destroys archived threads permanently. Earlier archived probe threads
  are gone and a Desktop delete burst was logged; that the burst removed them
  is inferred, and its trigger is unknown. No automatic purge path was found,
  but retention beyond a few minutes is **UNMEASURED**. That permanent delete
  path is why `thread/archive` is the sidebar's authority ceiling.
- `/resume`, `/fork`, and `/new` invalidate a pane's launch identity
  without changing its argv. The map deliberately remains a launch record.
  `/new` takes default thread settings/cwd. The materialization turn's cwd
  override did NOT change `Thread.cwd`; only model/effort persisted back.
  Claude `n` therefore uses the sidebar's local cwd when a Codex row is
  selected, rather than treating that row as a Claude creation target.
- The old loaded-outside-listing source breakdown is **UNVERIFIED** because
  the retained `extra.py` differs from the script that emitted it. Neither
  those counts nor those source proportions are acceptance evidence.
  Source/persistence filtering follows the protocol and scope.
- Step-3 cost grows with loaded IDs absent from the fetched history.
  Review of retained timings gives approximately **85 ms per out-of-listing
  read** (an average over four reads), versus about **2 ms** for one listed
  persisted thread. Those are neither bounds nor proof that a particular
  source class is slow. The 0.42 s p95 describes one host/population.
  Immutable-exclusion caching and fair scheduling avoid repeated wasted
  reads and starvation; enough eligible loaded-only rows can still exceed
  1,000 ms forever. Fairness refreshes rows across incomplete attempts only
  when enumeration leaves time for reads; it does not authorize replacement
  or promise eventual completeness.
- **UNMEASURED:** recovery after an external state-index fault; no live
  storage was damaged to induce one. Do not add scan-and-repair fallback.
- **UNMEASURED:** large/overload populations, saturated-server, and
  failure-path latency. The original probe did not prove hard deadlines
  under stalled connect/close; §12.5 is tested with a controlled transport.
  Initial/later explicit `r` preparation is outside the RPC deadline and
  can block on DNS/filesystem IO with NO separate latency bound. Lazy execution
  after `first_frame` and within the timed tick preserves the initial frame
  and drains buffered input; it does not bound resolver latency. Only Codex's
  process-start force is gate-conditioned; explicit `r`, post-verb, and wake-up
  forces bypass the gate. Automatic retries perform no preparation IO.
  A rejected initial non-loopback resolution makes no connection; a rejected
  `r` reload may leave automatic polls using old verified loopback addresses,
  while attach stays refused. Resolver-rejection/reload behavior requires
  fixtures; no live host-configuration experiment was run.
- Schema/source review found that a JSON-RPC error reply can win an
  app-server pending callback and turn an approval into a denial; broadcast
  auth refresh requests can also reach a lister. The probes left approvals
  unanswered and verified replay, but did NOT send an error reply to test
  denial. v1 sends no reply and continues its bounded reads (§12.4).
- Conditional map versions preserve Claude-only v1 bytes. They do NOT
  protect a mixed v2 window from an older OWNER adopting it as empty and
  overwriting it on its first map change. Old other-tab readers leave that
  option untouched but cannot see even its Claude panes: markers/badges are
  missing, `Enter`/`v` may duplicate panes, and an old-image `R` lacks their
  `Plan::held` protection. Other restart guards still apply. §12.9 pins both
  mixed-version limits; test them with fixtures, not a live upgrade experiment.
- **UNMEASURED:** desktop or differently versioned cross-runtime writers.
  The brief second 0.153.4 stdio server was refused by an existing writer,
  but `notLoaded` on our endpoint never proves global writer absence.
  Let the official TUI report contention; do not search for or stop the writer.

The one-line standing-error layout, guarded diagnostic delivery, 30-second
per-provider automatic cooldown, per-thread runtime-warning episodes, and
provider group/state ordering are UI contracts to verify with fixtures/render
tests, not new live measurements. Fresh providers are `NotYetObserved`; their first
failure queues a diagnostic behind any restart summary. Reason categories
bound deduplication even when stderr varies; explicit `r` bypasses only the
cooldown. Both footer changes apply to Claude-only users too.

### 12.11 Acceptance tests (§10)

**Unit/fixture tests run without tmux, Claude, a live app-server, or credentials.**
Use redacted fixtures tied to the measured server schema. New behavior must
have these tests; existing Claude tests remain authoritative except for
§12.6's shared standing-error layout and guarded diagnostic-delivery changes.

- **Parser and mapping:** `Thread.id != Thread.sessionId`; two UUIDv7 IDs
  with the same head and distinct tails; full-ID addressing; optional name
  fallback; seconds-to-ms conversion; malformed required fields; unknown
  extra fields; every status row in §12.3. Test both blocking flags, mixed
  known/unknown flags, unknown-only flags, duplicates, and malformed arrays.
  Unknown-only active flags produce `Status::Unknown(raw flags)` plus
  `State::Working`, Codex group/rank 1/`?`, detail `unknown`; a known
  blocking flag still gives state Blocked/rank 0/`▲` inside Codex.
  Unloaded uses only its `◇` branch. No synthetic Codex pid or
  `has_worker` inference.
- **Provider grouping and navigation:** all Codex states, including unknown
  and systemError, return Codex before state/status rules. All five group
  variants agree across `all()`, Ord, `next()` and `prev()`.
  Within Codex, assert blocked-first and Unloaded-last even with opposing
  ages, then newest-first and full-ID ascending ties in every rank; input
  order must not affect the result. Test Tab/Shift-Tab through five groups,
  wrapping and skipping groups emptied by filters or dismissals. Header
  counts are visible rows. An empty Codex group adds no header/spacer.
  Keep a pre-change Claude-only list snapshot byte-identical, with Codex
  either OFF or enabled with no eligible rows.
- **Source branches:** exercise all five eligible strings and current
  subAgent subtypes, including `memory_consolidation`, `other`, and
  `thread_spawn`. ANY sole-key subAgent object is deliberately excluded:
  include an unknown future subtype, null, numbers, arrays, and objects that
  do not match today's `SubAgentSource`. No drift, degradation, parser loss,
  or failure-backoff effect. A loaded-only `{"custom":"x"}` behaves likewise,
  allowing an otherwise complete observation to remove an unrelated aged-out
  row. Affirmative ephemeral/non-null-parent exclusions take precedence over
  unfamiliar or malformed sources in BOTH union halves. Without a sufficient
  exclusion, wrong types, unknown strings/keys, `{"custom":1}`,
  `{"custom":"x","extra":1}`, and `{"subAgent":"review","extra":1}`
  retain drift+skip+incomplete. Invalid identity/envelopes never cover an ID.
- **Union/completeness:** multi-page loaded and history fixtures, cutoff
  equality and crossing, out-of-window loaded rows, metadata reuse/read
  fallback, identical/conflicting duplicates, cursor loops, missing metadata,
  order violations, parse loss, and expiry mid-page/read. Apply exclusions
  to both halves; retain an ordinary fork. Incomplete results upsert without
  deleting; complete replacement may age rows out without touching hidden
  ops or pane maps. A provider failure and a complete peer snapshot cannot
  erase its rows.
- **Fair reads and exclusion coverage:** with a fake clock that fits k
  successful reads per attempt and n > k stable loaded-only excluded IDs,
  all n are covered within `ceil(n/k)` attempts, and a later attempt is
  complete without re-reading those exclusions. Cover ephemeral, parent,
  subAgent, and custom verdicts, including future/malformed nested subAgent
  payloads and ephemeral/parent rows with unfamiliar sources. Evict on absence
  from complete `L`, retain on a partial census, and read again on re-entry.
  Never cache a parse/read failure WITHOUT sufficient exclusion evidence;
  malformed custom/extra-key sources stay incomplete and uncached unless
  independently excluded. Test contradictory fresh metadata.
  Successful `r` reloads between partial polls preserve exclusions/order.
  Eligible loaded-only IDs still require fresh reads; n > k such IDs remain
  incomplete while scheduling rotates through them. Failed/expired reads
  advance attempt order; new UUIDv7 IDs cannot starve behind the old ones.
- **Timestamps/fingerprint:** a retained step-3-only row with createdAt and
  updatedAt advancing by at least a second each poll still climbs to
  5/10/20/30 s; its displayed start stays anchored. An earlier createdAt or
  metadata from `H`/the cutoff page updates that anchor. Timestamp-only
  changes are still applied. Row/name/cwd/status/flag changes reset the
  ladder; status becoming active on the anchored row does too. Permuting
  row/flag order and display-only group ordering do not change the fingerprint.
- **Protocol and deadline:** fake transport/clock exercise initialize/
  initialized order, exact method/parameter allowlist, ID zero/string
  dispatch, unrelated notifications, auth/upgrade/method errors, and one
  budget across connect/write/pages/read/close, including fragmented
  upgrade/frame reads. Deliver `item/commandExecution/requestApproval`
  with ID 0, `item/tool/call` with a string ID, and broadcast
  `account/chatgptAuthTokens/refresh`. Assert NO reply bytes for any of
  them, successful list/read completion when budget permits, and unchanged
  completeness from the ignored requests alone. Request floods expire
  within the same budget. Expiry starts no request and does not wait on
  close. Errors/logs/command text contain no test secret.
- **URL/configuration:** absent options resolve independently to the loopback
  URL and XDG-then-HOME token path. Fixture every environment value and the
  existence probe: no test may depend on the host's HOME or token file.
  A present-but-empty URL flag or environment value means OFF and performs
  zero existence probes, preparation, or connection calls. Fully defaulted
  settings with no token root perform no probe and resolve OFF; a missing
  default token path is probed once and resolves OFF without DNS, credential
  reads, diagnostics, or Codex UI. A present default token enables Codex.
  An explicit URL plus a missing default token, and an explicit token plus
  the default URL, stay enabled/loud and do not use the quiet gate.
  Explicit options beat environment; paths become absolute; launcher/heal/
  `t`/self-exec/other-sidebar restart preserve enabled AND disabled settings
  and binary overrides despite a conflicting tmux environment. Assert both
  sidebar launch and self-exec receive resolved defaults when enabled and
  explicit OFF after the quiet gate; children do not probe defaults. Accept
  `ws://localhost:8965`, `ws://LOCALHOST:8965`,
  `ws://127.0.0.2:8965`, and `ws://[::1]:8965`; reject non-loopback
  literals, LAN/Tailscale/other hostnames, `localhost.`, `wss://`,
  userinfo, query, and fragment before DNS/token IO or attach. Mock a
  localhost resolution containing a non-loopback address in TWO cases:
  rejected initial preparation reads no token, makes no connection, and
  refuses attach; rejected `r` reload with an existing client reads no NEW
  token, connects to none of the new addresses, and refuses attach, but later
  automatic polls may use the old client's verified loopback addresses.
  A successful old-client poll does not lift that attach refusal.
- **Preparation/scheduling/input:** first_frame precedes initial preparation.
  A hidden/quiesced sidebar's PROCESS-START force does not prepare/poll Codex;
  `Onscreen` or `Unknown` permits it. In a hidden `R`-respawned sidebar,
  Claude still takes its forced first poll. `r` and post-verb Codex forces run
  through a shut gate and both backoffs; either can trigger first preparation.
  Wake-up also forces an attempt. Consume startup on that actual attempt;
  initial `r` prepares exactly once. Memoize success and failure. Explicit
  `r` reloads in the next tick; post-verb/wake-up attempts do not reload.
  Successful reload replaces prepared addresses/credential but retains polling
  bookkeeping; failed reload preserves the prior client/rows and reports the
  preparation error. `r` retries with no prior client too. Automatic failure
  backoff never resolves DNS or reads a token. A fake slow preparation plus
  polls crosses `SLOW_TICK`; buffered keys, including `Ctrl-x`, drain before
  dispatch. Test fresh, heal, `t`, and post-`R` paths. Separate provider
  streaks/forces; automatic/startup gate skips change no counters and leave
  the startup force pending. Explicit-`r` diagnostic intent lasts until its
  attempt runs, and its pending delivery then obeys §12.6.
- **PaneMap:** v1 imports as Claude. A Claude-only map serializes byte-for-byte
  like the old v1 writer, without provider keys, including the empty marker.
  A mixed map writes v2 with required providers and full keys; removing the
  last Codex entry writes v1 again. Empty/Claude `t` pre-write is v1;
  Codex `t` pre-write is v2, before its sidebar starts. Missing/unknown v2
  provider, malformed Codex full ID, and unsupported versions fail closed.
  Exercise legacy and tab-map readers. Simulate both old-reader roles:
  another-tab reader leaves v2 untouched but sees none of its Claude panes,
  loses their marker/badge, can open duplicates through `Enter`/`v`, and
  contributes none of those records to old `R`'s `Plan::held`. An old OWNER
  adopts empty and loses that mixed window's records on its first map change.
  A Claude-only window survives old-owner adoption. Different-provider lookup
  cannot claim a pane; loss of a poll row does not remove a live pane record.
- **Hidden compatibility:** absent provider defaults Claude without changing
  HiddenLog v2; Codex field round-trips; dedup uses exactly the old identity.
  Test both orders of Codex/stripped duplicate merge in push/fold/prune and
  orphan adoption, including persisting a metadata-only upgrade. Test
  newer undo winning over an older Codex op, no duplicate undo target, and
  no provider tie-break in rank. Simulate an old adopter dropping the field:
  a surviving tagged copy repairs it, unrelated Claude dismissals survive,
  and the all-copies-stripped limitation is represented explicitly.
  A Codex dismissal never retires by absence/window aging; only complete
  Claude observations advance Claude's two-strike rule for dismissals. Hidden `u` works when
  its Codex row has aged out or the provider is down.
- **Verbs/wrappers:** drive keys through `on_key`; assert each remaining
  refusal and absence of RPC/subprocess/modal side effects. Test provider
  routing in the lower-level façade too. With ONLY Codex rows visible,
  `n` opens a Claude prompt using the sidebar's local cwd; submitting it
  sends no Codex ID, provider decoration, or Codex-derived cwd to dispatch.
  `Enter/v/s/t/x` retain ownership/focus rules and the seeded-map ordering.
  Snapshot the remote wrapper with hostile path/name inputs, literal command
  substitution, no token bytes, validated latch target, parked retry to the
  launch ID, rc propagation, and explicit-only shell handoff. `R` plans no
  Codex pane/agent action and counts skips once.
- **Guarded archive:** every first-press local refusal sends no RPC and opens no
  destructive window: tmux-degraded, unconfigured, Working, Blocked,
  systemError/unknown, a failed pane or tab inventory read, and a matching
  mapped pane in any window; degraded and inventory refusals also apply on the
  second press and at settle. An eligible first press only arms the full
  Thread.id. The same second press within two seconds sends exactly
  one fresh `thread/read`, then exactly one `thread/archive` only when the
  fresh `idle`/`notLoaded` matches the row's Idle/Unloaded runtime at settle.
  Exercise active with empty, approval, input, and unknown flags; systemError;
  unknown/malformed status; each mismatched status pairing; mismatched
  identity (`state changed`); a read without `updatedAt`; RPC error; timeout;
  a read and archive that each fit the 1,000 ms budget but not together; a slow
  connect or read that uses it up; unexpected server requests; and broadcast
  notifications. None may archive or report success. Re-read the inventory at
  settle: a thread opened in another tab after the second press refuses, and a
  failed `list-panes` or `list-windows` refuses. A row that turns Working
  between the second press and the settle refuses at settle. A `Ctrl-x`
  buffered during a slow archive RPC reads as a burst. Expiry, navigation,
  mode change, disappearance, cross-provider movement, and held/repeated input
  disarm; a neighbouring Claude row cannot inherit stop/delete. With real
  sleeps, presses paced past 750 ms but inside the original two seconds after
  a disappearance, crossing, or burst reach neither `claude stop` nor
  archive, with and without an earlier refused press, and no closed window
  leaves `again to archive` on screen. Each first-press refusal kind,
  double-tapped onto a Working Claude neighbour after the Codex row vanishes,
  stops nothing.
  The footer pair reads `C-x archive` only on a Codex row. Recheck row and
  pane state on the second press. Success removes the row immediately, clears
  only that ID's exclusion/read-order cache, forces a poll, and remains absent
  through two complete lagging loaded/read polls, a history row with the
  archived `updatedAt`, and an incomplete poll that omits it, until a complete
  `archived:false` union omits it. An unarchive with a new `updatedAt` is
  rediscovered after an incomplete forced poll and under persistently
  incomplete polls. StateChanged, timeout, and RPC error never hide the row.
  Keep a Claude-only Ctrl-x baseline unchanged.
- **Runtime warning episodes:** two full IDs in `systemError` have distinct
  delivery keys, even with equal tail IDs. Repeated unchanged polls cannot
  refresh a warning timer. Cover/overwrite leaves it pending; a full
  uncovered window marks it seen. A real non-error observation re-arms it
  for a later error, including error -> idle -> error before the first flash
  expires; failed/skipped/missing observations do not. It occupies
  flash/drift priority and never becomes schema drift or provider failure.
- **Provider diagnostic delivery:** a fresh enabled provider starts
  `NotYetObserved`; its first failure queues a diagnostic. Test both initial
  preparation and poll failures after `FinishRestart`: the summary with
  `Codex panes skipped: <N>` keeps its full `MSG_TTL`, then the diagnostic
  posts when uncovered. Filter/help/prompt/logs, an armed `Ctrl-x`, and an
  existing operation/drift message defer posting without starting a timer.
  Release the footer while polls are gated/backed off; event-loop delivery
  still runs. Coalesce pending diagnostics per provider and ready providers
  in Claude/Codex order. Explicit-`r` results survive recovery as labelled
  operation failures; recovery cancels pending automatic diagnostics.
- **Diagnostic categories/cooldown:** a fake clock alternates Codex complete/
  incomplete observations at the base interval, including changing raw reason
  text. Automatic diagnostics post at most once per 30 s; recovery and
  category changes do not reset that clock. Vary Claude `Cmd` stderr/exit
  codes and repeat the case with Codex OFF: all remain `CommandFailed`,
  with no text-driven event or active-message timer reset. A pending candidate
  may post after cooldown if still degraded; expiry alone creates no reminder.
  A failed explicit `r` bypasses cooldown but not the message/coverage guard,
  records its posting time, and wins over pending automatic candidates.
  A post-verb/wake-up failure has no cooldown exemption. Same-tick coalescing
  must not include a provider still in cooldown. Error text stays bounded.
- **Rendering and provider errors:** retain the existing width/height matrix
  and both palettes, with a populated Codex group covering all state glyphs.
  Select each Codex state at every size so the viewport actually renders it.
  Assert visible header counts and state contrast, unchanged gutter/age
  rails, and the full name budget after removing `> `, including widths
  34, 28 and 20. Preserve literal name content and the detail line, whose
  state is whole at the default (§12.6).
  With unchanged standing Codex error and no flash,
  34x40 still draws name/id/state/cwd detail; 34x8 clears no list row and
  keeps the selected row visible. Repeat with Claude-only and combined
  standing errors. A Claude `Ctrl-x` arm and transient error still wrap at
  34x8. Test the prefix exactly once in wrapped/unwrapped messages and tiny
  widths. First failure, healthy-to-degraded, and CATEGORY changes queue
  diagnostics subject to the guard/cooldown; failed `r` bypasses only the
  cooldown. Identical-category text changes do not re-flash. Render R's summary
  until expiry, then the queued diagnostic. Alternating observations and
  varying Claude stderr leave ordinary detail/list space available between
  rate-limited flashes; standing reasons remain truncated on one line.

**Ignored live tests** are opt-in and separate from those fixtures. The nine
cases in `codex::live_tests` share one harness. Require
`CCMUX_CODEX_LIVE_TEST=1`, `CCMUX_CODEX_LIVE_URL`, and an absolute
`CCMUX_CODEX_LIVE_TOKEN_FILE`; do NOT fall back to the production
`CCMUX_CODEX_URL` / `CCMUX_CODEX_TOKEN_FILE` / `CCMUX_CODEX_BIN` variables.
`CCMUX_CODEX_LIVE_BIN` optionally selects the CLI, defaulting to `codex`.
Missing opt-in/settings fail before credential reads or connections.

The harness serializes cases and takes a process-exclusion lock under
`~/.local/tmp/`. Use ONLY `tmux -L ccmux-probe`, with inherited
`TMUX`, `TMUX_PANE`, and `CODEX_REMOTE_TOKEN` removed from host commands.
Require that socket to have no existing server/sessions before any connection
or thread creation; never adopt or kill an existing server. Start it with
`-f /dev/null` so user tmux configuration/hooks do not participate. No
default-socket command, service restart/configuration change, or mutation
of a pre-existing thread is permitted.

Create only persistent `ccmux-probe-` threads in a unique probe cwd, with
luna/low and per-thread read-only sandbox / never-approve policy. The one
exception is the archive approval refusal case, whose thread uses
`approvalPolicy:"untrusted"` so that a command approval can be held. The
harness answers no other server request. It replies to that approval only
through the registry's ownership check, only for an owned thread and a turn
its creator connection started, at most once, and always with `decline`.
Record every returned ID in the in-memory ownership set and durable
`registry.jsonl` BEFORE naming or sending turns; the name must carry the
prefix. Record the installed CLI version and server `initialize.userAgent`
(the latter is the server's self-report, not proof from the installed binary). Keep registries
and result summaries under `~/.local/tmp/`; no credentials or raw wire
payloads go into logs. On failure, include a bounded, redacted last observation
(owned turn/status/error or pane snapshot). Redact before escaping/truncating;
retain both ends of large fields so a TUI prompt is not lost behind its header.
The live harness's broader owned-thread mutation registry remains separate
from the production allowlist, which contains only polling plus §12.4's
guarded archive transaction.

Mutation responses do not prove their effects are already visible. Open ONE
creator connection for the case's creation work and keep it through each
turn/start, progress observation, and terminal notification. Its connection
budget is the case budget, not an observer's short RPC budget. Give each
luna/low turn a 120 s monotonic lifecycle deadline starting BEFORE turn/start;
waiting for completion does not renew it. Ordinary cases have a 360 s budget
to accommodate two such turns plus setup/index observations. The two active
exit cases have 675 s: the same 360 s setup allowance plus a 315 s observer
budget. Their turn continues under the separate post-handoff waits below,
not the creator's pre-handoff deadline. Short-lived observers cannot create
threads or start turns. The throwaway server's placeholder sleep must outlast
the selected case budget, including a cleanup margin.

On the subscribed creator, wait for the matching `turn/completed`
notification BEFORE checking history/index visibility; an immediate history
snapshot is not its lifecycle signal. Check notifications already received
during the start response too. Ordinary close refuses a pending creator
turn. Deliberate handoff is the only successful mid-turn close path and needs
the owned in-progress command plus a matching verified TUI. Record creator
start, terminal, command-underway, handoff, and explicit close events without
raw wire content. Failures/timeouts still drop clients and run archive cleanup;
they never count as survival evidence.

For fresh read-only observers after handoff, turn visibility is bounded by
15 s. In BOTH active exit cases, allow 90 s for the 60 s sleep command to
finish (30 s observation margin), requiring command status `completed` and
exit code 0. Only AFTER observing that command completion, start a fixed
180 s wait for terminal turn status plus final `done`; repeated command
completion rows do not renew it. Keep the sleep at 60 s so graceful quit and
the active witness have room to finish. The observer connection budget is
315 s: 15 + 90 + 180, plus 30 s for connection/close overhead; neither its
outer deadline nor the case budget may silently retain the old short cap.
Thread state / history visibility waits use 15 s; foreground command start
uses 45 s, capped by its creator turn's deadline.
Missing rows and absent/unrecognized statuses remain pending. Explicit
`failed` or `interrupted` in a creator's terminal notification or an observer's
turn row fails immediately with the redacted `error` payload. Timeouts name
the condition and last observation. Scope RPC I/O to the active wait deadline
using a test-only transport hook; production polling keeps its fixed deadline.
Offline fixtures must prove one creator transport survives through terminal,
buffered/mismatched notifications do not misroute, pending close is refused,
observer mutations are refused, and handoff requires both witnesses. A fake
clock must cover slow setup followed by the full sleep and a slow final
model round, bounded command/final waits, and timeout diagnostics retaining
the last observed command and turn states with redaction.

For TUI readiness, wait for the composer (30 s), the literal slash command
echo (10 s), then send Enter once and wait for `/status` to identify the
launch thread (15 s). Do not depend on branding/banner text or a fixed sleep
before Enter. Set owned windows to 180x48 explicitly. Park/client-exit waits
are bounded too. Cleanup gets fresh exit/archive observation budgets and
preserves its diagnostic alongside any original case failure.

The shipped cases are:

- **Multi-attach and loaded/unloaded resume:** two real remote TUIs identify
  the same launch thread through `/status`; one exits while the other remains.
  Attach must not move `updatedAt` backwards; it may advance it, because
  server 0.155.1 rewrites the field on load and on the first attach (§11).
  The invariant that a metadata read never moves it belongs to the
  non-loading/non-subscribing case. Resume both a loaded thread and an
  unloaded persisted fixture.
  The fixture archives and unarchives ONLY its registered thread, then
  requires absent loaded membership and `notLoaded` before opening it. If
  archive/unarchive no longer produces that fixture, fail setup; do not claim
  natural unload timing was tested. Compare timestamps from AFTER fixture
  preparation, since archive/unarchive itself is outside the attach claim.
- **Non-loading/non-subscribing reads:** exercise `thread/list` (DB-only),
  `thread/loaded/list`, and `thread/read(includeTurns:false)` on separate
  fresh connections against both loaded and unloaded owned threads.
  `thread/unsubscribe` must report `notSubscribed` or `notLoaded`,
  respectively; loaded membership and `updatedAt` must remain unchanged.
  Settle the fixture first, then keep the side-effect assertions strict:
  retrying `thread/unsubscribe` could consume a regression and hide it.
- **DB-only freshness, pagination, and poll cost:** materialize two owned
  threads with trivial turns; DB-only must see each BEFORE scan-and-repair.
  Compare metadata before/after a scan restricted to the unique probe cwd.
  Every field must be equal, except that `cwd` is compared after
  canonicalizing both sides (§12.10).
  Follow loaded/history cursors with page size 1 across both owned IDs.
  Run five complete production observations over the real population,
  require both owned rows, and record durations/p95 against the 1,000 ms
  production poll budget. First allow a bounded warm-up for both rows to
  become visible; record warm-up attempts separately from the five measured
  polls. All measured polls must complete. DB-only convergence must precede
  any scan, and comparisons retain that pre-scan sample so repair cannot mask
  a stale index. Do not copy other threads' content into artifacts.
- **Graceful last-client exit with active completion:** materialize an owned
  thread with a trivial turn and attach the real TUI BEFORE starting its
  foreground `sleep 60`, so bootstrap cannot consume the active interval.
  Require an owned `item/started` notification for this turn's
  `commandExecution` with `status:inProgress` and the requested sleep command;
  a turn/start acknowledgement alone is not proof that work is underway.
  Recheck the already-identified TUI's owned pane, clear detached latch, and
  live recorded client descendants, close the creator explicitly, and
  `/quit`. Require the production park wrapper's rc=0/latch.
- **Abrupt last-client exit with active completion:** the same setup, but
  kill ONLY the registered pane. In BOTH exit cases, require the SAME turn
  to be active after client exit, then complete with successful command
  exit and final `done`, using read-only observers with no reattach. Wait for
  completion items as well as status; a completion-only first observation
  cannot count as the required active witness.
  Verify exit of the client descendants recorded under each owned pane
  (PID plus start time, no argv/environ reads). These cases cover `kill-pane`,
  not a separate native-client SIGKILL.
- **Archive idle loaded:** archive an owned idle loaded thread through the
  production guarded transaction; require it absent from `archived:false`,
  present in `archived:true`, still readable as `notLoaded`, and absent from
  loaded membership.
- **Archive notLoaded:** establish the owned archived/unarchived persisted
  fixture, require `notLoaded`, then archive it through production and assert
  the same archived-list/read/loaded postconditions.
- **Archive active refusal:** start an owned `sleep 5` turn, require fresh
  `active` status, and require production archive to return `StateChanged`.
  The same owned turn must subsequently complete and the thread return idle;
  cleanup cannot supply that evidence.
- **Archive approval refusal:** create an owned `untrusted`-policy thread,
  require fresh `waitingOnApproval`, and require production archive to return
  `StateChanged`. Require the same approval still pending, then decline that
  owned request through the creator and prove its marker command did not run.

Always close the owned clients and archive ONLY registered thread IDs;
never delete. Cleanup runs after case failure/panic as well as success,
attempts every registered ID, and verifies archival in DB-only history.
Cleanup deliberately does NOT wait indefinitely for terminal state: it may
archive a live or unknown-state turn and thereby interrupt it. This is
permitted ONLY for the registered disposable probe threads, so failed/hung
experiments leave no running probe work behind. Preserve the case's original
failure; an archive-induced abort is a teardown effect and must never count
as evidence that disconnect interrupted a turn or that a survival case
passed. The creator notification and pre-cleanup completion checks remain
the evidence gates.
Remove the throwaway server only after verifying its owned session/pane
inventory. Any archive, verification, or tmux cleanup failure FAILS the case;
a passing body never overrides failed cleanup. Offline harness tests cover
opt-in isolation, fixed socket/environment removal, mutation ownership, the
owned decline-only approval reply, symlink-aware `cwd` metadata comparison,
and continued cleanup after an individual archive failure.

Run only these ignored cases, not the older unrelated ignored tests:

```sh
CCMUX_CODEX_LIVE_TEST=1 \
CCMUX_CODEX_LIVE_URL=ws://127.0.0.1:8965 \
CCMUX_CODEX_LIVE_TOKEN_FILE=$HOME/.config/agents/codex-serve.token \
cargo test codex::live_tests:: -- --ignored --nocapture --test-threads=1
```

**Probe-established facts, not shipped live cases:** the historical ~30-minute
and current ~60-second natural idle unloads, last-client pending-approval
survival/replay, native-client SIGKILL, standalone-writer archive refusal, and
in-TUI
`/resume` / `/fork` / `/new` identity and default-cwd behavior remain the
recorded observations in `PROBE-FINDINGS.md` §§9–11 and the evidence limits in
§12.10. They need manual re-probing after a Codex upgrade before extending
those claims to the new version. A pass of the bounded suite does not
revalidate them. The 0.154.0 to 0.155.1 upgrade was re-probed in §11; the
claims it did not re-measure, including last-client pending-approval behavior,
standalone-writer refusal and the in-TUI identity flows, stay qualified to the
version that measured them. The long idle wait, external standalone process, and
interactive last-client approval/identity flows are intentionally outside the
automatic harness. The shipped approval case tests only the archive gate while
the creator remains attached.

Cross-runtime contention also remains probe-only (§9), not a shipped ignored
case. Future contention tests may use a tightly bounded owned stdio process,
never a second long-lived server. Live deadline/failure, credential rotation,
and resolver experiments require a controlled test endpoint and temporary
token file, not fault injection into the operator's server, credential, or host
configuration. Do not send an error reply to a live approval to test §12.4.

---

## 13. The narrow layout

A layout for windows too narrow for a sidebar beside the agent panes: a phone
in portrait over SSH, or a narrow desktop split. The sidebar's window switches
to it on its own when it gets narrow and back when it gets wide again. The
geometry is pure code in `src/narrow.rs`; the wiring is `src/app/narrow.rs`.

### 13.1 The problem

With tmux's default `window-size latest` the window takes the size of
whichever client typed last, so attaching from a phone shrinks it for every
client. tmux scales the existing cells proportionally: measured on 3.5a, a
window laid out `28 | 121 | 49/49` at 200x50 becomes `1 | 44 | 1/1` at 48x40,
and §1.3's pin then puts the sidebar back to 28 columns. Every agent pane
together gets 19 columns, extra panes end up 1 column wide, and the sidebar
cuts names at 28 columns.

### 13.2 The layout

The sidebar becomes a full-width **strip** across the top. Below it one
content pane, the **stage**, gets the rest of the height at full width. Every
other content pane is **collapsed** to one row under a border title.

```
┌──────────────────────────────────────────────┐  ← strip's border row (blank)
│ ccmux  5 sessions                          ● │  ← strip: the sidebar, full width
│── Blocked (1) ───────────────────────────────│
│  ▲ review auth pr                         4m │
│── Working (2) ───────────────────────────────│
│▌ ● api/refactor                           3m │
│  ◐ flaky test                             1m │
│ ⏎ view  w list  z full  x close       ? help │  ← footer
├─ ● api/refactor ─────────────────────────────┤  ← stage title (pane border)
│ ✶ Refactoring… 3m                            │
│   live Claude TUI, all 48 columns            │
│ ╭──────────────────────────────────────────╮ │
│ │ >                                        │ │
│ ╰──────────────────────────────────────────╯ │
├─ ◐ flaky test ───────────────────────────────┤  ← collapsed: title + 1 row
│   ? for shortcuts                            │
└──────────────────────────────────────────────┘
```

- **Nothing reflows sideways.** Every content pane is window-wide, staged or
  collapsed, so moving the stage, collapsing a pane or zooming changes only
  heights, and agent TUIs never re-wrap for it. Zooming the window instead
  would leave the hidden panes in their squashed cells.
- **Touch needs no bindings.** `mouse` is on (§1.2): tap the strip for the
  list, the stage to type, a collapsed pane's row to bring it up (§13.4).
- **The list and a session are on screen together**, and names fit: the strip
  is as wide as the window.

**`w`, tall list.** The strip takes every row the stage can spare, leaving the
stage at its minimum; `w` again restores it. Wide, `w` is still §8.1's full
width.

**`z`, full screen.** `resize-pane -Z` on the stage, which also focuses it;
tmux's `prefix z` releases it. Every hidden pane is already window-wide, so
the zoom changes only heights, and while it holds ccmux changes no geometry
(§1.3).

### 13.3 When it engages

```
narrow  ⇔  narrow_below > 0
        ∧  window_cols < narrow_below
        ∧  window_rows >= NARROW_MIN_ROWS          (16)
```

- `--narrow-below <COLS>` defaults to 90; `0` keeps every window wide. It
  travels in the sidebar argv (`main::sidebar_command`), and `t` and `R`
  start sidebars from that argv, so every tab shares one threshold. Unlike
  `--width` it is not a session option: a relaunch with a different value
  reaches only the sidebars that relaunch starts, and a running sidebar keeps
  its own until it is quit and healed back.
- Phone portrait (about 45–60 columns) is narrow; phone landscape and desktops
  are not. A window shorter than 16 rows cannot hold a 6-row strip and an
  8-row stage and keeps its layout.
- The window size is the extent of its panes (`tmux::window_extent`).
- A zoomed window is never laid out; the mode (`App::narrow.on`) stays what it
  was and is decided again on the first pass after the zoom ends.

**The pass.** `App::lay_out_for(pass)` replaces the bare pin: narrow, it
writes the stack (§13.6); wide, it puts back a window that was narrow, then
pins (§1.3). It runs as tick step 7, after every verb that used to end in a
pin, and from two terminal events:

- `Event::Resize`. Resizing the window resizes the sidebar's pane, so the
  sidebar gets `SIGWINCH` and crossterm delivers the event at once:
  `App::on_resize` re-reads the panes and runs the pass when the window is
  narrow or was. A wide window that stays wide waits for the tick, so the pin
  does not fight a border the operator is dragging. A stack the sidebar writes
  resizes the sidebar again; a resize pass therefore never rewrites the stack
  it last wrote, and the next tick still heals one dragged out of shape.
- `Event::FocusLost`, narrow only (`App::on_focus_lost`): the operator left
  the list for a pane, which takes the stage now. tmux reports a pane focus
  change only with `focus-events on` (measured on 3.5a); without it the tick
  stages the pane within one interval.

**One rule for every client.** Nothing is stored per device: the layout
follows the window's current size. With `window-size latest`, typing on the
desktop again widens the window and brings the wide layout back. With
`window-size smallest` the window stays narrow while the phone is attached and
the desktop shows the narrow layout too.

### 13.4 The stage and the titles

The stage is, in order (`App::stage_of`, `narrow::choose_stage`):

1. the window's active pane, when it is a content pane: selecting a pane (a
   tap, `prefix o`) is how the operator moves the stage;
2. otherwise the stage kept in memory: the last one chosen, the pane `Enter`,
   `v` or `s` just opened, or a closed stage's successor (§13.5);
3. otherwise the tallest content pane, ties to the lowest index: the stage a
   stack already shows, which is what a restarted sidebar picks up.

Panes never change places. tmux binds layout cells to panes in pane-list order
and ignores the ids in a layout string (§1.4, verified again on 3.5a), so the
stack lists the sidebar first and then every content pane in `pane_index`
order; moving the stage only changes which cell is tall. A sidebar that is not
first in its window gets no stack.

**Geometry** (`narrow::strip_rows`, `narrow::stack`). For a window `W x H`
with `c` content panes:

```
H       = strip + stage + (c - 1) + c           # c-1 collapsed rows, c separators
strip   = min(clamp(H / 3, 6, 12), spare)       # tall list (w): spare
spare   = H - (2c - 1) - STAGE_MIN               # STAGE_MIN = 8
stage   = H - strip - (2c - 1)
require   spare >= 6
```

- The strip's first row is its border (below), so the list gets `strip - 1`
  rows. At 48x40 with two content panes the strip is 12 rows and the stage
  25. A strip of at most 11 list rows already drops the detail block
  (`ui::list_viewport_rows`); the tall list can show it.
- With no room (`spare < 6`) nothing is written, and the footer says `too many
  panes for a narrow stack — z to zoom` once.
- The stack is one `select-layout` string through `tmux::apply_layout`'s
  checksum and gate (§1.4). Verified on 3.5a at 48x40: `48x40,0,0[48x12,0,0,0,
  48x25,0,13,1,48x1,0,39,2]` gives the sidebar 48x11 at row 1, the stage
  48x25, the collapsed pane 48x1.
- **Compare observed state** (§1.3): `Stack::matches` holds the geometry tmux
  shows once the stack is applied, and the pass writes only on a mismatch.

**Titles.** While narrow the window has `pane-border-status top` and
`narrow::TITLE_FORMAT`:

```
#{?#{==:#{pane_id},#{@ccmux_tab_sidebar}},,#[bold] #{?#{@ccmux_title},#{@ccmux_title},#{pane_current_command}} #[default]}
```

- The sidebar's border row stays blank: it is its window's
  `@ccmux_tab_sidebar`. The format holds no literal pane id because tmux runs
  a border format through `strftime` before expanding it, and a `%0` there
  never matches (measured on 3.5a).
- Each content pane ccmux has a session attached in gets the pane option
  `@ccmux_title`: the row's status glyph and label (`● api/refactor`), with
  `#` doubled, since a border draws `#[…]` in a value as a style and `##` as
  one `#` (`%` in a value is left alone; both measured). Any other pane,
  including one whose attach exited (`detached`), shows its command. A pass
  writes only titles that changed since this process last wrote
  (`tmux::set_pane_titles`, one enumeration for the R2 proof).
- Turning the border status on takes one row from the strip only; every other
  pane's title sits on the separator above it (measured: `48x8 → 48x7`).

### 13.5 Keys in the narrow layout

| Key | Narrow behaviour |
|---|---|
| `Enter` | Open here: jump to the pane (§8.3), which focuses it, and stage it at once. Open in another tab: switch to it as §8.3 does; that tab's sidebar lays itself out. Not open: open below the stage, stage it, focus stays in the list |
| `v` / `s` | As `Enter` on a session that is not open. Side by side means nothing at this width, and the picker (§8.4) never appears |
| `n` (Pi) | The new Pi pane opens below the stage, is staged, and is focused as it is wide |
| `x` | Close as §8.5. If it was the stage, the next content pane down takes the stage, or the one above when it was the last |
| `w` | Tall list on/off (§13.2) |
| `z` | Zoom the stage (§13.2). Wide: flashes `z zooms the stage in the narrow layout` and does nothing |
| `r` | Runs the pass, which re-applies the stack, then refreshes as §8.1 |
| everything else | Unchanged |

Every open in the narrow layout is `split-window -v -d` from the stage
(`App::open_target`, which every opening verb asks for its anchor).
tmux puts the new pane straight after the one it was split from in the pane
list (verified on 3.5a: splitting `%1` in `%0 %1 %2` gives `%0 %1 %3 %2`), so
it appears just below the stage. With the sidebar alone it splits the sidebar,
which leaves the strip on top.

### 13.6 Switching between layouts

**Wide → narrow** (`App::stack`):

```
1. zoomed                            -> nothing (§13.3)
2. a pick is up                      -> end it first (§8.4 restores its borders)
3. the sidebar alone                 -> nothing yet
   no room for a stack               -> nothing; flash once (§13.4)
4. no @ccmux_narrow_saved            -> record it, then the borders (tmux::enter_narrow)
5. @ccmux_title on every content pane that changed
6. select-layout <stack> unless the window already shows it
```

The record is `narrow::Saved` JSON: `#{window_layout}` and the content pane
ids in list order from the last **tick** or resize pass that found the window
wide, and the window-level `pane-border-status` and `pane-border-format`
(`None` for no override). The listing that first sees the window narrow
already shows tmux's squashed layout, so it is never what gets recorded, and a
verb's pass records nothing because its listing can predate its own
`select-layout`. A process with no wide pass behind it records an empty
layout. It is written BEFORE the first border write, the record-then-write
order of §8.4's labels, and never over an existing record: by then the
window's border values are the narrow layout's own.

**Narrow → wide** (`App::go_wide`, `tmux::leave_narrow`), on the first
unzoomed pass that finds the window wide with a record present, whatever
`--narrow-below` is now:

```
1. layout = saved.layout              when the content panes are saved.panes, in order
          = sidebar beside one even row  otherwise (narrow::row_layout, at pinned_width)
2. restore pane-border-status and pane-border-format (-u where there was none)
3. select-layout <layout>
4. unset @ccmux_title on every pane of the window
5. unset @ccmux_narrow_saved          LAST, so a failure part-way is finished next pass
6. pin_sidebar (§1.3)
```

The borders go back before the layout because turning `pane-border-status`
off gives the top row of panes a row back. An unreadable record is a future
build's: both border overrides are dropped and the even row is used. Measured
on 3.5a: a layout recorded at 200x50 and restored into a 200x50 window comes
back byte for byte; restored into 180x45, tmux scales it proportionally and
the pin puts the sidebar back.

**Restarts and crashes.** The record and the titles are window and pane
options, written only by that window's sidebar (§11.1), and they outlive the
process. A sidebar that starts in a window with a record (after `R`, or a
crash while narrow) uses it: still narrow, it carries on from step 5; wide, it
puts the window back.

### 13.7 Interactions

- **§1.3 pin, §1.4 evening.** Both stand down while `narrow.on`
  (`pin_sidebar_with`, `even_content`): a `resize-pane -x` or an even row
  would break the stack. The launcher's own pins can still land on a narrow
  window; the next pass re-applies the stack.
- **§8.4 picker.** Never shown while narrow. The two share the border
  options, and step 2 above ends a pick before the record is taken.
- **Unread marks (§11.6).** A pane one row tall is not on screen
  (`unread::pane_on_screen`): a collapsed pane shows one line of an agent TUI,
  which is not having looked at the session. The stage and a zoomed pane
  count.
- **Tabs (§11).** Each tab's sidebar decides from its own window's size. A
  background tab is resized when a client switches to it, and its sidebar then
  gets `Event::Resize`.
- **R1/R2.** Every write targets a validated `PaneId` in this session:
  `select-layout -t <sidebar>`, the two border options through the helper that
  refuses any other name (§8.4), the window record, and pane titles proven by
  one enumeration. Nothing targets another session, and nothing uses `-a`.
- **Degraded mode.** Nothing changes.

### 13.8 Rendering

The strip is the sidebar drawn at full width and low height; rows, glyphs,
group headers and the age column are unchanged. The footer's hint line is
`NARROW_HINTS`: `⏎ view  w list  z full`, then the wide line's pairs from `x`
on (`w back` while the tall list is on). The `?` help lists `w` as `full width
/ tall list` and `z` as `zoom the stage (narrow)`.

### 13.9 Tests

- `narrow::tests`: the threshold, `0` and the minimum height; the strip clamp
  and its yielding to the stage; the stack keeping pane order with the stage
  anywhere, and the geometry it expects; refusing a sidebar that is not first
  and a window too short; the stage order; the saved layout returned byte for
  byte only for the same panes, else the even row; a record from another
  version unread.
- `app::narrow::tests`: a selected pane takes the stage and keeps it while the
  list is used; a closed stage's successor; a collapsed pane is not seen.
- `live_narrow_round_trip` (ignored; run by name on the `ccmux-evenfix`
  socket): 200x50 → 48x40 stacks with titles and borders, a second resize
  writes nothing, `v` opens below the stage with no picker, `x` hands the
  stage down, and 48x40 → 200x50 gives the wide layout back byte for byte with
  every narrow option gone.

### 13.10 Not covered

- **A different layout per device at once.** tmux keeps one geometry per
  window, and grouped sessions share windows. A phone and a desktop each
  keeping their own layout at the same time needs windows of their own.
- **A 0-row collapsed pane.** tmux's minimum pane height is 1 (measured:
  `resize-pane -y 0` leaves 1), so a collapsed pane costs its title and one
  line. Hiding panes completely would mean `break-pane`, which breaks the §11
  tab map.

---

## Appendix A — mechanisms empirically verified during spec authoring

Everything in this table was executed against tmux 3.4 on this machine, in a
throwaway session, while writing this spec. It is in addition to — and
consistent with — `PROBE-FINDINGS.md`. Treat these as facts, not proposals; do
not spend implementation time re-deriving them.

| Claim | Evidence |
|---|---|
| `show-options -v @key` on an **unset** user option exits **1** with `invalid option: @key`; `-qv` yields empty stdout and exit **0**. | `-q` is therefore mandatory in `get_user_option`. |
| `set-option -t <sess> @ccmux_map <json>` round-trips JSON byte-for-byte through argv, including `"` and `\`. | Wrote `{"%1":{"session_id":"abc-123","name":"a b\"c"}}`, read back identical. |
| `set-option -w -t <PANE>` writes the WINDOW option of that pane's window, and a stale pane target fails LOUDLY. | On tmux 3.4: only that pane's window received the value; `-t '%999'` gave `no such window: %999`, exit 1, nothing written. |
| A window-id target has a silent-mistarget mode a pane target does not. | Bare `-t '@2'` wrote into a FOREIGN session's window; `-t '=ccmux:@99'` returned exit 0 and read/wrote ccmux's CURRENT window. Only a bad *index* errors. Hence: window ids are an identity in this crate, never a target. |
| `show-options -w -qv` does NOT inherit, but `#{@name}` format expansion DOES fall back window -> session -> global. | With a value set at both levels, `list-windows -F '#{@k}'` reported the window value for the marked window and the SESSION value for the unmarked ones; `show-options -w -qv` reported empty for the unmarked ones. This is why the per-tab options carry new names, and why `@ccmux_width` rides along free in the window read. |
| tmux never re-expands format sequences inside an option value. | A value containing `#{window_index}`, `##`, `#H`, `"` and `\` came back byte-identical through `#{@opt}`. JSON is safe to carry in a format string. |
| Window options die with their window; window ids are never reused; `renumber-windows on` shifts window INDICES when a tab closes. | Killed a window's last pane: the window and its `@ccmux_tab_hidden` were gone, and the window above it moved from index 3 to 2 while keeping id `@4`. |
| Two concurrent read-modify-writes of ONE session option silently lose a write; the same two writers against TWO window options both land. | Ran both pairs on a throwaway socket: the session option ended `{"ids":["B"]}` with A's value gone; the two window options held `["A"]` and `["B"]`. This experiment is the entire argument for §11. |
| `$TMUX_PANE` is set in a pane's process, so a sidebar can identify itself with no tmux call. | A pane launched by `new-window -- …` reported `PANE=%2`. |
| `select-window -t <PANE>` moves the session's current window. | Exit 0, and `#{window_active}` moved to that pane's window — which is what makes cross-tab `Enter` work through the existing `select_pane`. |
| `new-window -t '=<sess>:'` is exact-match and appends. | With `probe` and `probedecoy` alive, it created only in `probe`; the decoy kept its single window. |
| `display-message -p '#{@key}'` also reads user options and returns empty for unset. | Alternative reader; `show-options -qv` is the one specified. |
| `has-session -t <name>` → exit 0 when present, exit 1 (`can't find session`) when absent. | Basis of §1.2 step 3. |
| `new-session -P -F '#{pane_id}'` prints the new pane id directly. | No `list-panes \| head -1` needed. |
| `-n cc` names the window; `<sess>:cc` addresses it. | §1.2. |
| `split-window -h -t <p>` then `resize-pane -t <sidebar> -x 34` keeps the sidebar leftmost, full height, exactly 34 cols — across three nested splits and a mid-window `kill-pane`. | Full geometry trace in §1.3. |
| `resize-pane -x` on a **lone** pane is a no-op returning exit **0**. | Makes the unconditional per-tick re-pin safe. |
| `split-window -h -b -t <leftmost>` inserts a pane to the **left** and it becomes `pane_index 1`. | Basis of sidebar healing, §1.2 step 5b. |
| `--` is accepted before the shell-command by both `new-session` and `split-window`, and guards a command starting with `-`. | Basis of RULE Q3. |
| `set-option -t <sess> status off` works per-session. | §1.2 step 4e. |
| `/proc/<pid>/stat` gives `comm` parenthesized in field 2; ppid is the 2nd whitespace token after the **last** `)`. | Confirmed on a live shell whose ppid was the `kind:"interactive"` pid reported by `claude agents --json`. **Nothing consumes this any more** — §5.4 and the whole /proc walk were removed. |
| `claude agents --json` output matches PROBE-FINDINGS §1 exactly on the current build (2.1.245), including `id`/`state` absent for `kind:"interactive"`. | Re-read during authoring. |
| `claude --bg, --background` takes the prompt as a **positional** argument. | `claude --help`. Basis of RULE Q4. |
| `respawn-pane -k` keeps the pane id, its geometry and the window layout, and replaces only the command. | Across a whole-session `R`: every `%N` unchanged, every `pane_left,top WxH` unchanged, and all three `window_layout` checksums byte-identical (`5e48,…`, `a4a6,…`, `b263,…`). Basis of §8.11. |
| After the running binary's path is renamed over, `current_exe()` and `readlink /proc/self/exe` both answer `"<path> (deleted)"`, `exec` of that path is `ENOENT`, and `exec("/proc/self/exe")` runs the **old** image; `argv[0]` runs the **new** one. | Measured twice: once with a purpose-built probe, once end-to-end with two ccmux builds carrying distinct trailing image markers. After `R` the sidebar kept pid and start time (`exec` replaces the image, not the process) while `/proc/<pid>/exe` moved from the old inode to the new one. Basis of §8.11's `exe_path`. |
| A file can pass `is_file()` **and an execute bit** and still fail `execve`, and a file-mode pre-check cannot tell the difference. | A `chmod -x` failed with `EACCES`; a 22-byte file with mode 755 and `#!/nonexistent/interp` failed with `ENOENT`. Both passed every check `restart::runnable` can make. While the respawns ran BEFORE the `exec`, each one destroyed the other tab's sidebar pane on the way to that error — measured, layout `9e3c,200x50,0,0{34x50,0,0,3,165x50,35,0,2}` collapsing to `ac9f,200x50,0,0,2`. Basis of `probe` and of §8.11's `exec`-first ordering. |
| Running the candidate is a check a file-mode test is not. With `exec` first and the respawns moved into the new image, a binary that cannot run costs nothing. | Same `#!/nonexistent/interp` file, same rig, after the change: every pane id, every pid and both `window_layout` checksums byte-identical across `R`, and the sidebar flashed `the new ccmux will not start: No such file or directory (os error 2) — not restarting`. |
| The `exec`-first ordering bounds the damage even when `execve` SUCCEEDS and the new image dies — the case no pre-check can catch. | A file answering `--version` with `ccmux 9.9.9` and exiting 1 otherwise passed `probe`, was `exec`d, and closed only the pane that pressed `R`. The other tab was untouched: sidebar pid `1984234` unchanged, `window_layout` `9e3c,…` byte-identical. Before the change the same binary took every sidebar in the session. |
| `exec(2)` preserves the pid, which makes a pid-valued handoff token unforgeable by a process that merely inherited it. | `CCMUX_RESTART=<pid>`: the `exec`d image matched and ran one restart pass; the sidebars it respawned inherit nothing and ran none. Pane pids stable across three samples at 2 s intervals — no respawn loop. |

### A.1 A cautionary note that became RULE R1

While probing, a shell variable holding a pane target evaluated to the empty
string. `tmux split-window -t "" ...` did **not** error — tmux silently fell back
to the caller's current pane and created panes in an unrelated live session.
That is the entire reason `PaneId` is a validated newtype, mutating helpers take
mandatory targets, and `assert_in_session` gates every mutation (§2). An
`Option<PaneId>` reaching a tmux mutation is a bug even when it happens to work.

---

## Appendix B — v1 amendments (adversarial review)

Each entry amends the section named, was found by empirical reproduction against
a throwaway `-L ccmux` server, and is implemented. Where the spec pinned the old
behaviour, the pin is superseded by this appendix.

| Amends | Was | Is |
|---|---|---|
| §8.2 | `y` confirms whenever the modal is open. | `y` is ignored for 250 ms after the modal opens (`CONFIRM_ARM_DELAY`), and the event loop drains queued input the instant the modal is drawn. Type-ahead — a paste, or `Sync` typed without `/` — cannot stop an agent. The machinery has since been deleted from the crate. |
| §8.2 | `S` stops the selected session behind a `y`/`n` modal, and there is no way to delete one. | `Ctrl+X` stops it immediately with no modal, and a second `Ctrl+X` within two seconds deletes it and its worktree via `claude rm` (PROBE-FINDINGS §2). `S` is completely unbound and silent. The modal machinery has since been deleted from the crate entirely. |
| §8.2 | `CX_MIN_GAP` is 250 ms and every press stamps it on entry, so "a buffered burst of any length performs exactly one stop" and "holding `Ctrl+X` down deletes nothing". | Both were falsified live. The entry-only stamp measured DEQUEUE time, so the ~0.85 s the first press spent blocked inside `claude stop` plus the forced refresh became the gap: two `Ctrl+X` events ~100 ms apart deleted a session and its worktree. Presses now re-stamp when the handler returns, `run_delete` re-stamps after its own shell-out, and `main.rs` drains the tty after any keypress that blocked over `SLOW_KEY` (300 ms). And 250 ms was under every stock auto-repeat delay, so a hold released inside its first repeat interval deleted; `CX_MIN_GAP` is now 750 ms, clear of GNOME 500 / KDE 600 / X11 660. |
| §8.2 | A press suppressed by `CX_MIN_GAP` returns `Action::None` and draws nothing. | It flashes `too fast — press Ctrl+X again` and asks for a redraw. Silence was indistinguishable from a wedged sidebar: the press acted on nothing and left the previous line on screen. The window is not consumed. |
| §8.2 | A refused second press always flashes `moved off <label> — nothing deleted`. | It says `<label> left the list — nothing deleted` when the captured row is no longer in the list at all — `a` hiding Completed, or a `/` filter written against the worktree path that `claude stop` reverts. The refusal is unchanged and still fails safe; only the cause it names is. |
| §6.8, §8.2 | The overflow wrap needs the detail block, which exists only at height >= 12. | Below 12 the wrapped message is carved out of the bottom of the list (`overflow_rect`), capped so the header and one session row survive. `Ctrl+X`'s armed warning is 70 columns and the only line whose tail carries the consequence; a 34x10 sidebar was clipping it to `Ctrl+X again: delete rv burst tas…`. |
| §8.9 | Paste arrives as key events and runs the keymap. | Bracketed paste is enabled for the sidebar's lifetime. `Normal` discards a paste; `Filter` and `Prompt` take it as literal text with control characters stripped. |
| §1.2 step 5 | Any tmux session with the configured name is healed. | Healing requires `@ccmux_map` to be set, which only `configure_session` writes. A foreign session with a colliding name is refused, never split or resized. |
| §8.4 | The split anchor is chosen from the session-wide pane list. | Anchor selection is scoped to the sidebar's `#{window_index}`. `pane_left`, `pane_index` and `pane_active` are per-window, so the unscoped choice could open Claude in a window the operator is not looking at. `list_panes_in_session` stays session-scoped for `PaneMap::reconcile`. |
| §1.2 step 5b | The sidebar is re-inserted left of the session's leftmost pane. | Left of the leftmost pane **of the window that will host it** — the `cc` window by name, else the lowest window index. |
| §9.6, §1.2 step 6 | `inside_tmux()` decides "already inside" and `switch-client` vs `attach-session`. | `inside_target_server()` decides both: `$TMUX`'s socket path compared against the target server's own `#{socket_path}`. Under `--socket` the two disagree, which made the launcher either fail on `switch-client` or report success without creating anything. |
| §1.2 step 5 | `@ccmux_width` is written once at creation and never read. | It is the source of truth. `heal_sidebar` writes it; the running sidebar re-reads it each tick, so a relaunch with a new `--width` takes effect instead of being reverted. |
| §1.3, §1.4 | Geometry is re-asserted on every tick regardless of what the operator did with tmux keys. | `resize-pane` and `select-layout` both clear `#{window_zoomed_flag}` on 3.4, so the pin un-zoomed a window the operator had zoomed, within one tick. Both writes now yield while the flag is set, and resume when it clears. |
| §1.3, §1.4 | Nothing needs to re-assert geometry by hand, because the tick always does. | With the tick pin conditional and the even pass already off the timer, a window rearranged with tmux's own keys had no way back. `r` now re-asserts both, forced through the width check and the zoom, and flashes only when the window actually moved. |
| §1.3 | The tick pin spawns `resize-pane` unconditionally. | It spawns one only when `#{pane_width}` disagrees with the target, read from the enumeration the tick already makes. This is a state comparison, not the change-event guard §1.3 forbids, so a manual resize still heals on the next tick; an idle sidebar now writes nothing. |
| §1.3, §9.8 | The per-tick re-pin is unconditional; "tmux clamps `resize-pane`". | tmux does not clamp — it takes the columns from the other panes, and a 30-column window left a Claude pane at 1 column. The pin is bounded by the window (`MIN_CONTENT_COLS = 20`) and skipped while the sidebar is alone in its window. |
| §4.2 | Every tick spawns `claude agents`. | The spawn is gated on `watchers()`: a sidebar whose window no client is rendering polls nothing, and a payload unchanged for four polls widens the gap up to `IDLE_MAX = 30s`. Both collapse instantly on a keypress, on a change, on `r`, and on the transition back into view, which also forces a poll on that tick. "Rendering" is `#{window_active_clients}`, so a client attached through a grouped session still counts, and the gate answers `Unknown` — which polls — unless THIS tick's enumeration succeeded. Only step 4 of `tick` is gated; the tmux reads and the §1.3 pin stay on `interval`. A skip sets no `poll_error`, no `fail_streak` and runs no `reconcile_hidden`. |
| §4.2 | `fail_streak >= 3` widens the interval the event loop ticks on. | It widens `agents_interval()` only. `tick_interval()` is `interval`, flat: the tick is also the gate's edge detector, and only a successful poll clears `fail_streak`, so a backoff on the tick latched on a quiesced sidebar and slowed its wake-up, its §1.3 pin and its pane reconcile to the backoff. |
| §4.2 | `agents::poll()` is synchronous and unbounded. | Still synchronous and thread-free, now bounded by `POLL_TIMEOUT = 5s`; the child is killed and reaped on expiry and the timeout surfaces as §9.1's red indicator plus `agents: timed out after 5s`. A `tick()` slower than 1 s also drains buffered input, so keys typed at a frozen UI are not replayed against it. |
| §6.6 | Row budgets count chars; the overflow is "cosmetic". | Budgets count display columns (`model::display_width`). A CJK session name was deleting the age column, the pane badge and the selection bar, not merely overflowing. |
| §8.9 | `help_scroll` caps at 64; the logs scroll caps at `len - 1`. | Both clamp to `len - overlay_viewport`, written by `main.rs` each frame, so `k` after `G` always moves the view. |
| §6.8 | The footer truncates to one line. | A message wider than the sidebar takes over the detail block and wraps. §8.5's "agent still running" wording and §9.7's `no short id — …` refusals do not fit 34 columns. |
| §8.8, §8.1 | `Esc` in Normal quits when no filter is set. | `Esc` clears the filter and is otherwise inert; `q` and `Ctrl-c` remain the quit keys. |
| §6.2 | The header shows `matching/total` only while `/` is active. | It shows the ratio whenever fewer than all sessions are listed, so `a` (hide Completed) cannot leave the header contradicting the list. |
| §6.5 | The detail block renders `Status::Unknown("")` as `?`. | A `state: "done"` session renders `done`, matching `status_glyph`. The live payload omits `status` on almost every completed row. |
| §5.5 | `PaneEntry::name` is stored verbatim. | Truncated to 80 columns, and a failed `@ccmux_map` write is flashed once and clears `map_dirty` instead of being reissued every tick. tmux rejects a `set-option` value over ~16 KB. |
| §8.2 | A suppressed press flashes `too fast — press Ctrl+X again`. The open window's warning outranks it, so a refused second press changed nothing on screen, and the flash surfaced only once the window had lapsed, inviting a press that re-arms a Completed row or stops a running one. A press inside the settle was said not to consume the window. | A suppressed press flashes `too fast — press ignored`. While a window is open its warning becomes `too fast — Ctrl+X: delete <label> + worktree — cannot be undone` for the rest of that window. A press that cancels a settling delete says `too fast — delete cancelled` and closes the window with it, and a window that lapses after a refusal says `delete window closed — nothing deleted`. No Claude refusal names a next press. `CX_MIN_GAP` and `CX_SETTLE` are unchanged. |
| §1.1, §6, §6.5, §6.7, §8.2, §8.6, §10.1, §10.2, §12.6 | `--width` defaults to 34 and §6 targets 30–40 columns. The id line cuts its kind word (and a Codex state) mid-word when it does not fit; the help overlay and the `n` prompt are worded for 34 columns; `CWD_FLASH_MAX` is 60. | The default is `WIDTH_DEFAULT` (28), exactly `RAIL_MIN`, so it keeps the age rail. The kind word, and `codex`, are dropped whole when they do not fit, and from 27 columns a Codex state is never cut. Every help binding and prompt hint fits the default's 26 inner columns. `CWD_FLASH_MAX` is 40, the largest measured bound that keeps the arm flash whole in the 4-row carve at 28, `[codex!]` marker included. The `d` flash for a session with an open pane fits one line at 28, and the open flashes name the session by its label. Fixed flashes of 29 to 34 columns, such as `dispatched background session` and `restarted 2 sidebars, 3 panes`, wrap to two rows at 28 through §6.8's carve. |
| §1.4, §3.2, §3.5, §5.3, §5.5, §6.8, §8.1, §8.3, §8.4, §8.6, §8.9, §8.10, §8.11, §9.1, §9.4, §9.5, §9.7, §10.2, §12.1, §12.8, §12.9, §12.10, §12.11 | `o` opens in a vertical split and `s` in a horizontal one, always beside `split_anchor()`. | `v` (vim `:vsplit`) replaces `o`, which is unbound. With two or more panes beside the sidebar in its window, `v` and `s` work like nvim-tree's window picker: every guard runs first, each candidate gets a label (`A`–`Z`, then `1`–`9`, `0`) on its border through `pane-border-status`/`pane-border-format` and the pane option `@ccmux_pick`, and the next key opens beside the labelled pane or cancels. The window-level border options are saved to `@ccmux_pick_saved` before the first write and restored exactly; a sidebar that dies mid-pick is healed by the window's next sidebar. With one candidate or none, and always for `Enter`, placement is `split_anchor()` as before. |
