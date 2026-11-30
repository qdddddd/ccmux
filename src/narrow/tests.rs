use super::*;
use crate::tmux::WindowId;

fn pane(id: &str, index: u32, top: u16, width: u16, height: u16, active: bool) -> PaneInfo {
    PaneInfo {
        id: PaneId::parse(id).expect("pane id"),
        index,
        left: 0,
        top,
        width,
        height,
        active,
        window_index: 1,
        window_id: WindowId::parse("@1").expect("window id"),
        window_active: true,
        session_clients: 1,
        window_viewers: Some(1),
        window_zoomed: false,
        detached: false,
        shell: false,
        jump_from: None,
        pi_session: None,
        window_layout: None,
        narrow_saved: None,
        agy_conversation: None,
    }
}

fn id(s: &str) -> PaneId {
    PaneId::parse(s).expect("pane id")
}

/// A 48x40 window as tmux squashes it: the sidebar %0 first, three content
/// panes after it. Only the extent and the pane order matter to `stack`.
fn squashed() -> Vec<PaneInfo> {
    vec![
        pane("%0", 0, 0, 48, 10, false),
        pane("%1", 1, 11, 48, 9, false),
        pane("%2", 2, 21, 48, 9, false),
        pane("%3", 3, 31, 48, 9, false),
    ]
}

fn cells(layout: &str) -> &str {
    let body = layout.split_once(',').expect("checksum").1;
    assert_eq!(layout[..4], format!("{:04x}", crate::tmux::layout_checksum(body)));
    body
}

#[test]
fn the_threshold_needs_room_for_a_strip_and_a_stage() {
    assert!(is_narrow(48, 40, 90));
    assert!(!is_narrow(90, 40, 90), "the threshold itself is wide");
    assert!(!is_narrow(48, 40, 0), "0 turns the layout off");
    assert!(!is_narrow(48, NARROW_MIN_ROWS - 1, 90));
}

#[test]
fn the_strip_is_a_third_clamped_and_gives_way_to_the_stage() {
    assert_eq!(strip_rows(40, 2, false), Some(12), "a third of 40, capped at 12");
    assert_eq!(strip_rows(24, 1, false), Some(8));
    // 30 rows, 9 panes: 17 separators and collapsed rows, 8 for the stage,
    // 5 left over is below the strip's minimum.
    assert_eq!(strip_rows(30, 9, false), None);
    assert_eq!(strip_rows(30, 8, false), Some(7), "the strip shrinks before the stage does");
    assert_eq!(strip_rows(40, 2, true), Some(29), "tall: everything but the stage's minimum");
    assert_eq!(strip_rows(40, 0, false), None, "no content pane, no stack");
}

#[test]
fn the_stack_keeps_pane_order_and_moves_only_the_tall_cell() {
    let panes = squashed();
    let sb = id("%0");
    let s = stack(&panes, &sb, &id("%1"), false).expect("fits");
    assert_eq!(cells(&s.layout), "48x40,0,0[48x12,0,0,0,48x23,0,13,1,48x1,0,37,2,48x1,0,39,3]");

    let s = stack(&panes, &sb, &id("%2"), false).expect("fits");
    assert_eq!(cells(&s.layout), "48x40,0,0[48x12,0,0,0,48x1,0,13,1,48x23,0,15,2,48x1,0,39,3]");
    // What tmux shows with `pane-border-status top`: the strip loses its
    // first row to the border; every other pane's title is its separator.
    assert_eq!(s.expected[0], (sb.clone(), 0, 1, 48, 11));
    assert_eq!(s.expected[2], (id("%2"), 0, 15, 48, 23));
}

#[test]
fn a_window_already_stacked_matches_and_a_squashed_one_does_not() {
    let sb = id("%0");
    let s = stack(&squashed(), &sb, &id("%3"), false).expect("fits");
    assert!(!s.matches(&squashed()));
    let shown: Vec<PaneInfo> = s.expected.iter().enumerate()
        .map(|(i, (p, _, top, w, h))| pane(p.as_str(), i as u32, *top, *w, *h, false))
        .collect();
    assert!(s.matches(&shown));
}

#[test]
fn the_stack_refuses_a_sidebar_that_is_not_first_or_a_window_too_short() {
    let mut panes = squashed();
    panes[0].index = 9;
    assert_eq!(stack(&panes, &id("%0"), &id("%1"), false), None, "cells bind by list position");

    let panes = vec![
        pane("%0", 0, 0, 48, 10, false),
        pane("%1", 1, 11, 48, 2, false),
        pane("%2", 2, 14, 48, 2, false),
    ];
    assert_eq!(stack(&panes, &id("%0"), &id("%1"), false), None, "16 rows, two panes: no room");
}

#[test]
fn the_stage_is_the_kept_pane_then_the_active_one_then_the_tallest() {
    let sb = id("%0");
    let mut panes = squashed();
    panes[3].height = 20;
    assert_eq!(choose_stage(&panes, &sb, None), Some(id("%3")), "the tallest");
    panes[2].active = true;
    assert_eq!(choose_stage(&panes, &sb, None), Some(id("%2")), "the active pane");
    assert_eq!(choose_stage(&panes, &sb, Some(&id("%1"))), Some(id("%1")), "the kept pane");
    assert_eq!(choose_stage(&panes, &sb, Some(&id("%7"))), Some(id("%2")), "a gone pane is ignored");
    panes[0].active = true;
    panes[2].active = false;
    assert_eq!(choose_stage(&panes, &sb, Some(&sb)), Some(id("%3")), "never the sidebar");
}

#[test]
fn going_wide_restores_the_saved_layout_only_for_the_same_panes() {
    let sb = id("%0");
    let wide = "71f5,200x50,0,0{28x50,0,0,0,171x50,29,0,1}";
    let saved = Saved::new(wide.into(), vec!["%1".into(), "%2".into(), "%3".into()], None, None);
    let mut panes: Vec<PaneInfo> = squashed().into_iter().map(|mut p| { p.width = 200; p }).collect();
    panes[3].height = 19; // 200x50
    assert_eq!(wide_layout(&panes, &sb, 28, &saved).as_deref(), Some(wide), "byte for byte");

    panes.pop();
    panes[2].height = 29;
    let row = wide_layout(&panes, &sb, 28, &saved).expect("a row");
    assert_eq!(cells(&row), "200x50,0,0{28x50,0,0,0,85x50,29,0,1,85x50,115,0,2}");
}

#[test]
fn a_record_from_another_version_is_not_read() {
    let saved = Saved::new("x".into(), vec!["%1".into()], Some("off".into()), None);
    assert_eq!(Saved::parse(&saved.to_json()), Some(saved.clone()));
    assert_eq!(Saved::parse(&saved.to_json().replace("\"v\":1", "\"v\":2")), None);
}
