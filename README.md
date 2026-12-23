# ccmux

A tmux-backed, neovim-style frontend for Claude Code background sessions,
Codex sessions, local Pi sessions and local agy (Antigravity CLI)
conversations.

`claude agents` gives you a fleet view. ccmux gives you a workspace: a session
list pinned to the left of a tmux window, with the real agent TUIs open in
splits to its right. tmux keeps everything alive across detaches and SSH drops.

```
┌──────────────────┬───────────────────────┐
│ ccmux  5       ● │                       │
│── Blocked (1) ───│                       │
│  ▲ review auth pr│                       │
│                  │                       │
│── Working (2) ───│   live Claude TUI     │
│▌ ● api/refactor  │                       │
│  ◐ flaky test    │   ✶ Refactoring… 3m   │
│                  │   >                   │
│── Idle (1) ──────│                       │
│  ○ docs/readme   │                       │
│                  │                       │
│── Completed ─────│                       │
│  ✓ bump deps     │                       │
├──────────────────┤                       │
│ name  api/refac… │                       │
│ id    3f9a07c2   │                       │
│ cwd   ~/src/api  │                       │
│ j/k move ⏎ open  │                       │
└──────────────────┴───────────────────────┘
```

## Install

```sh
cargo install --path .
```

Requires `tmux` and the `claude` CLI on `PATH`, and Rust with edition 2024.
The `codex`, `pi` and `agy` CLIs are needed to open their respective sessions.
Listing agy conversations also needs the `sqlite3` CLI.

## Launch

```sh
ccmux                     # create or attach the `ccmux` tmux session
ccmux --session work      # a differently named session
ccmux --width 40 --dark   # wider sidebar, dark palette
```

Running `ccmux` again from another terminal attaches the same session. If a
sidebar was quit with `q`, running `ccmux` puts it back. Each launch from
outside the session also applies its `--width` (default `28`) to every sidebar
in it, so pass `--width 34` to keep the previous default; `RR` keeps the
current width.

| Flag | Default | Meaning |
|---|---|---|
| `--session <NAME>` | `ccmux` | tmux session name, `[A-Za-z0-9_-]{1,64}` |
| `--width <COLS>` | `28` | Sidebar width, clamped to `20..=120` |
| `--narrow-below <COLS>` | `90` | Show one pane at a time, the list or a session, in windows narrower than this; `0` never does |
| `--light` / `--dark` | light | Palette. Not auto-detected |
| `-L`, `--socket <NAME>` | tmux default | Use a separate tmux server |
| `--interval <MS>` | `2500` | Poll interval, for `ccmux sidebar` only |
| `--codex-url <URL>` | loopback, if the token file exists | Codex app-server endpoint; empty disables Codex |
| `--codex-token-file <PATH>` | under `$XDG_CONFIG_HOME` or `$HOME` | Codex bearer-token file path; never a token |

The palette can also be set with `CCMUX_THEME=dark`. A flag wins over the
variable. `CCMUX_CLAUDE_BIN` overrides the `claude` binary, and
`CCMUX_TMUX_SOCKET` is the variable form of `--socket`. The Codex variables
are `CCMUX_CODEX_URL`, `CCMUX_CODEX_TOKEN_FILE`, `CCMUX_CODEX_BIN` and
`CCMUX_CODEX_IMPORTS`, described under Codex sessions.

## Codex sessions

Codex is on by default when `~/.config/agents/codex-serve.token` exists;
disable it with `--codex-url ''`. If `$XDG_CONFIG_HOME` is set and non-empty,
ccmux uses `$XDG_CONFIG_HOME/agents/codex-serve.token` instead. Override the
defaults when pointing ccmux at another existing Codex app-server:

```sh
ccmux --codex-url ws://127.0.0.1:8965 \
  --codex-token-file "$HOME/.config/agents/codex-serve.token"
```

The environment equivalents are `CCMUX_CODEX_URL` and
`CCMUX_CODEX_TOKEN_FILE`; flags take precedence. `CCMUX_CODEX_BIN`
selects the Codex executable. `CCMUX_CODEX_IMPORTS=show` lists the Claude
conversations Codex Desktop imported as threads; they are hidden by default
because they duplicate rows the sidebar already shows from Claude and no
Codex work happens in them. A thread nobody has prompted yet is not listed
either: `codex --remote` started without `resume` creates one, and the
server keeps it after that client quits. It appears with its first prompt.
Settings follow new tabs and `RR` restarts.
The token is read inside each attach pane, never placed in tmux options or
command arguments. An empty URL disables Codex; an absent URL uses the
loopback default above.

Opening a Codex row attaches to that thread, and from Codex 0.155.1 an attach
rewrites the thread's update time, so the row's age resets and it sorts to the
top.
Codex 0.155.1 also asks whether you trust a directory the first time you start
it there; that prompt belongs to a local `codex` start, not to the remote
attach ccmux uses, and ccmux never answers it for you.

Only loopback `ws://` is supported: `localhost`, `127.0.0.0/8` or
`[::1]`. For a remote server, open your own SSH tunnel, for example
`ssh -N -L 8965:127.0.0.1:8965 host`, then use the local URL above.

Loopback does not prove which process owns the port. If the server is down,
another process that binds the configured port receives the
`Authorization: Bearer` header on the next automatic poll and roughly every
10 seconds once failure backoff engages. This matters on shared multi-user
hosts; run there with `--codex-url ''` or `CCMUX_CODEX_URL=` unless the
endpoint is trusted. A process under your own uid can already read the token
file.

The list includes loaded threads and unloaded threads updated in the last
seven days, limited to persistent, top-level threads. They share a final
**Codex** group, with blocked threads first and unloaded threads last.
Names have no provider prefix. `◇` means unloaded; it does not establish
the last turn's outcome.

`Enter/v/s/t` open the official Codex TUI; `x` closes a pane while work
stays on the server. Filtering, navigation, `d/u` and `r` work
as usual; `r` also reloads credentials and DNS. `Ctrl-x` stops the current
Codex turn, including one waiting for approval. Press it again within 2 s
to permanently delete the thread and close its ccmux panes. Idle and unloaded
threads need no stop; the first press offers deletion directly. The second
press checks that the thread is still idle or unloaded before deleting it.
`L` still refuses. In the Codex section, `a` opens a new Codex session form
with the selected session's cwd and an empty task field. Submitting starts
the task in the background and selects its row when it appears. Elsewhere,
`a` creates a Claude session. `RR` skips Codex panes.

After `/quit` in the Codex TUI, the pane parks: Enter resumes, `s` opens a
shell, `q` closes it. The pane map records the **launch target**.
`/resume`, `/new` and `/fork` can change the TUI's thread without
changing that record: sidebar Enter/`x` still refer to the original launch,
and a parked retry returns to it.

Codex deletion uses `thread/delete` and cannot be undone. The working
directory is kept. As with Claude, the first press keeps the conversation
available to resume; only the second press deletes it.

## Pi sessions

The **Pi** group lists saved sessions by most recently modified. The row uses
Pi's session name, or the first prompt if the session has no name. ccmux scans
`~/.pi/agent/sessions/` by default. It also honors `PI_CODING_AGENT_DIR`,
`PI_CODING_AGENT_SESSION_DIR` and the user-level `sessionDir` setting. Set
`PI_CODING_AGENT_SESSION_DIR` to list files from a custom directory used with
Pi's `--session-dir`. `CCMUX_PI_BIN` selects the Pi executable. These variables
must be available to the sidebar's tmux environment.

Use `Enter`, `v`, `s` or `t` to resume a session in the Pi TUI. `/quit` in Pi
parks the pane. Enter resumes its current session, `s` opens a shell, and `q`
closes the pane. `x` closes the pane and ends its local Pi process.
On a Pi row or the Pi group heading, press `a` to choose a working directory
and open a new Pi session in a side-by-side split. The directory field supports
`~`, `Tab` completion, and creating a missing directory with a second `Enter`.
When Pi switches sessions in a ccmux pane, the row for the new session links
to that same pane as soon as Pi saves it, including unnamed sessions. Reopen
Pi panes launched before installing a build with session tracking.
`d/u` hide and restore rows, `r` refreshes, and `RR` skips Pi panes.

Exit any running Pi client for the session before deleting its file. On a Pi
row, press `Ctrl-x`, then press it again within 2 seconds after the confirmation
appears. This permanently deletes the selected `.jsonl` file. ccmux checks for
active panes it opened for the session in this workspace, and closes the panes
parked on it once the file is gone. A Pi row represents a saved file. It carries no live turn or unread status.

## agy sessions

The **agy** group lists the Antigravity CLI's saved conversations, most
recently active first. The row uses agy's conversation title, or the first
prompt before agy has titled it. ccmux reads
`~/.gemini/antigravity-cli/conversation_summaries.db` through the `sqlite3`
CLI, which ships with macOS and is the `sqlite3` package on most Linux
distributions. Empty conversations and subagent conversations are not listed.
`CCMUX_AGY_BIN` selects the agy executable. `sqlite3`, `agy` and the variable
must be available to the sidebar's tmux environment.

A row shows `●` while a turn runs and `○` otherwise. A turn that ends while no
pane showing it is on screen gets the green unread mark, as Claude turns do.

Use `Enter`, `v`, `s` or `t` to resume a conversation with
`agy --conversation <id>` in its workspace directory. agy has no server to
detach from: the agy process in the pane is the conversation, so `x` ends it,
together with any turn in progress, which then gets no unread mark. `/quit` parks the pane. Enter resumes the
conversation the pane last showed, `s` opens a shell, and `q` closes the pane.
On an agy row or the agy group heading, `a` asks for a working directory and
opens a fresh agy in a side-by-side split. agy asks before it works in a
directory it does not trust yet; ccmux leaves that prompt to you.

ccmux starts agy with a `statusLine` command, passed through `--settings`,
that reports the open conversation to its pane. The command prints nothing,
so agy's own status line stays as it is. It is how a fresh pane links to the
conversation agy creates at the first prompt, and how a pane follows
`/resume`. After `/new`, agy creates the conversation at the next prompt, so
until then the pane stays linked to the one it showed before. If agy's `settings.json` already defines a `statusLine`, ccmux
keeps it and starts agy without the link. A pane then stays mapped to the
conversation it opened, and a fresh pane maps to none, so resuming it from the
park prompt starts another new conversation.
`d/u` hide and restore rows, `r` refreshes, and `RR` skips agy panes.

On an agy row, press `Ctrl-x`, then press it again within 2 seconds after the
confirmation appears. This runs `agy conversations clean --yes <id>`, which
permanently deletes the conversation and its subagents. ccmux refuses while a
pane it opened is running the conversation (a parked pane does not count), and
agy refuses a conversation that another agy process has open. A delete closes
the panes parked on the conversation.

## Keys

Stop and delete behavior depends on the selected provider.

| Key | Action |
|---|---|
| `j` / `k`, arrows | Next / previous session |
| `g` / `G` | First / last session |
| `Ctrl-d` / `Ctrl-u` | Half a page down / up |
| `Tab` / `Shift-Tab` | Next / previous group |
| `Ctrl-j` / `Ctrl-k` | Next / previous unread (green) row, wrapping |
| `Enter` | Jump to the session's pane, or open it in a vertical split |
| `v` / `s` | Open in a side-by-side / stacked split. With two or more panes beside the sidebar, pick which one to split |
| `t` | Open in a new tab after the current one |
| `x` | Close the session's pane. Claude and Codex work stays on the server |
| `Ctrl-x` | Claude/Codex: stop or offer deletion. Pi: offer file deletion. agy: offer conversation deletion. Press again within 2 s to confirm |
| `a` | Start a session for the selected provider |
| `L` | Show the session's logs |
| `d` / `u` | Hide the row from the list / undo the last hide |
| `/` | Filter by name, cwd or short id |
| `r` | Refresh, and re-assert the layout |
| `w` | Toggle full width: widen the sidebar to fit the longest name, again to restore |
| `R` | Respawn the selected session (Claude worker + panes, or Pi/Codex/agy pane), even if busy |
| `RR` | Restart ccmux and idle agents after an upgrade (press twice within 500 ms) |
| `?` | Help |
| `q` | Quit the sidebar. Sessions and panes are untouched |
| `Esc` | Cancel a pending delete, or clear the filter |
| `Ctrl-c` | Quit from any mode |

`v` and `s` follow vim's naming: `v` (`:vsplit`) puts panes side by side, `s`
stacks them. When the sidebar's window has two or more other panes, `v` and `s`
work like nvim-tree's window picker: each pane gets a letter on its border
(`A`, `B`, …) and the footer reads `pick pane A–C  Esc: ✕`. Press a letter to
split that pane; `Esc` or any other key cancels. With one other pane or none,
they split straight away, as they do in a zoomed window. `Enter` never asks:
it splits the active pane, or, when the sidebar itself is active, the rightmost
other pane of its window.

Inside the overlays, `j`/`k`, `Ctrl-d`/`Ctrl-u` and `g`/`G` scroll. In the
`a` prompt, `Tab` moves between the task and cwd fields and `Enter` submits.
Pasted text is never run as keys.

To jump from a session's pane to the sidebar with the cursor on that
session's row, bind a key in `~/.tmux.conf` that records the pane it was
pressed in before focusing the sidebar. tmux only tells the sidebar it gained
focus with `focus-events` on, which is off by default; after turning it on,
re-attach running clients.

```tmux
set -g focus-events on
bind e run-shell 'sb="#{@ccmux_tab_sidebar}"; [ -n "$sb" ] && tmux set -p -t "$sb" @ccmux_jump_from "#{pane_id}" \; select-pane #{?#{@ccmux_narrow_saved},-Z,} -t "$sb" || tmux display-message "no ccmux sidebar in this window"'
```

`#{?#{@ccmux_narrow_saved},-Z,}` only acts in a narrow window (see Narrow
windows), where it hands the full screen straight to the list.

The cursor stays put when the pane holds no ccmux session, when the row is
hidden by `/` or `d`, or outside the list (an overlay or prompt is open).
Focusing the sidebar any other way leaves the cursor alone.

## The list

Claude rows list only background sessions: those started with `claude --bg` or `a`.
Interactive Claude sessions cannot be attached into a split, so they are left out.

Groups run **Blocked**, **Working**, **Idle**, **Completed**, **Pi**, **Codex**,
**agy**. The first four contain Claude rows. Pi, Codex and agy each have their
own group.
Empty groups have no header.

| Glyph | Meaning |
|---|---|
| `▲` yellow | Blocked on a permission prompt or question |
| `●` orange | Working |
| `◐` blue | Working, waiting on input |
| `○` gray | Idle |
| `✓` green | Completed |
| `■` gray | Stopped. Opening it resumes it |
| `◇` gray | Saved Pi session or unloaded Codex thread |
| `?` purple | An unrecognized state, or Codex `systemError`; the footer reports the value or runtime error |
| `▌` aqua | Open in a pane in this tab |
| `▌` grey | Open in a pane in another tab |
| `2` | The tab it is open in. `+` means tab 10 or higher |
| Green row background | Finished a turn you have not looked at yet |

The pale green background (hidden while the cursor is on the row)
appears when a row that ccmux saw working finishes its turn
on its own. A stop, a question or a permission prompt does not set it.
It clears once a pane showing that session is on screen in any tab, or
when you press `Enter`, `v`, `s` or `t` on the row. A pane you parked with
`Ctrl+Z` does not count as showing it. Every tab shows the same marks, and
they survive `RR`. A mark can appear up to 30 s after the turn ends, because
ccmux polls a quiet fleet less often. For the same reason, a turn you
watched end can still be marked if you left that tab before its next poll.

`d` hides a row from the list and nothing else: the agent keeps running and its
pane stays open. Hidden rows are kept for the life of the tmux session.

## Layout

The sidebar keeps its width. ccmux checks it on every poll and resizes it only
when it is wrong, so a split or a manual resize heals on the next tick.

`v`, `s` and `x` spread the panes ccmux opened evenly along the split axis. A
window mixing `v` and `s` panes is a tree, and is left as you built it. Panes
are never re-evened on a timer, so a border you drag stays put.

A zoomed pane (`prefix z`) stays zoomed. The automatic resizing above pauses
while the window is zoomed.

`r` re-evens the panes and re-pins the sidebar, even through a zoom. In a
window with mixed splits, it balances the widths within each side-by-side
group and keeps stacked pane heights. The footer says when the layout changes.

### Narrow windows

When the window is narrower than `--narrow-below` columns (default 90), such
as a phone in portrait, ccmux shows one pane at a time: the list, or a session.

```
 the list                                a session
┌──────────────────────────────────┐    ┌──────────────────────────────────┐
│ ccmux  5 sessions              ● │    │ ✶ Refactoring… 3m                │
│── Blocked (1) ───────────────────│    │   the agent gets the whole       │
│  ▲ review auth pr             4m │ ⏎  │   screen                         │
│── Working (2) ───────────────────│ ─→ │                                  │
│▌ ● api/refactor               3m │ ←─ │                                  │
│  ◐ flaky test                 1m │ prefix e                              │
│                                  │    │ ╭──────────────────────────────╮ │
│ ⏎ view  x close  t tab    ? help │    │ │ >                            │ │
└──────────────────────────────────┘    └──────────────────────────────────┘
```

- `Enter` shows the selected session full screen, opening it first if it is
  not open. `v` and `s` open the same way; there is no picker.
- `prefix e` (see Keys) brings the list back with the cursor on that session.
  Moving focus any other way, such as `prefix o`, shows the pane that gets it.
- `x` closes a session's pane and the list stays on screen.

ccmux does this with tmux's zoom, over panes that all keep the window's full
width, so an agent's output never re-wraps when you switch. Without
`focus-events on`, a switch made outside ccmux settles on the next poll.

When the window widens again, ccmux restores the layout it had before, or an
even row if panes were opened or closed in between. With tmux's default
`window-size latest`, the window follows whichever client typed last, so
typing on the desktop again brings the wide layout back.

## Tabs

`t` opens a session in a new tmux window right after the current one, with its own sidebar. Once a second tab
exists, the header shows which tab you are in and the list shows where each
session is open. `Enter` and `x` work across tabs.

A tab closes when its last pane does. Running `ccmux` again restores any tab's
missing sidebar. Windows you create yourself are never touched.

## Detaching

`Ctrl-z` in a Claude pane detaches from the session. The agent keeps running.
The pane then waits instead of closing:

```
[ccmux] attach exited (rc=0). resume: claude attach 3f9a07c2
[ccmux] enter=resume  s=shell  q=close pane:
```

- **enter** re-attaches in the same pane.
- **s** gives you a login shell in the pane. It is behind a key because shell
  startup files that touch tmux would run against the ccmux server.
- **q** closes the pane.

While a pane is detached, the sidebar no longer counts it as open, and `RR`
leaves it alone. `x` still closes it.

## Starting a session with `a`

For Claude and Codex, `a` asks for a task and a working directory, prefilled
from the selected row. For Pi and agy, it asks for a working directory and
opens the TUI. The directory field expands `~` and `Tab`-completes. If the directory
does not exist, a second `Enter` creates it. Only one level is created, and
never over an existing file.

For Claude and Codex, the cursor moves to the new session once it is listed.
Moving the cursor yourself first cancels that.

## Restarting after an upgrade

After `cargo install` or a `claude` upgrade, the running processes still use
the old binaries. Press `R` twice within 500 ms to restart them in place.
Windows, panes and layout stay as they are.

Press `R` once to respawn only the selected session, whatever its state.
ccmux waits 500 ms for a second `R` before acting; another key cancels the
pending restart. On a Claude background row, `claude respawn` runs (a working
or blocked turn is interrupted, and a stopped session starts) and that
session's managed panes reconnect. On a Pi, Codex or agy row, ccmux respawns
its managed pane in place (`respawn-pane -k`), reviving a parked pane if none
is active and leaving login shells untouched; for Codex, server work stays on
the server. Sidebars keep running. `RR` also works with no row selected.

| Target | What `RR` does |
|---|---|
| This sidebar | `exec` |
| Other tabs' sidebars | `respawn-pane` |
| Claude panes ccmux opened | `respawn-pane` with `claude attach` |
| Idle or done agents in those panes | `claude respawn <id>` once per session, then `claude attach <id>` in each pane |
| Idle or done background agents running outside this workspace's pane map | `claude respawn <id>` even if attached elsewhere |
| Working or blocked agents | Skipped, and counted as `busy` |
| Stopped sessions and dormant agents | Skipped, never started |
| Detached panes | Skipped, and counted as `skipped` |
| Codex panes | Skipped; the app-server is untouched |
| Pi panes | Skipped |
| agy panes | Skipped |

A restarted agent keeps its id and conversation even if reattaching a pane fails.
Its age resets and the CLI may show its short id as its name until it stops.
Pane scrollback is lost. **Restarting a worker disconnects all its clients.**
Only managed panes in this workspace reconnect automatically. In other
terminals, run `claude attach <id>` again or press Enter in a parked ccmux pane.

`RR` checks that the new binary runs before it restarts anything. If it does not,
nothing is touched and the footer shows the error. It also requires Codex flag
support, even with Codex disabled, so `RR` cannot roll back to a pre-Codex build.

Before installing a pre-Codex build, quit every running sidebar with `q` and
close Codex panes, or kill the whole ccmux tmux session. A mixed-version `t`
can leave a new tab without a sidebar because the old binary rejects the Codex
flags. An old sidebar that adopts a Codex-bearing window can also discard its
v2 pane map, including Claude pane records, and strip Codex dismissal tags.

## Safety

- `x` closes a pane. This ends a local Pi or agy process, and with it an agy
  turn in progress. Claude and Codex work stays on the server.
- `d` only hides a row.
- On a Claude row, `Ctrl-x` is the only verb that can **delete** a session.
  The first press stops it; the conversation is kept and `Enter` resumes it.
  A second press within 2 s runs `claude rm`, which deletes the session and
  its git worktree. `claude rm` refuses a worktree with uncommitted or
  unpushed work.
- On a Codex row, the first `Ctrl-x` interrupts an active turn and arms a
  two-second window. The second performs a fresh status read, permanently
  deletes the stopped thread, and closes its mapped panes.
- The footer names the session while the delete window is open.
  Moving between Claude rows does **not** close it; a second press on another
  row deletes nothing. Selecting a Codex row closes it. A Codex delete window
  closes on any row move, provider change or repeated press, and further
  presses until its 2 s would have ended only say
  `delete window closed — nothing deleted`. A press within 750 ms of the
  previous one is ignored, and the footer says so; a held key deletes nothing.
- A delete closes the panes parked on that session and leaves login shells open.
- On a Pi row, the first `Ctrl-x` offers file deletion. A confirmed second press removes the session file.
- On an agy row, the first `Ctrl-x` offers deletion. A confirmed second press
  runs `agy conversations clean`, which removes the conversation and its subagents.
- `RR` runs `claude respawn` only on idle or done agents. `R` respawns the
  selected session in any state. Neither deletes a session.
- Every tmux command is scoped to the ccmux session. Panes in your other
  sessions are never touched.

## Polling

The sidebar runs `claude agents --json --all` every 2.5 s, but only while its
window is on screen. A list that stops changing is polled less often, down to
every 30 s. A keypress or `r` restores the fast rate. The header dot is hollow
while polling is paused.

When Codex is on, its poll shares that tick under a 1000 ms budget covering
connect, send and read together, so a slow or unreachable app-server cannot
stall the sidebar for longer than that.

## Degraded mode

`ccmux sidebar` also runs outside tmux. The list, filtering, `a`, `L`,
`d` and `u` work, and so does `Ctrl-x` on Claude, Pi and agy rows. `Enter`, `v`, `s`, `t`,
`x`, `R`, `RR` and `Ctrl-x` on Codex rows refuse with a message, and so does `a`
for a Pi or agy session, which needs a pane. `L` never applies to Pi and agy
rows.

## Development

```sh
cargo build
cargo test
cargo clippy --all-targets
```

Tests that drive a real tmux server or `claude` are `#[ignore]`d. Run them by
name, one at a time, because the tmux socket is process-global:

```sh
cargo test -- --ignored --nocapture live_even_layout
```

The Codex cases are gated on three variables and run as one filtered group,
against an app-server you already have:

```sh
CCMUX_CODEX_LIVE_TEST=1 \
CCMUX_CODEX_LIVE_URL=ws://127.0.0.1:8965 \
CCMUX_CODEX_LIVE_TOKEN_FILE=$HOME/.config/agents/codex-serve.token \
cargo test codex::live_tests:: -- --ignored --nocapture --test-threads=1
```

They create, name and remove only the threads they start themselves, use a
private tmux server, and never touch the default one. Without the variables
they refuse to run rather than falling back to your Codex configuration.

Try the launcher against a throwaway tmux server:

```sh
ccmux --socket ccmux-test --session scratch
tmux -L ccmux-test kill-server
```

`SPEC.md` is the implementation contract. `PROBE-FINDINGS.md` records the tmux,
Claude and Codex behaviour it is based on.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in ccmux by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.
