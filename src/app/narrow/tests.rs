use super::*;
use crate::app::tests::{app, live_app, live_raw, live_session_rows, LIVE_SESSION, LIVE_SOCKET};
use std::cell::RefCell;
use std::rc::Rc;

fn id(s: &str) -> PaneId {
    PaneId::parse(s).expect("pane id")
}

/// One fake tmux window, enough of it for the narrow pass: pane cells, the
/// active pane, the zoom, the record and the two border options. Every
/// command the pass sends is logged.
#[derive(Default)]
struct Win {
    cols: u16,
    rows: u16,
    /// `(id, cell left, top, width, height)` in pane-list order.
    cells: Vec<(String, u16, u16, u16, u16)>,
    active: String,
    zoomed: bool,
    record: Option<String>,
    borders: BTreeMap<String, String>,
    titled: Vec<String>,
    log: Vec<String>,
}

impl Win {
    fn new(cols: u16, rows: u16, cells: &[(&str, u16, u16, u16, u16)], active: &str) -> Self {
        let cells = cells.iter().map(|&(p, l, t, w, h)| (p.to_owned(), l, t, w, h)).collect();
        Self { cols, rows, cells, active: active.into(), ..Self::default() }
    }

    /// The listing tmux gives: the zoomed pane at the window's size, every
    /// other pane at its cell.
    fn list(&self) -> String {
        let saved = self.record.clone().unwrap_or_default();
        let lines: Vec<String> = self.cells.iter().enumerate().map(|(i, (p, l, t, w, h))| {
            let act = *p == self.active;
            let (l, t, w, h) = if self.zoomed && act { (0, 0, self.cols, self.rows) } else { (*l, *t, *w, *h) };
            format!("{p}\t{i}\t{l}\t{t}\t{w}\t{h}\t{}\t1\t@1\t1\t1\t1\t{}\t\t\t\twide-layout\t{saved}\t",
                u8::from(act), u8::from(self.zoomed))
        }).collect();
        lines.join("\n")
    }

    /// Leaf cells of a layout string, as `select-layout` would apply them.
    fn apply(&mut self, layout: &str) {
        let body = layout.split_once(',').expect("checksum").1.replace(['[', ']', '{', '}'], ",");
        let parts: Vec<&str> = body.split(',').filter(|s| !s.is_empty()).collect();
        let mut i = 0;
        while i < parts.len() {
            let (w, h) = parts[i].split_once('x').expect("WxH");
            let (x, y) = (parts[i + 1], parts[i + 2]);
            match parts.get(i + 3).filter(|s| !s.contains('x')) {
                Some(n) => {
                    let cell = self.cells.iter_mut().find(|c| c.0 == format!("%{n}")).expect("a listed pane");
                    *cell = (cell.0.clone(), x.parse().unwrap(), y.parse().unwrap(), w.parse().unwrap(), h.parse().unwrap());
                    i += 4;
                }
                None => i += 3,
            }
        }
        self.zoomed = false;
    }

    fn command(&mut self, argv: &[String]) -> Result<String, tmux::TmuxError> {
        let args = if argv.first().is_some_and(|s| s == "-L") { &argv[2..] } else { argv };
        let has = |flag: &str| args.iter().any(|a| a == flag);
        let target = args.windows(2).find(|w| w[0] == "-t").map(|w| w[1].clone()).unwrap_or_default();
        let last = args.last().cloned().unwrap_or_default();
        match args[0].as_str() {
            "list-panes" => return Ok(self.list()),
            "list-windows" => return Ok("@1\t1\t%1\t\t\t\t".into()),
            "show-options" if args.iter().any(|a| a.starts_with("pane-border")) => {
                return Ok(match (self.borders.get(&last), has("-qv")) {
                    (Some(v), true) => v.clone(),
                    (Some(v), false) => format!("{last} {v}"),
                    (None, _) => String::new(),
                });
            }
            "display-message" => return Ok(if self.zoomed { "1" } else { "0" }.into()),
            _ => {}
        }
        self.log.push(args.join(" "));
        match args[0].as_str() {
            "select-layout" => self.apply(&last),
            "resize-pane" if has("-Z") => {
                self.zoomed = !self.zoomed;
                if self.zoomed {
                    self.active = target;
                }
            }
            "resize-pane" => {}
            "select-pane" => {
                self.zoomed &= has("-Z");
                self.active = target;
            }
            "set-option" if has("-p") => self.titled.retain(|p| *p != target),
            "set-option" if args.iter().any(|a| a == tmux::OPT_NARROW_SAVED) => {
                self.record = if has("-u") { None } else { Some(last) };
            }
            "set-option" if has("-u") => {
                self.borders.remove(&last);
            }
            "split-window" => {
                let at = self.cells.iter().position(|c| c.0 == target).expect("split target");
                let (_, l, t, w, h) = self.cells[at].clone();
                let new = format!("%{}", 10 + self.cells.len());
                self.cells[at].4 = (h - 1) / 2 + (h - 1) % 2;
                let top = t + self.cells[at].4 + 1;
                self.cells.insert(at + 1, (new.clone(), l, top, w, h - 1 - self.cells[at].4));
                self.zoomed &= has("-Z");
                return Ok(new);
            }
            _ => return Err(tmux::TmuxError::BadTarget(format!("unscripted: {args:?}"))),
        }
        Ok(String::new())
    }

    /// The commands logged since the last call.
    fn take(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }
}

/// A 48x40 window as tmux squashes a wide one: sidebar %1 on the left, %2 and
/// %3 stacked beside it, the sidebar focused.
fn squashed() -> Win {
    Win::new(48, 40, &[("%1", 0, 0, 28, 40), ("%2", 29, 0, 19, 20), ("%3", 29, 21, 19, 19)], "%1")
}

fn with_window(win: Win, test: impl FnOnce(&mut App, &Rc<RefCell<Win>>)) {
    let mut a = app();
    a.tmux_session = "ccmux-narrow-fixture".into();
    a.sidebar_pane = Some(id("%1"));
    a.own_pane = Some(id("%1"));
    a.narrow.below = 90;
    let server = Rc::new(RefCell::new(win));
    let handler = server.clone();
    tmux::test_commands::with(move |args| handler.borrow_mut().command(args), || {
        a.refresh_panes();
        test(&mut a, &server);
    });
}

#[test]
fn the_way_in_records_the_wide_layout_and_zooms_the_active_pane_over_a_column() {
    with_window(squashed(), |a, win| {
        a.narrow.wide = Some(("wide-layout".into(), vec!["%2".into(), "%3".into()]));
        a.lay_out_for(Pass::Tick);
        assert!(a.narrow.on);
        let w = win.borrow();
        let saved = Saved::parse(w.record.as_deref().expect("recorded")).expect("readable");
        assert_eq!((saved.layout.as_str(), saved.panes.clone()), ("wide-layout", vec!["%2".to_owned(), "%3".to_owned()]));
        assert!(w.cells.iter().all(|c| c.1 == 0 && c.3 == 48), "every pane window-wide: {:?}", w.cells);
        assert!(w.zoomed && w.active == "%1", "the focused list fills the window");
        drop(w);

        win.borrow_mut().take();
        a.refresh_panes();
        a.lay_out_for(Pass::Tick);
        assert_eq!(win.borrow_mut().take(), Vec::<String>::new(), "a window already shown alone is left alone");
    });
}

#[test]
fn enter_moves_the_zoom_and_prefix_e_brings_the_list_back() {
    with_window(squashed(), |a, win| {
        a.lay_out_for(Pass::Tick);
        a.refresh_panes();
        win.borrow_mut().take();

        // Enter on an open session: no frame shows the column in between.
        a.focus_pane(&id("%3")).expect("focus");
        let log = win.borrow_mut().take();
        assert_eq!(log, ["select-pane -Z -t %3"], "{log:?}");
        assert!(win.borrow().zoomed && win.borrow().active == "%3");

        // The README's `prefix e`: a plain select-pane releases the zoom.
        win.borrow_mut().command(&["select-pane".into(), "-t".into(), "%1".into()]).unwrap();
        assert!(!win.borrow().zoomed);
        a.on_focus_gained();
        assert!(win.borrow().zoomed && win.borrow().active == "%1", "the list fills the window again");
    });
}

#[test]
fn a_split_anchor_is_never_the_zoomed_pane_and_a_full_window_is_evened_first() {
    with_window(squashed(), |a, win| {
        a.lay_out_for(Pass::Tick);
        a.refresh_panes();
        assert_eq!(a.narrow_anchor(), Some(id("%2")), "the tallest hidden cell, never the zoomed list");

        // Every hidden cell too short to halve.
        {
            let mut w = win.borrow_mut();
            w.cells = vec![("%1".into(), 0, 0, 48, 34), ("%2".into(), 0, 35, 48, 2), ("%3".into(), 0, 38, 48, 2)];
            w.take();
        }
        a.refresh_panes();
        assert_eq!(a.narrow_anchor(), Some(id("%1")), "after the column, the tallest cell");
        let log = win.borrow_mut().take();
        assert!(log.iter().any(|c| c.starts_with("select-layout")), "{log:?}");
        assert_eq!(win.borrow().cells.iter().map(|c| c.4).collect::<Vec<_>>(), [13, 13, 12]);
    });
}

#[test]
fn the_way_out_restores_the_record_and_drops_an_older_builds_titles() {
    let wide = |record: String| {
        let mut w = Win::new(200, 50, &[("%1", 0, 0, 200, 16), ("%2", 0, 17, 200, 16), ("%3", 0, 34, 200, 16)], "%2");
        w.zoomed = true;
        w.record = Some(record);
        w
    };
    let layout = "8f2c,200x50,0,0{28x50,0,0,1,85x50,29,0,2,85x50,115,0,3}";
    let saved = Saved::new(layout.into(), vec!["%2".into(), "%3".into()]);
    with_window(wide(saved.to_json()), |a, win| {
        a.lay_out_for(Pass::Tick);
        assert!(!a.narrow.on);
        let w = win.borrow();
        assert_eq!(w.log.first().map(String::as_str), Some(format!("select-layout -t %1 {layout}").as_str()));
        assert!(!w.zoomed && w.record.is_none());
        assert!(!w.log.iter().any(|c| c.contains("pane-border")), "this build's record touches no border");
    });

    let v1 = format!(r#"{{"v":1,"layout":"{layout}","panes":["%2","%3"],"status":null,"format":null}}"#);
    let mut old = wide(v1);
    old.borders.insert("pane-border-status".into(), "top".into());
    with_window(old, |a, win| {
        a.lay_out_for(Pass::Tick);
        let w = win.borrow();
        assert!(w.borders.is_empty(), "version 1's borders go back to the global config");
        assert!(w.log.iter().any(|c| c == "set-option -p -u -t %3 @ccmux_title"), "{:?}", w.log);
        assert!(w.record.is_none());
    });
}

#[test]
fn a_wide_window_the_operator_zoomed_is_left_alone() {
    let mut w = Win::new(200, 50, &[("%1", 0, 0, 34, 50), ("%2", 35, 0, 165, 50)], "%2");
    w.zoomed = true;
    with_window(w, |a, win| {
        a.lay_out_for(Pass::Tick);
        assert!(!a.narrow.on);
        assert_eq!(win.borrow_mut().take(), Vec::<String>::new());
    });
}

/// Drives the narrow layout against a real tmux server: wide to narrow and
/// back gives the wide layout back byte for byte, and a pane opened while
/// narrow fills the window.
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
    let active = || live_raw(&["display-message", "-p", "-t", &target, "#{window_zoomed_flag} #{pane_id}"]);
    let layout = || live_raw(&["display-message", "-p", "-t", sb.as_str(), "#{window_layout}"]);
    let widths = |a: &mut App| {
        a.refresh_panes();
        a.panes.iter().map(|p| p.width).collect::<Vec<_>>()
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

    live_raw(&["select-pane", "-t", sb.as_str()]);
    resize("48", "40");
    a.on_resize();
    println!("narrow          : {}", layout());
    assert!(a.narrow.on);
    assert_eq!(active(), format!("1 {sb}"), "the list fills the window");
    assert_eq!(layout().matches("48x").count(), 4, "window and three window-wide cells: {}", layout());

    a.selected = rows[2];
    a.act_enter();
    let opened = active();
    assert!(opened.starts_with("1 ") && !opened.ends_with(sb.as_str()), "the new pane fills the window: {opened}");
    assert_eq!(a.mode, Mode::Normal, "no picker while narrow");

    live_raw(&["select-pane", "-t", sb.as_str()]);
    a.on_focus_change();
    assert_eq!(active(), format!("1 {sb}"), "back to the list");

    a.act_close_pane();
    assert_eq!(active(), format!("1 {sb}"), "a close keeps the list on screen");
    assert!(widths(&mut a).iter().all(|&w| w == 48));

    resize("200", "50");
    a.on_resize();
    assert!(!a.narrow.on);
    assert!(active().starts_with("0 "), "the zoom goes with the narrow layout");
    assert_eq!(layout(), wide, "the same panes get the saved layout byte for byte");
    assert_eq!(live_raw(&["show-options", "-w", "-qv", "-t", sb.as_str(), tmux::OPT_NARROW_SAVED]), "");

    live_raw(&["kill-session", "-t", &target]);
}
