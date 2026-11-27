use super::*;
use crate::app::tests::{app, live_app, live_raw, live_session_rows, pane, LIVE_SESSION, LIVE_SOCKET};
use crate::app::unread::pane_on_screen;

fn id(s: &str) -> PaneId {
    PaneId::parse(s).expect("pane id")
}

fn stacked(id: &str, index: u32, top: u16, height: u16, active: bool) -> PaneInfo {
    PaneInfo { top, height, ..pane(id, 1, index, 0, 48, active) }
}

/// A 48x40 window already stacked: sidebar %1 in the list, %2 on stage, %3
/// and %4 collapsed.
fn narrow_app() -> App {
    let mut a = app();
    a.sidebar_pane = Some(id("%1"));
    a.panes = vec![
        stacked("%1", 1, 1, 11, true),
        stacked("%2", 2, 13, 23, false),
        stacked("%3", 3, 37, 1, false),
        stacked("%4", 4, 39, 1, false),
    ];
    a
}

fn stage(a: &mut App) -> Option<PaneId> {
    let (sb, scoped) = a.own_scope().expect("sidebar window");
    a.stage_of(&sb, &scoped)
}

#[test]
fn a_selected_pane_takes_the_stage_and_keeps_it_while_the_list_is_used() {
    let mut a = narrow_app();
    assert_eq!(stage(&mut a), Some(id("%2")), "a fresh process keeps the stage on screen");
    a.panes[0].active = false;
    a.panes[2].active = true;
    assert_eq!(stage(&mut a), Some(id("%3")), "tapping a collapsed pane stages it");
    a.panes[2].active = false;
    a.panes[0].active = true;
    assert_eq!(stage(&mut a), Some(id("%3")), "back in the list, the stage stays");
}

#[test]
fn closing_the_stage_hands_it_to_the_pane_below_else_the_one_above() {
    let mut a = narrow_app();
    a.narrow.stage = Some(id("%3"));
    a.narrow_succeed(&id("%2"));
    assert_eq!(a.narrow.stage, Some(id("%3")), "closing another pane leaves the stage alone");
    a.narrow_succeed(&id("%3"));
    assert_eq!(a.narrow.stage, Some(id("%4")));
    a.narrow_succeed(&id("%4"));
    assert_eq!(a.narrow.stage, Some(id("%3")), "the last pane hands the stage up");
}

#[test]
fn a_collapsed_pane_does_not_count_as_seen() {
    let mut p = pane("%2", 1, 2, 0, 48, false);
    assert!(pane_on_screen(&p));
    p.height = 1;
    assert!(!pane_on_screen(&p));
}

/// Drives the narrow layout against a real tmux server: wide to narrow and
/// back gives the wide layout back byte for byte, and panes opened and closed
/// while narrow stack below the stage.
///
/// Run by name, for the reason `live_even_layout_spreads_panes_on_split_and_kill`
/// gives:
///   cargo test -- --ignored --nocapture live_narrow
#[test]
#[ignore = "mutates a tmux server; run by name (see the doc comment)"]
fn live_narrow_round_trip() {
    tmux::set_socket(Some(LIVE_SOCKET));
    assert_eq!(tmux::socket().as_deref(), Some(LIVE_SOCKET), "throwaway socket only");
    let target = format!("={LIVE_SESSION}:");
    let resize = |x: &str, y: &str| live_raw(&["resize-window", "-t", &target, "-x", x, "-y", y]);
    let mut a = live_app();
    a.narrow.below = 90;
    let sb = a.sidebar_pane.clone().expect("sidebar");
    let window_opt = |name: &str| live_raw(&["show-options", "-w", "-qv", "-t", sb.as_str(), name]);
    let layout = || live_raw(&["display-message", "-p", "-t", sb.as_str(), "#{window_layout}"]);
    let heights = |a: &mut App| {
        a.refresh_panes();
        let mut p = a.panes.clone();
        p.sort_by_key(|i| i.top);
        p.iter().map(|i| i.height).collect::<Vec<_>>()
    };

    resize("200", "50");
    let rows = live_session_rows(&a);
    for row in rows.iter().take(2) {
        a.selected = *row;
        a.act_open(SplitDir::Vertical);
    }
    // A tick's geometry steps: the listing, then the pass.
    a.refresh_panes();
    a.lay_out_for(Pass::Tick);
    let wide = layout();
    println!("wide            : {wide}");

    resize("48", "40");
    a.on_resize();
    println!("narrow          : {}", layout());
    assert!(a.narrow.on);
    assert_eq!(heights(&mut a), [11, 25, 1], "strip, stage, one collapsed pane");
    assert_eq!(window_opt("pane-border-status"), "top");
    let content: Vec<PaneId> = a.panes.iter().map(|p| p.id.clone()).filter(|p| p != &sb).collect();
    for p in &content {
        let title = live_raw(&["show-options", "-p", "-qv", "-t", p.as_str(), tmux::OPT_PANE_TITLE]);
        assert!(!title.is_empty(), "{p} has a border title");
    }
    let stacked = layout();
    a.on_resize();
    assert_eq!(layout(), stacked, "the resize a stack causes writes nothing");

    a.selected = rows[2];
    a.act_open_pick(SplitDir::Vertical);
    assert_eq!(a.mode, Mode::Normal, "no picker while narrow");
    assert_eq!(heights(&mut a), [11, 1, 23, 1], "opened below the stage, and staged");

    a.act_close_pane();
    assert_eq!(heights(&mut a), [11, 1, 25], "the pane below takes the stage");

    resize("200", "50");
    a.on_resize();
    assert!(!a.narrow.on);
    assert_eq!(layout(), wide, "the same panes get the saved layout byte for byte");
    assert_eq!(live_raw(&["show-options", "-w", "-q", "-t", sb.as_str(), "pane-border-status"]), "");
    assert_eq!(window_opt(tmux::OPT_NARROW_SAVED), "");
    for p in &content {
        assert_eq!(live_raw(&["show-options", "-p", "-qv", "-t", p.as_str(), tmux::OPT_PANE_TITLE]), "");
    }

    live_raw(&["kill-session", "-t", &target]);
}
