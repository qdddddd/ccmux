//! The narrow layout (SPEC §13): pure geometry, no tmux calls.
//!
//! Below `--narrow-below` columns one pane fills the sidebar's window at a
//! time, the list or a session, through tmux's zoom. Under the zoom every pane
//! is window-wide, so changing which one fills the window changes only its
//! height.

use crate::tmux::{self, PaneId, PaneInfo};

pub const NARROW_BELOW_DEFAULT: u16 = 90;
/// The shortest cell `split-window -v` can halve: two one-row panes and the
/// separator between them.
const SPLIT_MIN_ROWS: u16 = 3;

pub fn is_narrow(cols: u16, narrow_below: u16) -> bool {
    narrow_below > 0 && cols < narrow_below
}

/// Is the pane's listed geometry its cell? Not for the zoomed pane, which tmux
/// lists at the size of the window; every hidden pane keeps its cell.
fn shows_cell(p: &PaneInfo) -> bool {
    !(p.window_zoomed && p.active)
}

/// Does a WINDOW-SCOPED slice need `column` under its zoom: is some pane whose
/// cell is listed narrower than the window?
pub fn needs_column(panes: &[PaneInfo]) -> bool {
    let (cols, _) = tmux::window_extent(panes);
    panes.iter().filter(|p| shows_cell(p)).any(|p| p.left != 0 || p.width != cols)
}

/// Every pane of a WINDOW-SCOPED slice window-wide, top to bottom in pane-list
/// order, the rows shared evenly. tmux binds layout cells to panes by list
/// position and ignores the ids in the string (§1.4), so the order is the
/// list's. `None` when the window cannot give every pane a row.
pub fn column(panes: &[PaneInfo]) -> Option<String> {
    let mut all: Vec<&PaneInfo> = panes.iter().collect();
    all.sort_by_key(|p| p.index);
    let n = all.len();
    let (cols, rows) = tmux::window_extent(panes);
    let inner = rows.checked_sub(u16::try_from(n.checked_sub(1)?).ok()?)?;
    let shares = tmux::even_shares(inner, n)?;
    let mut cells = Vec::with_capacity(n);
    let mut y = 0;
    for (p, h) in all.iter().zip(&shares) {
        cells.push(format!("{cols}x{h},0,{y},{}", p.id.num()));
        y += h + 1;
    }
    let body = if n == 1 { cells.remove(0) } else { format!("{cols}x{rows},0,0[{}]", cells.join(",")) };
    Some(format!("{:04x},{body}", tmux::layout_checksum(&body)))
}

/// Where an open splits in a WINDOW-SCOPED slice (§13.5): the tallest pane
/// whose cell is listed and can be halved, ties to the lowest index. `None`
/// when no such pane is tall enough.
pub fn split_anchor(panes: &[PaneInfo]) -> Option<PaneId> {
    panes
        .iter()
        .filter(|p| shows_cell(p) && p.height >= SPLIT_MIN_ROWS)
        .max_by_key(|p| (p.height, std::cmp::Reverse(p.index)))
        .map(|p| p.id.clone())
}

/// The sidebar and content panes of a WINDOW-SCOPED slice in pane-list order,
/// or `None` unless the sidebar comes first (§1.4).
fn ordered<'a>(panes: &'a [PaneInfo], sidebar: &PaneId) -> Option<(&'a PaneInfo, Vec<&'a PaneInfo>)> {
    let mut all: Vec<&PaneInfo> = panes.iter().collect();
    all.sort_by_key(|p| p.index);
    let (first, rest) = all.split_first()?;
    (&first.id == sidebar).then(|| (*first, rest.to_vec()))
}

/// The wide layout put back when the window widens: the layout saved on the
/// way in when the window still holds exactly the panes it held then, in the
/// same order; otherwise the sidebar at `sidebar_cols` beside one even row.
/// `None` when not even the row fits.
pub fn wide_layout(panes: &[PaneInfo], sidebar: &PaneId, sidebar_cols: u16, saved: &Saved) -> Option<String> {
    let (_, content) = ordered(panes, sidebar)?;
    let ids: Vec<&str> = content.iter().map(|p| p.id.as_str()).collect();
    if !saved.layout.is_empty() && ids == saved.panes.iter().map(String::as_str).collect::<Vec<_>>() {
        return Some(saved.layout.clone());
    }
    row_layout(panes, sidebar, sidebar_cols)
}

/// The sidebar at `sidebar_cols`, full height, beside every content pane in
/// one even row, for a WINDOW-SCOPED slice.
pub fn row_layout(panes: &[PaneInfo], sidebar: &PaneId, sidebar_cols: u16) -> Option<String> {
    let (sb, content) = ordered(panes, sidebar)?;
    let (cols, rows) = tmux::window_extent(panes);
    let n = content.len();
    let x0 = sidebar_cols.checked_add(1)?;
    let inner = cols.checked_sub(x0)?.checked_sub(u16::try_from(n.checked_sub(1)?).ok()?)?;
    let shares = tmux::even_shares(inner, n)?;
    let mut cells = format!("{sidebar_cols}x{rows},0,0,{}", sb.id.num());
    let mut x = x0;
    for (p, w) in content.iter().zip(&shares) {
        cells.push_str(&format!(",{w}x{rows},{x},0,{}", p.id.num()));
        x += w + 1;
    }
    let body = format!("{cols}x{rows},0,0{{{cells}}}");
    Some(format!("{:04x},{body}", tmux::layout_checksum(&body)))
}

const SAVED_VERSION: u32 = 2;

/// `@ccmux_narrow_saved`: the wide layout the narrow layout displaced, written
/// to the window on the way in and removed when it goes wide.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Saved {
    v: u32,
    /// `#{window_layout}` from the last wide listing; empty when there was
    /// none, which restores the even row.
    pub layout: String,
    /// The content panes `layout` was taken with, in pane-list order.
    pub panes: Vec<String>,
    /// Version 1 only: the window-level `pane-border-status` and
    /// `pane-border-format` that build replaced with pane titles (`None` = no
    /// override). Read, never written.
    #[serde(default, skip_serializing)]
    pub status: Option<String>,
    #[serde(default, skip_serializing)]
    pub format: Option<String>,
}

impl Saved {
    pub fn new(layout: String, panes: Vec<String>) -> Self {
        Self { v: SAVED_VERSION, layout, panes, status: None, format: None }
    }

    /// A record this build can read: its own, or version 1's.
    pub fn parse(raw: &str) -> Option<Self> {
        serde_json::from_str::<Self>(raw).ok().filter(|s| (1..=SAVED_VERSION).contains(&s.v))
    }

    /// What an unreadable record (a later build's) stands for: no layout, and
    /// border options that may not be the operator's, dropped back to the
    /// global config.
    pub fn unreadable() -> Self {
        Self { v: 0, ..Self::new(String::new(), Vec::new()) }
    }

    /// Did an older build write this record? Version 1's layout replaced the
    /// window's border options with pane titles, and those go back first.
    pub fn titled(&self) -> bool {
        self.v < SAVED_VERSION
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("Saved serializes")
    }
}

#[cfg(test)]
mod tests;
