//! The narrow layout's wiring (SPEC §13): which layout the sidebar's window
//! gets, which pane is the stage, and the way in and out. The geometry itself
//! is `crate::narrow`, pure.

use super::*;
use crate::narrow::{self as geom, Saved};

/// Everything the narrow layout keeps, as one field of `App`.
#[derive(Debug, Default)]
pub struct Narrow {
    /// `--narrow-below`; 0 keeps every window wide.
    pub below: u16,
    /// What the last layout pass found: the window is narrow. Keys and the
    /// footer read this. A zoom leaves it as it was (§13.3).
    pub on: bool,
    /// `w` while narrow: the strip takes every row the stage can spare.
    pub tall: bool,
    /// The pane the stack shows tall. Follows the active content pane; an
    /// open sets it to the new pane and a close to the successor.
    pub stage: Option<PaneId>,
    /// `#{window_layout}` and the content panes in list order from the last
    /// pass that found the window wide: what the way in records. The pass
    /// that first sees the window narrow already reads tmux's squashed layout.
    wide: Option<(String, Vec<String>)>,
    /// `@ccmux_title` values this process wrote, so a pass writes changes only.
    titles: BTreeMap<PaneId, String>,
    /// The last stack written from a resize, so the resize that write causes
    /// cannot write it again (§13.3).
    applied: Option<String>,
    /// The last pass found no room for a stack: flashed once, not every tick.
    misfit: bool,
}

/// Who asked for a layout pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pass {
    /// The tick: heal whatever is on screen, from a listing no write of this
    /// process has followed.
    Tick,
    /// A verb, after its own writes: heal, but its listing can predate them
    /// (`split_session` evens after its refresh), so it records nothing.
    Verb,
    /// `Event::Resize`: write only what this size has not had yet. Every
    /// stack this writes resizes the sidebar again.
    Resize,
}

/// The content panes of a WINDOW-SCOPED slice, in pane-list order.
fn content<'a>(scoped: &'a [PaneInfo], sidebar: &PaneId) -> Vec<&'a PaneInfo> {
    let mut panes: Vec<&PaneInfo> = scoped.iter().filter(|p| &p.id != sidebar).collect();
    panes.sort_by_key(|p| p.index);
    panes
}

impl App {
    /// The sidebar and its window, WINDOW-SCOPED.
    fn own_scope(&self) -> Option<(PaneId, Vec<PaneInfo>)> {
        let sb = self.sidebar_pane.clone()?;
        let win = tmux::window_of(&self.panes, &sb)?;
        Some((sb, tmux::panes_in_window(&self.panes, win)))
    }

    fn wants_narrow(&self, scoped: &[PaneInfo]) -> bool {
        let (cols, rows) = tmux::window_extent(scoped);
        geom::is_narrow(cols, rows, self.narrow.below)
    }

    /// Lay the sidebar's window out for its size (§13.3): the stack while it
    /// is narrow, §1.3's width pin while it is wide, and the switch between
    /// them. Step 7 of `tick`, and every verb that used to end in a pin.
    pub(super) fn lay_out(&mut self) {
        self.lay_out_for(Pass::Verb);
    }

    pub(super) fn lay_out_for(&mut self, pass: Pass) {
        if self.degraded {
            return;
        }
        let Some((sb, scoped)) = self.own_scope() else {
            return;
        };
        // §1.3: a zoom is the operator's. The mode is decided again after it.
        if tmux::window_zoomed(&self.panes, &sb) {
            return;
        }
        let record = scoped.iter().find_map(|p| p.narrow_saved.clone());
        if self.wants_narrow(&scoped) {
            self.narrow.on = true;
            self.stack(&sb, &scoped, record.is_some(), pass);
            return;
        }
        self.narrow.on = false;
        self.narrow.misfit = false;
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
            self.lay_out_for(Pass::Resize);
        }
    }

    /// The terminal reported focus-out. Narrow, that is the operator leaving
    /// the list for a pane (a tap, `prefix o`), and that pane takes the stage
    /// now rather than on the next tick (§13.4).
    pub fn on_focus_lost(&mut self) {
        if self.narrow.on {
            self.on_resize();
        }
    }

    /// Wide → narrow, and every narrow pass after it (§13.6).
    fn stack(&mut self, sb: &PaneId, scoped: &[PaneInfo], recorded: bool, pass: Pass) {
        // §8.4: the picker borrows the same border options. Its own restore
        // runs first, so the record below holds the operator's values.
        if self.pick.is_some() {
            self.end_pick();
        }
        let Some(stage) = self.stage_of(sb, scoped) else {
            // The sidebar alone: nothing to stack yet.
            return;
        };
        let Some(stack) = geom::stack(scoped, sb, &stage, self.narrow.tall) else {
            if !std::mem::replace(&mut self.narrow.misfit, true) {
                self.flash("too many panes for a narrow stack — z to zoom", MsgLevel::Warn);
            }
            return;
        };
        self.narrow.misfit = false;
        if !recorded {
            let wide = self.narrow.wide.clone().unwrap_or_default();
            if let Err(e) = tmux::enter_narrow(&self.tmux_session, sb, wide, geom::TITLE_FORMAT) {
                self.flash(format!("narrow layout failed: {}", tmux_msg(&e)), MsgLevel::Warn);
                return;
            }
        }
        self.write_titles(sb, scoped);
        if stack.matches(scoped) {
            return;
        }
        if pass == Pass::Resize && self.narrow.applied.as_deref() == Some(stack.layout.as_str()) {
            return;
        }
        if tmux::apply_layout(&self.tmux_session, sb, &stack.layout).is_ok() {
            self.narrow.applied = Some(stack.layout);
        }
    }

    /// The stage for this pass (§13.4): the active content pane when there is
    /// one, because selecting a pane (a tap, `prefix o`) is how the operator
    /// moves the stage; else the one kept; else `choose_stage`'s fallback.
    fn stage_of(&mut self, sb: &PaneId, scoped: &[PaneInfo]) -> Option<PaneId> {
        if let Some(active) = scoped.iter().find(|p| p.active && &p.id != sb) {
            self.narrow.stage = Some(active.id.clone());
        }
        let stage = geom::choose_stage(scoped, sb, self.narrow.stage.as_ref())?;
        self.narrow.stage = Some(stage.clone());
        Some(stage)
    }

    /// `@ccmux_title` on the window's content panes: the row's glyph and name
    /// on a pane ccmux has a session attached in, nothing on any other (its
    /// border shows its command). Writes only what changed since this process
    /// last wrote; a failed write is retried on the next pass.
    fn write_titles(&mut self, sb: &PaneId, scoped: &[PaneInfo]) {
        let changes: Vec<(PaneId, Option<String>)> = content(scoped, sb)
            .into_iter()
            .map(|p| (p.id.clone(), if p.detached { None } else { self.pane_title(&p.id) }))
            .filter(|(id, want)| self.narrow.titles.get(id) != want.as_ref())
            .collect();
        self.narrow.titles.retain(|id, _| scoped.iter().any(|p| &p.id == id));
        if changes.is_empty() || tmux::set_pane_titles(&self.tmux_session, sb, &changes).is_err() {
            return;
        }
        for (id, title) in changes {
            match title {
                Some(t) => self.narrow.titles.insert(id, t),
                None => self.narrow.titles.remove(&id),
            };
        }
    }

    fn pane_title(&self, pane: &PaneId) -> Option<String> {
        let entry = self.map.get(pane)?;
        let title = match self.sessions.iter().find(|s| s.provider == entry.provider && s.session_id == entry.session_id) {
            Some(sess) => format!("{} {}", crate::ui::title_glyph(sess), session_label(sess)),
            None if !entry.name.trim().is_empty() => entry.name.trim().to_owned(),
            None => entry.short_id.clone(),
        };
        // A border draws `#[…]` in a value as a style, and `##` as one `#`
        // (verified on 3.5a); `%` in a value is left alone.
        Some(title.replace('#', "##"))
    }

    /// Narrow → wide (§13.6): the saved layout when the window still holds
    /// the panes it held then, else the sidebar beside one even row; then the
    /// border options back, and the pin that follows fixes the width.
    fn go_wide(&mut self, sb: &PaneId, scoped: &[PaneInfo], raw: &str) {
        // Only ccmux writes the record, so an unreadable one is a future
        // build's: its originals are lost, and dropping both overrides falls
        // back to the global config, as the picker's heal does.
        let saved = Saved::parse(raw).unwrap_or_else(|| Saved::new(String::new(), Vec::new(), None, None));
        let cols = self.pinned_width().unwrap_or_else(|| self.requested_width());
        let layout = geom::wide_layout(scoped, sb, cols, &saved);
        match tmux::leave_narrow(&self.tmux_session, sb, &saved, layout.as_deref()) {
            Ok(()) => {
                self.narrow.titles.clear();
                self.narrow.tall = false;
                self.narrow.stage = None;
                self.narrow.applied = None;
            }
            Err(e) => self.flash(format!("wide layout failed: {}", tmux_msg(&e)), MsgLevel::Warn),
        }
    }

    /// Where `Enter`, `v` and `s` split in the narrow layout (§13.5): below
    /// the stage, which puts the new pane straight after it in pane order;
    /// below the sidebar while it is alone.
    pub(super) fn narrow_anchor(&self) -> Option<PaneId> {
        let (sb, scoped) = self.own_scope()?;
        let stage = self.narrow.stage.clone().filter(|s| scoped.iter().any(|p| &p.id == s));
        Some(stage.unwrap_or(sb))
    }

    /// Before `pane` closes: when it is the stage, the next content pane down
    /// takes the stage, or the one above when it was the last.
    pub(super) fn narrow_succeed(&mut self, pane: &PaneId) {
        if self.narrow.stage.as_ref() != Some(pane) {
            return;
        }
        let Some((sb, scoped)) = self.own_scope() else {
            return;
        };
        let panes = content(&scoped, &sb);
        let next = panes.iter().position(|p| &p.id == pane).and_then(|i| {
            panes.get(i + 1).or_else(|| i.checked_sub(1).and_then(|j| panes.get(j)))
        });
        self.narrow.stage = next.map(|p| p.id.clone());
    }

    /// `w` in the narrow layout: the tall list on or off (§13.2).
    pub(super) fn act_tall_list(&mut self) {
        self.narrow.tall = !self.narrow.tall;
        self.refresh_panes();
        self.lay_out();
    }

    /// `z` — zoom the stage, which also focuses it; tmux's `prefix z` releases
    /// it (§13.2). The narrow layout only.
    pub(super) fn act_zoom(&mut self) {
        if self.degraded {
            return;
        }
        if !self.narrow.on {
            self.flash("z zooms the stage in the narrow layout", MsgLevel::Info);
            return;
        }
        self.refresh_panes();
        let Some(stage) = self.narrow_anchor().filter(|p| Some(p) != self.sidebar_pane.as_ref()) else {
            self.flash("no pane to zoom", MsgLevel::Info);
            return;
        };
        if let Err(e) = tmux::toggle_zoom(&self.tmux_session, &stage) {
            self.flash(format!("zoom failed: {}", tmux_msg(&e)), MsgLevel::Error);
        }
    }
}

#[cfg(test)]
mod tests;
