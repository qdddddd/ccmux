//! The narrow layout (SPEC §13): pure geometry, no tmux calls.
//!
//! Below `--narrow-below` columns the sidebar becomes a full-width strip at the
//! top of its window and every content pane is stacked under it at the full
//! window width: one tall pane, the stage, and the rest one row each.

use crate::tmux::{self, PaneId, PaneInfo};

pub const NARROW_BELOW_DEFAULT: u16 = 90;
/// Shorter windows keep the wide layout: a strip and a stage must both fit.
pub const NARROW_MIN_ROWS: u16 = 16;
/// The strip's rows, counting the border row that `pane-border-status top`
/// takes from it: border, header, three list rows, footer.
pub const STRIP_MIN: u16 = 6;
pub const STRIP_MAX: u16 = 12;
pub const STAGE_MIN: u16 = 8;
/// A pane this short shows one line of an agent TUI: not enough to count as
/// having looked at the session (§13.7).
pub const COLLAPSED_ROWS: u16 = 1;

/// The window-level `pane-border-format` while narrow. The sidebar's own
/// border row stays blank, found as its window's `@ccmux_tab_sidebar`; a
/// content pane shows its `@ccmux_title`, or its command when ccmux has none
/// for it. No literal pane id: tmux runs a border format through `strftime`
/// before expanding it, and a `%0` there never matches (verified on 3.5a).
/// Styles stay one per `#[...]`: a comma inside `#{?…}` separates branches.
pub const TITLE_FORMAT: &str = "#{?#{==:#{pane_id},#{@ccmux_tab_sidebar}},,\
    #[bold] #{?#{@ccmux_title},#{@ccmux_title},#{pane_current_command}} #[default]}";

pub fn is_narrow(cols: u16, rows: u16, narrow_below: u16) -> bool {
    narrow_below > 0 && cols < narrow_below && rows >= NARROW_MIN_ROWS
}

/// Rows for the strip of a `rows`-tall window holding `content` panes besides
/// the sidebar, or `None` when the stage cannot get `STAGE_MIN` rows. `tall`
/// (narrow `w`) gives the strip everything but the stage's minimum.
pub fn strip_rows(rows: u16, content: usize, tall: bool) -> Option<u16> {
    let c = u16::try_from(content).ok().filter(|&c| c > 0)?;
    // `c` separators and `c - 1` collapsed rows.
    let fixed = c.checked_mul(2)?.checked_sub(1)?;
    let spare = rows.checked_sub(fixed)?.checked_sub(STAGE_MIN)?;
    if spare < STRIP_MIN {
        return None;
    }
    Some(if tall { spare } else { (rows / 3).clamp(STRIP_MIN, STRIP_MAX).min(spare) })
}

/// The stage of a WINDOW-SCOPED slice: `explicit` when it is a content pane,
/// else the active content pane, else the tallest (the stage a stack already
/// shows), ties to the lowest index.
pub fn choose_stage(panes: &[PaneInfo], sidebar: &PaneId, explicit: Option<&PaneId>) -> Option<PaneId> {
    let content = || panes.iter().filter(|p| &p.id != sidebar);
    if let Some(p) = explicit.and_then(|e| content().find(|p| &p.id == e)) {
        return Some(p.id.clone());
    }
    if let Some(p) = content().find(|p| p.active) {
        return Some(p.id.clone());
    }
    content()
        .max_by_key(|p| (p.height, std::cmp::Reverse(p.index)))
        .map(|p| p.id.clone())
}

/// One stacked layout: the `select-layout` string and the pane geometry tmux
/// shows once it is applied with `pane-border-status top`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stack {
    pub layout: String,
    /// `(pane, left, top, width, height)` per pane, in pane-list order.
    pub expected: Vec<(PaneId, u16, u16, u16, u16)>,
}

impl Stack {
    /// Does the window already show this stack? Compares what is on screen,
    /// never whether anything changed (§1.3).
    pub fn matches(&self, panes: &[PaneInfo]) -> bool {
        panes.len() == self.expected.len()
            && self.expected.iter().all(|(id, left, top, width, height)| {
                panes.iter().any(|p| {
                    &p.id == id && p.left == *left && p.top == *top && p.width == *width && p.height == *height
                })
            })
    }
}

/// The sidebar and content panes of a WINDOW-SCOPED slice in pane-list order,
/// or `None` unless the sidebar comes first: tmux binds layout cells to panes
/// by list position and ignores the ids in the string (§1.4).
fn ordered<'a>(panes: &'a [PaneInfo], sidebar: &PaneId) -> Option<(&'a PaneInfo, Vec<&'a PaneInfo>)> {
    let mut all: Vec<&PaneInfo> = panes.iter().collect();
    all.sort_by_key(|p| p.index);
    let (first, rest) = all.split_first()?;
    (&first.id == sidebar).then(|| (*first, rest.to_vec()))
}

/// The stack for a WINDOW-SCOPED slice: the sidebar as a strip across the top,
/// then every content pane in pane-list order, `stage` tall and the rest one
/// row. Panes never change places; moving the stage changes which cell is
/// tall. `None` leaves the window alone.
pub fn stack(panes: &[PaneInfo], sidebar: &PaneId, stage: &PaneId, tall: bool) -> Option<Stack> {
    let (sb, content) = ordered(panes, sidebar)?;
    if !content.iter().any(|p| &p.id == stage) {
        return None;
    }
    let (cols, rows) = tmux::window_extent(panes);
    let strip = strip_rows(rows, content.len(), tall)?;
    let fixed = u16::try_from(content.len()).ok()?.checked_mul(2)?.checked_sub(1)?;
    let stage_rows = rows.checked_sub(strip)?.checked_sub(fixed)?;

    let mut cells = format!("{cols}x{strip},0,0,{}", sb.id.num());
    // `pane-border-status top` turns the strip's first row into its border;
    // every other pane's title sits on the separator above it.
    let mut expected = vec![(sb.id.clone(), 0, 1, cols, strip - 1)];
    let mut y = strip + 1;
    for p in content {
        let h = if &p.id == stage { stage_rows } else { COLLAPSED_ROWS };
        cells.push_str(&format!(",{cols}x{h},0,{y},{}", p.id.num()));
        expected.push((p.id.clone(), 0, y, cols, h));
        y += h + 1;
    }
    let body = format!("{cols}x{rows},0,0[{cells}]");
    Some(Stack { layout: format!("{:04x},{body}", tmux::layout_checksum(&body)), expected })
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

const SAVED_VERSION: u32 = 1;

/// `@ccmux_narrow_saved`: what the narrow layout displaced, written to the
/// window before its first narrow write and removed when it goes wide.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Saved {
    v: u32,
    /// `#{window_layout}` from the last wide listing; empty when there was
    /// none, which restores the even row.
    pub layout: String,
    /// The content panes `layout` was taken with, in pane-list order.
    pub panes: Vec<String>,
    /// Window-level `pane-border-status` before; `None` = no override.
    pub status: Option<String>,
    /// Window-level `pane-border-format` before; `None` = no override.
    pub format: Option<String>,
}

impl Saved {
    pub fn new(layout: String, panes: Vec<String>, status: Option<String>, format: Option<String>) -> Self {
        Self { v: SAVED_VERSION, layout, panes, status, format }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        serde_json::from_str::<Self>(raw).ok().filter(|s| s.v == SAVED_VERSION)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("Saved serializes")
    }
}

#[cfg(test)]
mod tests;
