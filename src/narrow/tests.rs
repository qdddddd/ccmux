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

/// A 48x40 window as tmux squashes a wide one: the sidebar %0 on the left,
/// two content panes stacked beside it.
fn squashed() -> Vec<PaneInfo> {
    vec![
        pane("%0", 0, 0, 28, 40, true),
        PaneInfo { left: 29, ..pane("%1", 1, 0, 19, 20, false) },
        PaneInfo { left: 29, ..pane("%2", 2, 21, 19, 19, false) },
    ]
}

fn cells(layout: &str) -> &str {
    let body = layout.split_once(',').expect("checksum").1;
    assert_eq!(layout[..4], format!("{:04x}", crate::tmux::layout_checksum(body)));
    body
}

#[test]
fn the_threshold_is_the_window_width() {
    assert!(is_narrow(48, 90));
    assert!(!is_narrow(90, 90), "the threshold itself is wide");
    assert!(!is_narrow(48, 0), "0 turns the layout off");
}

#[test]
fn the_column_stacks_every_pane_window_wide_in_list_order() {
    let mut panes = squashed();
    panes.swap(0, 2);
    let col = column(&panes).expect("fits");
    // 40 rows less two separators, shared 13 + 13 + 12.
    assert_eq!(cells(&col), "48x40,0,0[48x13,0,0,0,48x13,0,14,1,48x12,0,28,2]");

    let short = vec![pane("%0", 0, 0, 48, 1, false), pane("%1", 1, 2, 48, 1, false), pane("%2", 2, 4, 48, 0, false)];
    assert_eq!(column(&short), None, "four rows cannot hold three panes and two separators");
}

#[test]
fn only_a_pane_narrower_than_the_window_needs_the_column() {
    assert!(needs_column(&squashed()));
    let stacked = vec![pane("%0", 0, 0, 48, 13, true), pane("%1", 1, 14, 48, 13, false), pane("%2", 2, 28, 48, 12, false)];
    assert!(!needs_column(&stacked));

    // Zoomed: tmux lists the zoomed pane at the window's size and every
    // hidden pane at its cell, so the hidden ones decide.
    let zoomed = |mut p: Vec<PaneInfo>| {
        p.iter_mut().for_each(|p| p.window_zoomed = true);
        p[0] = PaneInfo { left: 0, top: 0, width: 48, height: 40, ..p[0].clone() };
        p
    };
    assert!(needs_column(&zoomed(squashed())), "hidden panes still squashed");
    assert!(!needs_column(&zoomed(stacked)));
}

#[test]
fn a_split_halves_the_tallest_listed_cell_never_the_zoomed_pane() {
    let mut panes = vec![
        PaneInfo { window_zoomed: true, ..pane("%0", 0, 0, 48, 40, true) },
        PaneInfo { window_zoomed: true, ..pane("%1", 1, 14, 48, 13, false) },
        PaneInfo { window_zoomed: true, ..pane("%2", 2, 28, 48, 12, false) },
    ];
    assert_eq!(split_anchor(&panes), Some(id("%1")), "the zoomed sidebar is listed at 40 rows, not its cell");
    panes[1].height = 2;
    panes[2].height = 2;
    assert_eq!(split_anchor(&panes), None, "no listed cell can be halved");
    let alone = vec![pane("%0", 0, 0, 48, 40, true)];
    assert_eq!(split_anchor(&alone), Some(id("%0")), "the sidebar alone splits itself");
}

#[test]
fn going_wide_restores_the_saved_layout_only_for_the_same_panes() {
    let sb = id("%0");
    let wide = "71f5,200x50,0,0{28x50,0,0,0,171x50,29,0,1}";
    let saved = Saved::new(wide.into(), vec!["%1".into(), "%2".into(), "%3".into()]);
    let mut panes = vec![
        pane("%0", 0, 0, 200, 12, false),
        pane("%1", 1, 13, 200, 12, false),
        pane("%2", 2, 26, 200, 12, false),
        pane("%3", 3, 39, 200, 11, false),
    ];
    assert_eq!(wide_layout(&panes, &sb, 28, &saved).as_deref(), Some(wide), "byte for byte");

    panes.pop();
    panes[2].height = 24;
    let row = wide_layout(&panes, &sb, 28, &saved).expect("a row");
    assert_eq!(cells(&row), "200x50,0,0{28x50,0,0,0,85x50,29,0,1,85x50,115,0,2}");
}

#[test]
fn records_of_this_version_and_the_titled_one_are_read_others_are_not() {
    let saved = Saved::new("x".into(), vec!["%1".into()]);
    assert_eq!(Saved::parse(&saved.to_json()), Some(saved.clone()));
    assert!(!saved.titled());
    assert!(!saved.to_json().contains("status"), "border options are never written");

    let v1 = r#"{"v":1,"layout":"x","panes":["%1"],"status":"off","format":null}"#;
    let old = Saved::parse(v1).expect("version 1 is read");
    assert!(old.titled());
    assert_eq!((old.layout.as_str(), old.status.as_deref(), old.format), ("x", Some("off"), None));

    assert_eq!(Saved::parse(&saved.to_json().replace("\"v\":2", "\"v\":3")), None);
    assert!(Saved::unreadable().titled(), "an unreadable record's borders are dropped");
}
