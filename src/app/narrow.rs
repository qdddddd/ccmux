//! The narrow layout's wiring (SPEC §13): one pane fills the sidebar's window
//! at a time, the list or a session, and the way in and out. The geometry
//! itself is `crate::narrow`, pure.

use super::*;
use crate::narrow::{self as geom, Saved};

/// Everything the narrow layout keeps, as one field of `App`.
#[derive(Debug, Default)]
pub struct Narrow {
    /// `--narrow-below`; 0 keeps every window wide.
    pub below: u16,
    /// What the last layout pass found: the window is narrow. Keys and the
    /// footer read this.
    pub on: bool,
    /// `#{window_layout}` and the content panes in list order from the last
    /// pass that found the window wide: what the way in records. The pass
    /// that first sees the window narrow already reads tmux's squashed layout.
    wide: Option<(String, Vec<String>)>,
}

/// Who asked for a layout pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pass {
    /// The tick, a resize or a focus change: heal whatever is on screen, from
    /// a listing no write of this process has followed.
    Tick,
    /// A verb, after its own writes: heal, but its listing can predate them
    /// (`split_session` evens after its refresh), so it records nothing.
    Verb,
}

impl App {
    /// The sidebar and its window, WINDOW-SCOPED.
    fn own_scope(&self) -> Option<(PaneId, Vec<PaneInfo>)> {
        let sb = self.sidebar_pane.clone()?;
        let win = tmux::window_of(&self.panes, &sb)?;
        Some((sb, tmux::panes_in_window(&self.panes, win)))
    }

    fn wants_narrow(&self, scoped: &[PaneInfo]) -> bool {
        let (cols, _) = tmux::window_extent(scoped);
        geom::is_narrow(cols, self.narrow.below)
    }

    /// Lay the sidebar's window out for its size (§13.3): one pane at a time
    /// while it is narrow, §1.3's width pin while it is wide, and the switch
    /// between them. Step 7 of `tick`, and every verb that used to end in a
    /// pin.
    pub(super) fn lay_out(&mut self) {
        self.lay_out_for(Pass::Verb);
    }

    pub(super) fn lay_out_for(&mut self, pass: Pass) {
        if self.degraded {
            return;
        }
        // A verb's listing can predate its own writes, and a narrow pass
        // decides the zoom from it: read the window again first.
        if pass == Pass::Verb && self.narrow.on {
            self.refresh_panes();
        }
        let Some((sb, scoped)) = self.own_scope() else {
            return;
        };
        let record = scoped.iter().find_map(|p| p.narrow_saved.clone());
        if self.wants_narrow(&scoped) {
            self.narrow.on = true;
            self.full_screen(&sb, &scoped, record.as_deref());
            return;
        }
        self.narrow.on = false;
        // §1.3: a wide window's zoom is the operator's. A record means the
        // zoom is the narrow layout's own, and it goes with the record.
        if record.is_none() && tmux::window_zoomed(&self.panes, &sb) {
            return;
        }
        match record {
            Some(raw) => self.go_wide(&sb, &scoped, &raw),
            None if pass == Pass::Verb => {}
            None => {
                let ids = content(&scoped, &sb).iter().map(|p| p.id.as_str().to_owned()).collect();
                self.narrow.wide = scoped.first().and_then(|p| p.window_layout.clone()).map(|l| (l, ids));
            }
        }
        self.pin_sidebar();
    }

    /// `Event::Resize`: the window changed size, so decide its layout now
    /// rather than on the next tick. A wide window that stays wide waits for
    /// the tick, so the pin does not fight a border the operator is dragging.
    pub fn on_resize(&mut self) {
        if self.degraded || self.sidebar_pane.is_none() {
            return;
        }
        self.refresh_panes();
        let wants = self.own_scope().is_some_and(|(_, scoped)| self.wants_narrow(&scoped));
        if wants || self.narrow.on {
            self.lay_out_for(Pass::Tick);
        }
    }

    /// The terminal reported focus-in or focus-out. Narrow, focus moved by a
    /// plain `select-pane` (the README's `prefix e`, `prefix o`), which
    /// releases the zoom: the pane that has focus now fills the window at once
    /// rather than on the next tick (§13.4).
    pub fn on_focus_change(&mut self) {
        if self.narrow.on {
            self.on_resize();
        }
    }

    /// Every narrow pass (§13.6): the record on the way in, every pane
    /// window-wide under the zoom, and the active pane zoomed.
    fn full_screen(&mut self, sb: &PaneId, scoped: &[PaneInfo], record: Option<&str>) {
        // §8.4: the picker's labels live on pane borders, which a zoom hides.
        if self.pick.is_some() {
            self.end_pick();
        }
        let old = record.map(|raw| Saved::parse(raw).unwrap_or_else(Saved::unreadable));
        if old.as_ref().is_none_or(Saved::titled) {
            let saved = match &old {
                // An older build's record keeps its layout; a later build's
                // has none this one can trust.
                Some(o) => Saved::new(o.layout.clone(), o.panes.clone()),
                None => {
                    let (layout, panes) = self.narrow.wide.clone().unwrap_or_default();
                    Saved::new(layout, panes)
                }
            };
            if let Err(e) = tmux::record_narrow(&self.tmux_session, sb, &saved, old.as_ref()) {
                self.flash(format!("narrow layout failed: {}", tmux_msg(&e)), MsgLevel::Warn);
                return;
            }
        }
        // The sidebar alone already fills its window.
        if scoped.len() < 2 {
            return;
        }
        let mut zoomed = tmux::window_zoomed(scoped, sb);
        if geom::needs_column(scoped)
            && let Some(column) = geom::column(scoped)
            && tmux::apply_layout(&self.tmux_session, sb, &column).is_ok()
        {
            // `select-layout` releases a zoom.
            zoomed = false;
        }
        if zoomed {
            return;
        }
        let Some(active) = scoped.iter().find(|p| p.active) else {
            return;
        };
        // `zoom_to`, not a toggle: it reads the zoom again itself.
        if let Err(e) = tmux::zoom_to(&self.tmux_session, &active.id) {
            self.flash(format!("zoom failed: {}", tmux_msg(&e)), MsgLevel::Warn);
        }
    }

    /// Narrow → wide (§13.6): the saved layout when the window still holds
    /// the panes it held then, else the sidebar beside one even row; the zoom
    /// goes with it, and the pin that follows fixes the width.
    fn go_wide(&mut self, sb: &PaneId, scoped: &[PaneInfo], raw: &str) {
        let saved = Saved::parse(raw).unwrap_or_else(Saved::unreadable);
        let cols = self.pinned_width().unwrap_or_else(|| self.requested_width());
        let layout = geom::wide_layout(scoped, sb, cols, &saved);
        if let Err(e) = tmux::leave_narrow(&self.tmux_session, sb, &saved, layout.as_deref()) {
            self.flash(format!("wide layout failed: {}", tmux_msg(&e)), MsgLevel::Warn);
        }
    }

    /// Where `Enter`, `v`, `s` and a new pane split in the narrow layout
    /// (§13.5): the tallest pane whose cell can be halved. When none can, the
    /// column first shares the rows out again; that releases the zoom, which
    /// the new pane's own zoom then replaces.
    pub(super) fn narrow_anchor(&mut self) -> Option<PaneId> {
        let (sb, scoped) = self.own_scope()?;
        if let Some(anchor) = geom::split_anchor(&scoped) {
            return Some(anchor);
        }
        if let Some(column) = geom::column(&scoped) {
            let _ = tmux::apply_layout(&self.tmux_session, &sb, &column);
            self.refresh_panes();
        }
        let (sb, scoped) = self.own_scope()?;
        // tmux refuses a split with no room, and says so.
        Some(geom::split_anchor(&scoped).unwrap_or(sb))
    }

    /// Focus `pane`. Narrow, a pane in the sidebar's window also fills it
    /// (§13.5); a pane in another tab is that tab's sidebar's to lay out.
    pub(super) fn focus_pane(&self, pane: &PaneId) -> Result<(), tmux::TmuxError> {
        let here = self.sidebar_window().is_some() && tmux::window_of(&self.panes, pane) == self.sidebar_window();
        if self.narrow.on && here {
            tmux::zoom_to(&self.tmux_session, pane)
        } else {
            tmux::select_pane(&self.tmux_session, pane)
        }
    }
}

/// The content panes of a WINDOW-SCOPED slice, in pane-list order.
fn content<'a>(scoped: &'a [PaneInfo], sidebar: &PaneId) -> Vec<&'a PaneInfo> {
    let mut panes: Vec<&PaneInfo> = scoped.iter().filter(|p| &p.id != sidebar).collect();
    panes.sort_by_key(|p| p.index);
    panes
}

#[cfg(test)]
mod tests;
