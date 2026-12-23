//! Key-to-tmux fixtures: no tmux process, agent subprocess, credential IO or RPC.
use super::*;
use crate::model::{CodexMeta, CodexStatus, State, Status};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

const ID: &str = "01a0a609-12a6-7000-8000-123456789abc";

fn row() -> Session {
    let mut row = model::parse_sessions(
        r#"[{"id":"display-only","sessionId":"fixture","name":"Codex task","cwd":"/remote/only"}]"#
    ).unwrap().sessions.remove(0);
    row.provider = Provider::Codex;
    row.session_id = ID.into();
    row.codex = Some(CodexMeta { runtime: CodexStatus::Idle, updated_at: 1 });
    row.status = Status::Idle;
    row
}

fn record(row: &Session) -> PaneEntry {
    PaneEntry { provider: row.provider, session_id: row.session_id.clone(),
        short_id: row.id.clone().unwrap_or_default(), name: row.name.clone(), opened_at: 1 }
}

fn pid(id: &str) -> PaneId { PaneId::parse(id).unwrap() }
fn wid(id: u32) -> WindowId { WindowId::parse(&format!("@{id}")).unwrap() }
fn key(a: &mut App, code: KeyCode) -> Action { a.on_key(KeyEvent::new(code, KeyModifiers::NONE)) }
fn press(a: &mut App, code: char) -> Action { key(a, KeyCode::Char(code)) }

struct Pane { id: String, window: u32, index: u32, latch: String, pick: String, jump: String, pi_session: String, agy: String }

struct Server {
    session: String,
    panes: Vec<Pane>,
    tabs: BTreeMap<u32, TabInfo>,
    /// Window-LEVEL values of the options the picker reads and writes; an
    /// absent key is a window with no override, which inherits `GLOBAL`.
    wopts: BTreeMap<u32, BTreeMap<String, String>>,
    calls: Vec<Vec<String>>,
    next: u32,
    /// `#{window_zoomed_flag}` for every window.
    zoomed: bool,
}

/// The operator's global `pane-border-status`: tmux's default, which is what
/// their config leaves it at.
const GLOBAL_STATUS: &str = "off";

impl Server {
    fn new(session: &str) -> Self {
        Self {
            session: session.into(),
            panes: vec![Pane { id: "%1".into(), window: 1, index: 1, latch: String::new(), pick: String::new(), jump: String::new(), pi_session: String::new(), agy: String::new() }],
            tabs: BTreeMap::from([(1, TabInfo { window: wid(1), index: 1, sidebar: Some(pid("%1")),
                map: PaneMap::new(), hidden: HiddenLog::new(), unread: Default::default() })]), wopts: BTreeMap::new(), calls: vec![], next: 10, zoomed: false,
        }
    }

    fn add_pane(&mut self, window: u32) -> String {
        let id = format!("%{}", self.next);
        self.next += 1;
        let index = self.panes.iter().filter(|p| p.window == window).count() as u32 + 1;
        self.panes.push(Pane { id: id.clone(), window, index, latch: String::new(), pick: String::new(), jump: String::new(), pi_session: String::new(), agy: String::new() });
        id
    }

    fn command(&mut self, argv: &[String]) -> Result<String, TmuxError> {
        let args = if argv.first().is_some_and(|s| s == "-L") { &argv[2..] } else { argv };
        self.calls.push(args.to_vec());
        let target = || args.windows(2).find(|w| w[0] == "-t").map(|w| w[1].as_str()).unwrap();
        let window_of = |s: &Self, pane: &str| s.panes.iter().find(|p| p.id == pane).map(|p| p.window);
        match args[0].as_str() {
            "show-options" if args.last().unwrap() == tmux::OPT_PANE_JUMP_FROM => {
                let id = target();
                Ok(self.panes.iter().find(|p| p.id == id).map(|p| p.jump.clone()).unwrap_or_default())
            }
            "show-options" => {
                let window = window_of(self, target()).ok_or_else(|| tmux_err(args, "no such window"))?;
                let name = args.last().unwrap();
                let set = self.wopts.get(&window).and_then(|w| w.get(name)).cloned();
                if args.contains(&"-wA".to_string()) {
                    assert_eq!(name, "pane-border-status", "only the status is read effective");
                    return Ok(set.unwrap_or_else(|| GLOBAL_STATUS.into()));
                }
                Ok(match (set, args.contains(&"-qv".to_string())) {
                    (Some(v), true) => v,
                    (Some(v), false) => format!("{name} {v}"),
                    (None, _) => String::new(),
                })
            }
            "set-option" if args.contains(&"-p".to_string()) => {
                let id = target().to_owned();
                let pane = self.panes.iter_mut().find(|p| p.id == id).ok_or_else(|| tmux_err(args, "no such pane"))?;
                if args.contains(&"-u".to_string()) && args.last().unwrap() == tmux::OPT_PANE_JUMP_FROM {
                    pane.jump.clear();
                } else if args.contains(&"-u".to_string()) {
                    assert_eq!(args.last().unwrap(), tmux::OPT_PANE_PICK);
                    pane.pick.clear();
                } else if args[args.len() - 2] == tmux::OPT_PANE_JUMP_FROM {
                    pane.jump = args.last().unwrap().clone();
                } else {
                    assert_eq!(&args[args.len() - 2], tmux::OPT_PANE_PICK);
                    pane.pick = args.last().unwrap().clone();
                }
                Ok(String::new())
            }
            "set-option" if args.contains(&"-u".to_string()) => {
                let window = window_of(self, target()).ok_or_else(|| tmux_err(args, "no such window"))?;
                let key = args.last().unwrap();
                assert!(matches!(key.as_str(), "pane-border-status" | "pane-border-format" | tmux::OPT_PICK_SAVED),
                    "unexpected unset {key}");
                self.wopts.entry(window).or_default().remove(key);
                Ok(String::new())
            }
            "set-option" if matches!(args[args.len() - 2].as_str(),
                "pane-border-status" | "pane-border-format" | tmux::OPT_PICK_SAVED) =>
            {
                assert!(args.contains(&"-w".to_string()), "border options are window options");
                let window = window_of(self, target()).ok_or_else(|| tmux_err(args, "no such window"))?;
                self.wopts.entry(window).or_default().insert(args[args.len() - 2].clone(), args.last().unwrap().clone());
                Ok(String::new())
            }
            "list-panes" => {
                assert_eq!(target(), format!("={}:", self.session));
                Ok(self.panes.iter().map(|p| format!(
                    "{}\t{}\t{}\t0\t{}\t40\t0\t{}\t@{}\t1\t1\t1\t{}\t{}\t{}\t{}\t\t\t{}",
                    p.id, p.index, if p.index == 1 { 0 } else { 35 }, if p.index == 1 { 34 } else { 60 },
                    self.tabs[&p.window].index, p.window, u8::from(self.zoomed), p.latch, p.jump, p.pi_session, p.agy)).collect::<Vec<_>>().join("\n"))
            }
            "list-windows" => {
                assert_eq!(target(), format!("={}:", self.session));
                Ok(self.tabs.values().map(|t| format!("{}\t{}\t{}\t34\t{}\t{}\t{}",
                    t.window, t.index, t.sidebar.as_ref().map(PaneId::as_str).unwrap_or(""),
                    serde_json::to_string(&t.map).unwrap(), serde_json::to_string(&t.hidden).unwrap(),
                    serde_json::to_string(&t.unread).unwrap(),
                )).collect::<Vec<_>>().join("\n"))
            }
            "split-window" => {
                let window = self.panes.iter().find(|p| p.id == target()).unwrap().window;
                if args.iter().any(|a| a == "-b") {
                    assert!(!self.tabs[&window].map.panes.is_empty(), "seed must exist before sidebar starts");
                }
                Ok(self.add_pane(window))
            }
            "new-window" => {
                let prefix = format!("={}:", self.session);
                let suffix = target().strip_prefix(&prefix).unwrap_or_else(|| {
                    panic!("unexpected new-window target {}", target())
                });
                let after = if suffix.is_empty() {
                    self.tabs.values().map(|t| t.index).max().unwrap()
                } else {
                    suffix.parse::<u32>().unwrap()
                };
                let index = if args.contains(&"-a".to_string()) {
                    let insert_at = after + 1;
                    let mut shift = insert_at;
                    while self.tabs.values().any(|t| t.index == shift) {
                        shift += 1;
                    }
                    for tab in self.tabs.values_mut() {
                        if tab.index >= insert_at && tab.index < shift {
                            tab.index += 1;
                        }
                    }
                    insert_at
                } else {
                    self.tabs.values().map(|t| t.index).max().unwrap() + 1
                };
                let window = self.tabs.keys().max().copied().unwrap() + 1;
                self.tabs.insert(window, TabInfo { window: wid(window), index, sidebar: None,
                    map: PaneMap::new(), hidden: HiddenLog::new(), unread: Default::default() });
                let pane = self.add_pane(window);
                Ok(format!("@{window}\t{index}\t{pane}"))
            }
            "set-option" => {
                let window = self.panes.iter().find(|p| p.id == target()).unwrap().window;
                let key = &args[args.len()-2];
                let value = args.last().unwrap();
                let tab = self.tabs.get_mut(&window).unwrap();
                match key.as_str() {
                    tmux::OPT_TAB_MAP => tab.map = serde_json::from_str(value).unwrap(),
                    tmux::OPT_TAB_SIDEBAR => tab.sidebar = Some(pid(value)),
                    tmux::OPT_TAB_HIDDEN => tab.hidden = serde_json::from_str(value).unwrap(),
                    tmux::OPT_TAB_UNREAD => tab.unread = serde_json::from_str(value).unwrap(),
                    _ => panic!("unexpected option {key}"),
                }
                Ok(String::new())
            }
            "kill-pane" => {
                let id = target().to_owned();
                self.panes.retain(|p| p.id != id);
                Ok(String::new())
            }
            "select-window" | "select-pane" | "select-layout" | "resize-pane" | "respawn-pane" => {
                assert!(self.panes.iter().any(|p| p.id == target()), "target must be live in the fixture");
                Ok(String::new())
            }
            _ => panic!("unscripted tmux command: {args:?}"),
        }
    }

    fn calls(&self, verb: &str) -> Vec<&Vec<String>> {
        self.calls.iter().filter(|args| args[0] == verb).collect()
    }

    /// `(pane, label)` for every pane wearing one.
    fn labels(&self) -> Vec<(String, String)> {
        self.panes.iter().filter(|p| !p.pick.is_empty()).map(|p| (p.id.clone(), p.pick.clone())).collect()
    }

    /// Window 1's option overrides, as the operator would see `show -w`.
    fn window_opts(&self) -> BTreeMap<String, String> {
        self.wopts.get(&1).cloned().unwrap_or_default()
    }
}

fn tmux_err(args: &[String], msg: &str) -> TmuxError {
    TmuxError::Cmd { args: args.to_vec(), code: 1, stderr: msg.into() }
}

fn with_sidebar(test: impl FnOnce(&mut App, &Rc<RefCell<Server>>)) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let mut a = super::tests::app();
    a.tmux_session = format!("ccmux-pane-fixture-{}", NEXT.fetch_add(1, Ordering::Relaxed));
    a.own_pane = Some(pid("%1"));
    a.kill_pane = tmux::kill_pane;
    a.codex.settings = crate::settings::CodexSettings {
        url: "ws://127.0.0.1:8965".into(), token_file: "/missing/fixture/token file".into(),
        bin: "/fixture/codex bin".into(), show_imports: false,
    };
    a.codex.prepare = |_| panic!("pane key must not prepare or call RPC");
    a.sidebar_cmd = a.codex.settings.command(Path::new("/fixture/ccmux"),
        ["sidebar", "--socket", "ccmux-smoke", "--session", &a.tmux_session].map(Into::into));
    a.sessions = vec![row()];
    a.rebuild_rows();
    let server = Rc::new(RefCell::new(Server::new(&a.tmux_session)));
    let handler = server.clone();
    tmux::test_commands::with(move |args| handler.borrow_mut().command(args), || {
        a.refresh_panes();
        server.borrow_mut().calls.clear();
        test(&mut a, &server);
    });
}

#[test]
fn a_in_pi_section_opens_and_maps_a_fresh_pane_in_the_chosen_directory() {
    for header in [false, true] {
        with_sidebar(|a, server| {
            let mut pi = row();
            pi.provider = Provider::Pi;
            pi.codex = None;
            pi.session_id = "/fixture/sessions/existing.jsonl".into();
            a.pi.catalog = Some(crate::pi::Catalog::new("/fixture/sessions".into(), true));
            a.sessions = vec![pi.clone()];
            a.rebuild_rows();
            if header {
                a.selected = 0;
            }

            press(a, 'a');
            let current = std::env::current_dir().unwrap();
            let cwd = current.canonicalize().unwrap();
            let cwd = cwd.to_str().unwrap();
            let prompt = a.prompt.as_mut().unwrap();
            assert_eq!(prompt.kind, PromptKind::NewPi);
            assert_eq!(prompt.focus, 0);
            assert_eq!(prompt.fields, [if header { current.to_str().unwrap() } else { &pi.cwd }]);
            prompt.fields[0] = cwd.into();
            key(a, KeyCode::Enter);

            assert_eq!(a.mode, Mode::Normal);
            let server = server.borrow();
            let entry = server.tabs[&1].map.get(&pid("%10")).unwrap();
            assert_eq!(entry.provider, Provider::Pi);
            assert_ne!(entry.session_id, pi.session_id);
            let project = cwd.trim_start_matches('/').replace(['/', '\\', ':'], "-");
            assert!(entry.session_id.starts_with(&format!("/fixture/sessions/--{project}--/")));
            let split = server.calls("split-window");
            assert_eq!(split.len(), 1);
            let command = split[0].last().unwrap();
            assert!(command.contains(&format!("cd {}", tmux::sh_quote(cwd))));
            assert!(command.contains(&format!("session={}", tmux::sh_quote(&entry.session_id))));
            assert_eq!(server.calls("select-pane")[0].last().unwrap(), "%10");
        });
    }
}

#[test]
fn a_in_agy_section_maps_a_placeholder_until_the_pane_reports_its_conversation() {
    with_sidebar(|a, server| {
        let mut agy = row();
        agy.provider = Provider::Agy;
        agy.codex = None;
        agy.session_id = "a1a1a1a1-0000-4000-8000-000000000001".into();
        a.agy.catalog = Some(crate::agy::Catalog::new("/fixture/agy".into()));
        a.sessions = vec![agy.clone()];
        a.rebuild_rows();

        press(a, 'a');
        let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
        let cwd = cwd.to_str().unwrap();
        let prompt = a.prompt.as_mut().unwrap();
        assert_eq!((prompt.kind, prompt.focus), (PromptKind::NewAgy, 0));
        prompt.fields[0] = cwd.into();
        key(a, KeyCode::Enter);

        assert_eq!(a.mode, Mode::Normal);
        let placeholder = {
            let server = server.borrow();
            let entry = server.tabs[&1].map.get(&pid("%10")).unwrap().clone();
            assert_eq!(entry.provider, Provider::Agy);
            assert!(crate::agy::valid_conversation_id(&entry.session_id));
            assert_ne!(entry.session_id, agy.session_id);
            let split = server.calls("split-window");
            let command = split[0].last().unwrap();
            assert!(command.contains(&format!("cd {}", tmux::sh_quote(cwd))));
            // Until a report arrives, the pane starts a new conversation.
            let fresh = format!("if [ \"$conv\" != {} ]", tmux::sh_quote(&entry.session_id));
            assert!(command.contains(&fresh));
            entry.session_id
        };

        let reported = "c3c3c3c3-0000-4000-8000-000000000003";
        server.borrow_mut().panes.iter_mut().find(|p| p.id == "%10").unwrap().agy = reported.into();
        a.refresh_panes();
        assert!(a.is_open(Provider::Agy, reported));
        assert!(!a.is_open(Provider::Agy, &placeholder));
        assert!(a.map_dirty);
        a.save_map_now();
        assert_eq!(server.borrow().tabs[&1].map.get(&pid("%10")).unwrap().session_id, reported);
    });
}

fn map_pane(a: &mut App, server: &Rc<RefCell<Server>>, window: u32, row: &Session, latch: &str) -> String {
    let mut s = server.borrow_mut();
    s.tabs.entry(window).or_insert_with(|| TabInfo { window: wid(window), index: window, sidebar: None,
        map: PaneMap::new(), hidden: HiddenLog::new(), unread: Default::default() });
    let pane = s.add_pane(window);
    s.panes.last_mut().unwrap().latch = latch.into();
    s.tabs.get_mut(&window).unwrap().map.insert(&pid(&pane), record(row));
    if window == 1 { a.map.insert(&pid(&pane), record(row)); }
    drop(s);
    a.refresh_panes();
    server.borrow_mut().calls.clear();
    pane
}

#[test]
fn unnamed_pi_session_switch_relinks_only_the_reporting_pane() {
    with_sidebar(|a, server| {
        let mut old = row();
        old.provider = Provider::Pi;
        old.codex = None;
        old.session_id = "/fixture/original.jsonl".into();
        old.name = "First prompt in the old session".into();
        let mut new = old.clone();
        new.session_id = "/fixture/new session.jsonl".into();
        new.name = "First prompt in the new session".into();
        a.sessions = vec![old.clone()];
        a.rebuild_rows();
        let local = map_pane(a, server, 1, &old, "");
        let remote = map_pane(a, server, 2, &old, "");
        for p in &mut server.borrow_mut().panes {
            if p.id == local { p.pi_session.clone_from(&new.session_id); }
        }
        a.refresh_panes();
        assert!(a.is_open(Provider::Pi, &new.session_id));
        assert_eq!(a.pane_of(Provider::Pi, &old.session_id), Some(pid(&remote)));
        assert!(a.map_dirty);
        a.save_map_now();
        assert_eq!(server.borrow().tabs[&1].map.get(&pid(&local)).unwrap().session_id, new.session_id);

        a.sessions = vec![new.clone()];
        a.rebuild_rows();
        key(a, KeyCode::Enter);
        let server = server.borrow();
        assert!(server.calls("split-window").is_empty());
        assert_eq!(server.calls("select-pane").last().unwrap().last().unwrap(), &local);
    });
}

#[test]
fn enter_opens_and_then_jumps_while_v_and_s_split_or_pick() {
    with_sidebar(|a, server| {
        assert_eq!(key(a, KeyCode::Enter), Action::Redraw);
        {
            let s = server.borrow();
            let split = s.calls("split-window");
            assert_eq!(split.len(), 1);
            assert_eq!(split[0][1], "-h");
            assert!(split[0].iter().any(|s| s == "-d"));
            assert!(s.calls("select-pane").is_empty(), "opening retains sidebar focus");
            let cmd = split[0].last().unwrap();
            assert!(cmd.contains(&format!("resume {ID}; rc=$?")));
            assert!(!cmd.contains("display-only") && !cmd.contains("claude attach"));
        }
        let pane = a.pane_of(Provider::Codex, ID).unwrap();
        let entry = a.map.get(&pane).unwrap();
        assert_eq!((entry.provider, entry.session_id.as_str(), entry.name.as_str()),
            (Provider::Codex, ID, "Codex task"));
        assert_eq!(serde_json::to_value(&a.map).unwrap()["v"], 2);
        server.borrow_mut().calls.clear();
        key(a, KeyCode::Enter);
        assert!(server.borrow().calls("split-window").is_empty());
        assert_eq!(server.borrow().calls("select-pane")[0].last().unwrap(), pane.as_str());
        // One pane beside the sidebar: `v` splits it with no picker, exactly
        // as `act_open` would.
        server.borrow_mut().calls.clear();
        press(a, 'v');
        assert_eq!(a.mode, Mode::Normal);
        assert_eq!(server.borrow().calls("split-window").len(), 1);
        assert_eq!(server.borrow().calls("split-window")[0][1], "-h");
        assert!(server.borrow().labels().is_empty());
        // Two: `s` picks, and the label it is answered with is the pane split.
        server.borrow_mut().calls.clear();
        press(a, 's');
        assert_eq!(a.mode, Mode::PickPane);
        assert!(server.borrow().calls("split-window").is_empty());
        press(a, 'b');
        let s = server.borrow();
        assert_eq!(s.calls("split-window").len(), 1);
        assert_eq!(s.calls("split-window")[0][1], "-v");
        assert_eq!(s.calls("split-window")[0][3], "%11");
        assert_eq!(a.map.panes.len(), 3);
    });
}

/// Puts `n` more panes beside the fixture's sidebar, unmapped — the
/// operator's own panes, which the picker offers like any other.
fn add_panes(a: &mut App, server: &Rc<RefCell<Server>>, n: usize) -> Vec<String> {
    let ids = (0..n).map(|_| server.borrow_mut().add_pane(1)).collect();
    a.refresh_panes();
    server.borrow_mut().calls.clear();
    ids
}

fn position(server: &Rc<RefCell<Server>>, test: impl Fn(&Vec<String>) -> bool) -> usize {
    server.borrow().calls.iter().position(test).expect("call issued")
}

/// §8.4, the whole round trip: labels dealt in `#{pane_index}` order, the
/// window's originals recorded BEFORE the first border write, a lowercase
/// label answered, the labels and border options gone BEFORE the split, and
/// the split aimed at the labelled pane.
#[test]
fn a_label_splits_its_pane_after_the_labels_come_down() {
    with_sidebar(|a, server| {
        let ids = add_panes(a, server, 3);
        assert_eq!(press(a, 'v'), Action::Redraw);
        assert_eq!(a.mode, Mode::PickPane);
        assert!(a.message.is_none(), "the hint owns the footer");
        let want: Vec<(String, String)> =
            ids.iter().zip(["A", "B", "C"]).map(|(id, l)| (id.clone(), l.to_string())).collect();
        assert_eq!(server.borrow().labels(), want);
        let opts = server.borrow().window_opts();
        assert_eq!(opts["pane-border-status"], "top");
        assert!(opts["pane-border-format"].contains("@ccmux_pick"));
        let saved: serde_json::Value = serde_json::from_str(&opts[tmux::OPT_PICK_SAVED]).unwrap();
        assert_eq!(saved, serde_json::json!({"v": 1, "status_touched": true, "status": null, "format": null}));
        let save = position(server, |c| c[0] == "set-option" && c.contains(&tmux::OPT_PICK_SAVED.to_string()));
        let border = position(server, |c| c[0] == "set-option" && c.contains(&"pane-border-status".to_string()));
        assert!(save < border, "the originals are recorded before anything changes");
        assert!(server.borrow().calls("split-window").is_empty());

        server.borrow_mut().calls.clear();
        assert_eq!(press(a, 'c'), Action::Redraw);
        assert_eq!(a.mode, Mode::Normal);
        assert!(a.pick.is_none());
        let s = server.borrow();
        assert!(s.labels().is_empty());
        assert!(s.window_opts().is_empty(), "no override left behind: {:?}", s.window_opts());
        let split = s.calls("split-window");
        assert_eq!(split.len(), 1);
        assert_eq!((split[0][1].as_str(), split[0][3].as_str()), ("-h", ids[2].as_str()));
        drop(s);
        let unset = position(server, |c| c[0] == "set-option" && c.contains(&"-u".to_string()));
        let split = position(server, |c| c[0] == "split-window");
        assert!(unset < split, "labels come down before the split");
        assert!(a.message.as_ref().unwrap().0.starts_with("opened Codex task in pane"));
        assert!(a.map.panes.contains_key(&format!("%{}", server.borrow().next - 1)));
    });
}

#[test]
fn esc_and_any_other_key_cancel_and_clear_the_labels() {
    for code in [KeyCode::Esc, KeyCode::Char('z'), KeyCode::Char('j'), KeyCode::Char('v'), KeyCode::Enter] {
        with_sidebar(|a, server| {
            add_panes(a, server, 2);
            press(a, 's');
            assert_eq!(a.mode, Mode::PickPane);
            assert_eq!(key(a, code), Action::Redraw);
            assert_eq!(a.mode, Mode::Normal, "{code:?}");
            assert!(a.pick.is_none());
            assert_eq!(a.message.as_ref().unwrap().0, "pick cancelled");
            let s = server.borrow();
            assert!(s.labels().is_empty() && s.window_opts().is_empty(), "{code:?}");
            assert!(s.calls("split-window").is_empty(), "{code:?} opened something");
        });
    }
}

/// The operator's own window-level border settings come back EXACTLY: a
/// window already drawing a bottom border keeps its status untouched, and a
/// window-level format is re-set, not unset.
#[test]
fn window_level_border_options_are_restored_exactly() {
    with_sidebar(|a, server| {
        add_panes(a, server, 2);
        let mine = BTreeMap::from([
            ("pane-border-status".to_string(), "bottom".to_string()),
            ("pane-border-format".to_string(), "#{pane_title}".to_string()),
        ]);
        server.borrow_mut().wopts.insert(1, mine.clone());
        press(a, 'v');
        let s = server.borrow();
        assert_eq!(s.window_opts()["pane-border-status"], "bottom", "an existing border line is reused");
        assert!(!s.calls.iter().any(|c| c[0] == "set-option" && c.contains(&"pane-border-status".to_string())));
        drop(s);
        key(a, KeyCode::Esc);
        assert_eq!(server.borrow().window_opts(), mine);
    });
}

#[test]
fn a_refused_open_never_shows_a_picker() {
    with_sidebar(|a, server| {
        add_panes(a, server, 2);
        a.codex.settings.url.clear();
        for c in ['v', 's'] {
            press(a, c);
            assert_eq!(a.mode, Mode::Normal);
            assert_eq!(a.message.as_ref().unwrap().0, "codex not configured — open unavailable");
        }
        assert!(server.borrow().calls.is_empty());
    });
    with_sidebar(|a, server| {
        add_panes(a, server, 2);
        a.degraded = true;
        press(a, 'v');
        assert_eq!(a.mode, Mode::Normal);
        assert!(server.borrow().calls.is_empty());
    });
}

/// A zoomed window draws no pane borders, so `v`/`s` split as `Enter`
/// does rather than wait on labels nobody can see.
#[test]
fn a_zoomed_window_splits_without_a_picker() {
    with_sidebar(|a, server| {
        add_panes(a, server, 2);
        server.borrow_mut().zoomed = true;
        press(a, 'v');
        assert_eq!(a.mode, Mode::Normal);
        let s = server.borrow();
        assert_eq!(s.calls("split-window").len(), 1);
        assert!(s.labels().is_empty() && s.window_opts().is_empty());
    });
}

/// `tick`'s step 3a: a labelled pane closing, or an unlabelled one opening,
/// cancels the pick; an unchanged pane set does not.
#[test]
fn the_tick_cancels_a_pick_whose_panes_changed() {
    for change in ["close", "open"] {
        with_sidebar(|a, server| {
            let ids = add_panes(a, server, 2);
            press(a, 'v');
            a.refresh_panes();
            a.tick_pick();
            assert_eq!(a.mode, Mode::PickPane, "nothing changed");
            match change {
                "close" => server.borrow_mut().panes.retain(|p| p.id != ids[0]),
                _ => { server.borrow_mut().add_pane(1); }
            }
            a.refresh_panes();
            a.tick_pick();
            assert_eq!(a.mode, Mode::Normal, "{change}");
            assert_eq!(a.message.as_ref().unwrap().0, "panes changed — pick cancelled");
            let s = server.borrow();
            assert!(s.labels().is_empty() && s.window_opts().is_empty(), "{change}");
        });
    }
}

#[test]
fn shutdown_takes_the_labels_down() {
    with_sidebar(|a, server| {
        add_panes(a, server, 2);
        press(a, 'v');
        // `Ctrl-c` quits from any mode without passing `key_pick`.
        assert_eq!(a.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)), Action::Quit);
        assert!(!server.borrow().labels().is_empty());
        a.shutdown();
        assert!(a.pick.is_none());
        let s = server.borrow();
        assert!(s.labels().is_empty() && s.window_opts().is_empty());
    });
}

/// The clear goes by the pick's WINDOW and label list, never by the pane the
/// labels were shown through: the sidebar moving to another window, the
/// anchor dying, and a labelled pane moving out each still leave the labelled
/// window, and every labelled pane, exactly as before.
#[test]
fn a_cancelled_pick_restores_its_own_window_whatever_moved() {
    for change in ["sidebar moved", "anchor died", "label moved"] {
        with_sidebar(|a, server| {
            let ids = add_panes(a, server, 3);
            press(a, 'v');
            assert_eq!(a.mode, Mode::PickPane);
            {
                let mut s = server.borrow_mut();
                s.tabs.entry(2).or_insert_with(|| TabInfo { window: wid(2), index: 2, sidebar: None,
                    map: PaneMap::new(), hidden: HiddenLog::new(), unread: Default::default() });
                let moved = match change {
                    "sidebar moved" => "%1",
                    "label moved" => ids[1].as_str(),
                    _ => "",
                };
                if change == "anchor died" {
                    s.panes.retain(|p| p.id != "%1");
                } else {
                    s.panes.iter_mut().find(|p| p.id == moved).unwrap().window = 2;
                }
            }
            a.refresh_panes();
            a.tick_pick();
            assert_eq!(a.mode, Mode::Normal, "{change}");
            let s = server.borrow();
            assert!(s.labels().is_empty(), "{change}: {:?}", s.labels());
            assert!(s.window_opts().is_empty(), "{change}: {:?}", s.window_opts());
            assert!(s.wopts.get(&2).is_none_or(|w| w.is_empty()), "{change}: window 2 untouched");
        });
    }
}

/// The Codex refusal checks the PICKED session, not the row the cursor is on
/// when the label lands, and a picked session a tick hid from the rows is not
/// opened.
#[test]
fn a_pick_guards_its_own_session_not_the_cursor_row() {
    let mut claude = row();
    claude.provider = Provider::Claude;
    claude.session_id = "claude-fixture".into();
    claude.id = Some("abcd1234".into());
    claude.codex = None;
    // Codex picked, cursor moved to a Claude row, Codex now refused.
    with_sidebar(|a, server| {
        a.sessions.push(claude.clone());
        a.rebuild_rows();
        add_panes(a, server, 2);
        a.selected = (0..a.rows.len()).find(|&i| a.key_at(i).as_deref() == Some(ID)).unwrap();
        press(a, 'v');
        assert_eq!(a.pick.as_ref().unwrap().provider, Provider::Codex);
        a.selected = (0..a.rows.len()).find(|&i| a.key_at(i).as_deref() == Some("claude-fixture")).unwrap();
        a.codex.open_rejected = true;
        press(a, 'a');
        assert_eq!(a.message.as_ref().unwrap().0, "codex localhost resolved outside loopback — open unavailable");
        assert!(server.borrow().calls("split-window").is_empty());
    });
    // Claude picked, cursor moved to a Codex row whose config is unusable.
    with_sidebar(|a, server| {
        a.sessions.push(claude.clone());
        a.rebuild_rows();
        add_panes(a, server, 2);
        a.selected = (0..a.rows.len()).find(|&i| a.key_at(i).as_deref() == Some("claude-fixture")).unwrap();
        press(a, 'v');
        assert_eq!(a.pick.as_ref().unwrap().provider, Provider::Claude);
        a.selected = (0..a.rows.len()).find(|&i| a.key_at(i).as_deref() == Some(ID)).unwrap();
        a.codex.settings.url.clear();
        press(a, 'a');
        assert_eq!(server.borrow().calls("split-window").len(), 1, "{:?}", a.message);
    });
    // Picked session still in `sessions` but gone from the visible rows.
    with_sidebar(|a, server| {
        add_panes(a, server, 2);
        press(a, 'v');
        a.filter = "no such session".into();
        a.rebuild_rows();
        press(a, 'a');
        assert_eq!(a.message.as_ref().unwrap().0, "session left the list — nothing opened");
        assert!(server.borrow().calls("split-window").is_empty());
    });
}

/// A sidebar that died mid-pick left labels and its saved record behind; the
/// window's own next sidebar heals it once, and a second sidebar adopting the
/// real one does not.
#[test]
fn startup_heals_a_window_a_dead_sidebar_left_labelled() {
    with_sidebar(|a, server| {
        let ids = add_panes(a, server, 2);
        press(a, 'v');
        a.pick = None; // the process "died": nothing in memory, all of it in tmux
        a.mode = Mode::Normal;
        assert_eq!(server.borrow().labels().len(), 2);

        a.own_pane = Some(pid(&ids[0])); // a hand-launched second sidebar
        a.pick_healed = false;
        a.heal_pick_once();
        assert!(a.pick_healed);
        assert_eq!(server.borrow().labels().len(), 2, "not this process's window to heal");

        a.own_pane = Some(pid("%1"));
        a.pick_healed = false;
        a.heal_pick_once();
        let s = server.borrow();
        assert!(s.labels().is_empty());
        assert!(s.window_opts().is_empty(), "{:?}", s.window_opts());
    });
}

#[test]
fn more_panes_than_labels_is_refused() {
    with_sidebar(|a, server| {
        add_panes(a, server, PICK_CHARS.len() + 1);
        press(a, 'v');
        assert_eq!(a.mode, Mode::Normal);
        assert_eq!(a.message.as_ref().unwrap().0, "37 panes — too many to label");
        assert!(server.borrow().calls.iter().all(|c| c[0] == "list-panes" || c[0] == "list-windows"));
    });
}

/// The scope is `split_anchor`'s: the sidebar's window only, sidebar excluded,
/// in `#{pane_index}` order whatever order tmux listed them in.
#[test]
fn pick_scope_is_the_sidebars_window_in_pane_index_order() {
    with_sidebar(|a, server| {
        let ids = add_panes(a, server, 2);
        map_pane(a, server, 2, &row(), ""); // another tab's pane is never a candidate
        server.borrow_mut().panes.reverse();
        a.refresh_panes();
        let (anchor, window, candidates) = a.pick_scope().unwrap();
        assert_eq!((anchor, window), (pid("%1"), wid(1)));
        assert_eq!(candidates, ids.iter().map(|i| pid(i)).collect::<Vec<_>>());
    });
}

#[test]
fn every_codex_runtime_can_attach_without_a_display_id_or_successful_poll() {
    for (runtime, status, state) in [
        (CodexStatus::NotLoaded, Status::Idle, Some(State::Unloaded)),
        (CodexStatus::SystemError, Status::Unknown("systemError".into()), None),
        (CodexStatus::Unknown("future".into()), Status::Unknown("future".into()), None),
        (CodexStatus::Active { flags: vec![] }, Status::Busy, Some(State::Working)),
        (CodexStatus::Active { flags: vec!["waitingOnApproval".into()] }, Status::Waiting, Some(State::Blocked)),
    ] {
        with_sidebar(|a, server| {
            let r = &mut a.sessions[0];
            r.id = None;
            r.status = status;
            r.state = state;
            r.codex.as_mut().unwrap().runtime = runtime;
            a.rebuild_rows();
            press(a, 'v');
            assert_eq!(server.borrow().calls("split-window").len(), 1);
            assert!(a.map.panes.values().all(|e| e.session_id == ID && e.short_id.is_empty()));
        });
    }
}

#[test]
fn codex_tab_seeds_v2_before_sidebar_and_propagates_only_nonsecret_settings() {
    with_sidebar(|a, server| {
        press(a, 't');
        let s = server.borrow();
        let new = s.calls.iter().position(|a| a[0] == "new-window").unwrap();
        let seed = s.calls.iter().position(|a| a[0] == "set-option" && a.contains(&tmux::OPT_TAB_MAP.into())).unwrap();
        let sidebar = s.calls.iter().position(|a| a[0] == "split-window").unwrap();
        assert!(new < seed && seed < sidebar);
        let wire: serde_json::Value = serde_json::from_str(s.calls[seed].last().unwrap()).unwrap();
        assert_eq!(wire["v"], 2);
        assert_eq!(wire["panes"]["%10"]["provider"], "codex");
        assert_eq!(wire["panes"]["%10"]["session_id"], ID);
        let cmd = s.calls[sidebar].last().unwrap();
        assert!(cmd.contains("'CCMUX_CODEX_BIN=/fixture/codex bin'"));
        assert!(cmd.contains("--codex-url=ws://127.0.0.1:8965"));
        assert!(cmd.contains("'--codex-token-file=/missing/fixture/token file'"));
        assert!(!cmd.contains("CODEX_REMOTE_TOKEN="));
        assert_eq!(s.calls("select-pane").last().unwrap().last().unwrap(), "%10");
        assert!(a.map.panes.is_empty(), "new tab has its own writer");
        assert_eq!(s.tabs[&2].map.panes["%10"].provider, Provider::Codex);
        assert_eq!(a.message.as_ref().unwrap().0, "opened Codex task in tab 2");
    });
}

#[test]
fn t_inserts_next_tab_after_focused_window_and_shifts_following_tabs() {
    with_sidebar(|a, server| {
        let mut focus_pane = None;
        {
            let mut s = server.borrow_mut();
            for win in 2..=5 {
                let sb = s.add_pane(win);
                s.tabs.insert(win, TabInfo {
                    window: wid(win), index: win, sidebar: Some(pid(&sb)),
                    map: PaneMap::new(), hidden: HiddenLog::new(), unread: Default::default(),
                });
                if win == 3 {
                    focus_pane = Some(pid(&sb));
                }
            }
        }
        a.own_pane = focus_pane;
        a.refresh_panes();
        server.borrow_mut().calls.clear();

        press(a, 't');

        let s = server.borrow();
        let new_call = s.calls("new-window")[0];
        assert!(new_call.contains(&"-a".to_string()));
        let target = new_call.windows(2).find(|w| w[0] == "-t").unwrap()[1].as_str();
        assert_eq!(target, format!("={}:3", s.session));
        // Windows 1..=3 stay put; new window @6 lands at 4; previous 4 and 5 shift to 5 and 6.
        assert_eq!(s.tabs[&1].index, 1);
        assert_eq!(s.tabs[&2].index, 2);
        assert_eq!(s.tabs[&3].index, 3);
        assert_eq!(s.tabs[&6].index, 4);
        assert_eq!(s.tabs[&4].index, 5);
        assert_eq!(s.tabs[&5].index, 6);
        assert_eq!(a.message.as_ref().unwrap().0, "opened Codex task in tab 4");
        assert_eq!(a.open[ID].window_index, Some(4));
    });
}

#[test]
fn x_closes_live_parked_and_shell_codex_panes_without_touching_the_thread() {
    for latch in ["", "1", "shell"] {
        with_sidebar(|a, server| {
            let pane = map_pane(a, server, 1, &row(), latch);
            agents::test_spawn::reset();
            press(a, 'x');
            let s = server.borrow();
            assert_eq!(s.calls("kill-pane").len(), 1);
            assert_eq!(s.calls("kill-pane")[0].last().unwrap(), &pane);
            let kill = s.calls.iter().position(|a| a[0] == "kill-pane").unwrap();
            assert_eq!(s.calls[kill-1][0], "list-panes", "real R2 gate precedes kill");
            assert!(a.map.panes.is_empty());
            assert_eq!(a.message.as_ref().unwrap().0, "closed pane 2 — Codex work stays on server");
            assert!(agents::test_spawn::calls().is_empty());
        });
    }
}

/// Closing an agy pane ends its process and the turn with it; agy then
/// records the conversation idle, which is no finished turn to mark. A parked
/// or shell pane runs no agy, so the turn belongs to another process and its
/// end is still marked.
#[test]
fn x_on_a_running_agy_turn_leaves_no_unread_mark() {
    for latch in ["", "1", "shell"] { with_sidebar(|a, server| {
        let mut agy = row();
        agy.provider = Provider::Agy;
        agy.codex = None;
        agy.session_id = "a1a1a1a1-0000-4000-8000-000000000001".into();
        agy.status = Status::Busy;
        let id = agy.session_id.clone();
        a.now_ms = 1_000;
        a.sessions = vec![agy.clone()];
        a.observe_turns(Provider::Agy, std::slice::from_ref(&agy));
        a.rebuild_rows();
        map_pane(a, server, 1, &agy, latch);
        press(a, 'x');
        assert_eq!(server.borrow().calls("kill-pane").len(), 1);
        a.now_ms = 2_000;
        a.observe_turns(Provider::Agy, std::slice::from_ref(&agy)); // the idle write has not landed yet
        agy.status = Status::Idle;
        a.now_ms = 3_000;
        a.observe_turns(Provider::Agy, std::slice::from_ref(&agy));
        assert_eq!(a.is_unread(Provider::Agy, &id), !latch.is_empty(), "latch {latch:?}");
    }); }
}

#[test]
fn cross_tab_enter_and_x_keep_the_foreign_map_owned_by_its_sidebar() {
    with_sidebar(|a, server| {
        let pane = map_pane(a, server, 2, &row(), "");
        let original = server.borrow().tabs[&2].map.clone();
        key(a, KeyCode::Enter);
        assert_eq!(server.borrow().calls("select-pane")[0].last().unwrap(), &pane);
        assert_eq!(a.message.as_ref().unwrap().0, "jumped to pane 1 in tab 2");
        server.borrow_mut().calls.clear();
        press(a, 'x');
        let s = server.borrow();
        assert_eq!(s.tabs[&2].map, original);
        assert!(s.calls("set-option").is_empty());
        assert_eq!(a.message.as_ref().unwrap().0, "closed pane 1 in tab 2 — Codex work stays on server");
    });
}

#[test]
fn cross_tab_enter_puts_that_tabs_sidebar_cursor_on_the_session() {
    with_sidebar(|a, server| {
        let pane = map_pane(a, server, 2, &row(), "");
        let theirs = server.borrow_mut().add_pane(2);
        server.borrow_mut().tabs.get_mut(&2).unwrap().sidebar = Some(pid(&theirs));
        a.refresh_panes();
        key(a, KeyCode::Enter);
        let jump = |s: &Rc<RefCell<Server>>, id: &str| s.borrow().panes.iter().find(|p| p.id == id).unwrap().jump.clone();
        assert_eq!(jump(server, &theirs), pane);
        assert_eq!(jump(server, "%1"), "", "this tab's own sidebar is never pointed");
        let focus: Vec<String> = server.borrow().calls("select-pane").iter().map(|c| c.last().unwrap().clone()).collect();
        assert_eq!(focus, [theirs.clone(), pane.clone()], "focus passes through that sidebar to the pane");

        // Tab 2's sidebar, its cursor on another row, takes it on its tick.
        let mut b = super::tests::app();
        b.tmux_session = a.tmux_session.clone();
        b.own_pane = Some(pid(&theirs));
        b.own_state_loaded = false;
        let mut other = row();
        other.session_id = "01a0a609-12a6-7000-8000-000000000000".into();
        b.sessions = vec![other.clone(), row()];
        b.rebuild_rows();
        b.refresh_panes();
        let at = |b: &App, id: &str| (0..b.rows.len()).find(|&i| matches!(b.rows[i],
            Row::Session { idx } if b.sessions[idx].session_id == id)).unwrap();
        b.set_selected(at(&b, &other.session_id));
        b.tick_jump_from();
        assert_eq!(b.selected_session().unwrap().session_id, ID);
        assert_eq!(jump(server, &theirs), "", "taken once");
    });
}

#[test]
fn parked_launch_loses_jump_eligibility_and_sidebar_enter_opens_another_pane() {
    with_sidebar(|a, server| {
        let parked = map_pane(a, server, 1, &row(), "1");
        assert_eq!(a.pane_of(Provider::Codex, ID), None);
        assert_eq!(a.pane_of_any(Provider::Codex, ID), Some(pid(&parked)));
        key(a, KeyCode::Enter);
        assert_eq!(server.borrow().calls("split-window").len(), 1);
        assert!(server.borrow().calls("select-pane").is_empty());
        assert_eq!(a.map.panes.len(), 2);
        assert!(a.map.panes.contains_key(&parked));
    });
}

#[test]
fn codex_close_keeps_sidebar_protection_and_live_r2_checks() {
    with_sidebar(|a, server| {
        a.map.insert(&pid("%1"), record(&row()));
        a.rebuild_open();
        press(a, 'x');
        assert_eq!(a.message.as_ref().unwrap().0, "refusing to close the sidebar");
        assert!(server.borrow().calls("kill-pane").is_empty());
        a.map.remove(&pid("%1"));
        let pane = map_pane(a, server, 1, &row(), "1");
        server.borrow_mut().panes.retain(|p| p.id != pane); // vanished after last inventory
        press(a, 'x');
        assert!(a.message.as_ref().unwrap().0.starts_with("close failed:"));
        assert!(server.borrow().calls("kill-pane").is_empty());
    });
}

#[test]
fn foreign_provider_records_cannot_jump_or_close_and_a_missing_map_says_not_open() {
    with_sidebar(|a, server| {
        let mut wrong = row();
        wrong.provider = Provider::Claude;
        map_pane(a, server, 2, &wrong, "");
        key(a, KeyCode::Enter);
        press(a, 'x');
        assert_eq!(a.message.as_ref().unwrap().0, "not open");
        let s = server.borrow();
        assert!(s.calls("select-pane").is_empty() && s.calls("split-window").is_empty() && s.calls("kill-pane").is_empty());
    });
}

#[test]
fn enter_jumps_to_an_attached_codex_pane_after_a_rejected_reload() {
    with_sidebar(|a, server| {
        let pane = map_pane(a, server, 1, &row(), "");
        a.codex.open_rejected = true;
        assert_eq!(key(a, KeyCode::Enter), Action::Redraw);
        assert_eq!(a.message.as_ref().unwrap().0, "jumped to pane 2");
        let s = server.borrow();
        assert!(!s.calls("list-panes").is_empty(), "jump requires fresh inventory");
        assert_eq!(s.calls("select-pane").len(), 1);
        assert_eq!(s.calls("select-pane")[0].last().unwrap(), &pane);
        assert!(s.calls("split-window").is_empty() && s.calls("new-window").is_empty());
    });
}

#[test]
fn configuration_and_resolution_refuse_new_panes_but_x_needs_no_codex_config() {
    for bad in ["off", "syntax", "unsafe-resolution"] {
        with_sidebar(|a, server| {
            let pane = map_pane(a, server, 1, &row(), "1");
            match bad {
                "off" => a.codex.settings.url.clear(),
                "syntax" => a.codex.settings.url = "ws://example.com:8965".into(),
                _ => a.codex.open_rejected = true,
            }
            let text = if bad == "unsafe-resolution" {
                "codex localhost resolved outside loopback — open unavailable"
            } else { "codex not configured — open unavailable" };
            for code in [KeyCode::Enter, KeyCode::Char('v'), KeyCode::Char('s'), KeyCode::Char('t')] {
                server.borrow_mut().calls.clear();
                key(a, code);
                assert_eq!(a.message.as_ref().unwrap().0, text);
                if code == KeyCode::Enter {
                    assert!(server.borrow().calls.iter().all(|args|
                        matches!(args[0].as_str(), "list-panes" | "list-windows")));
                } else {
                    assert!(server.borrow().calls.is_empty());
                }
            }
            press(a, 'x');
            assert_eq!(server.borrow().calls("kill-pane")[0].last().unwrap(), &pane);
        });
    }
}

#[test]
fn degraded_tmux_refusals_win_over_codex_configuration_errors() {
    with_sidebar(|a, server| {
        a.degraded = true;
        a.codex.settings.url.clear();
        for (code, verb) in [(KeyCode::Enter, "open"), (KeyCode::Char('v'), "open"),
            (KeyCode::Char('s'), "open"), (KeyCode::Char('t'), "tabs"), (KeyCode::Char('x'), "close")]
        {
            key(a, code);
            assert_eq!(a.message.as_ref().unwrap().0, format!("not inside tmux — {verb} unavailable"));
        }
        a.codex_delete = |_, _, _| panic!("degraded delete reached the RPC");
        a.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
        assert_eq!(a.message.as_ref().unwrap().0, "not inside tmux — delete unavailable");
        assert!(a.stop_arm.is_none());
        assert!(server.borrow().calls.is_empty());
    });
}

static DELETES: AtomicUsize = AtomicUsize::new(0);

#[test]
fn delete_closes_the_codex_pane_in_another_tab() {
    with_sidebar(|a, server| {
        DELETES.store(0, Ordering::SeqCst);
        a.codex_delete = |_, _, _| {
            DELETES.fetch_add(1, Ordering::SeqCst);
            Ok(crate::codex::DeleteOutcome::Deleted)
        };
        let row = a.sessions[0].clone();
        let ctrl_x = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
        a.on_key(ctrl_x);
        assert!(a.stop_arm.is_some(), "{:?}", a.message);
        // Another tab's sidebar opens the thread; this one has not ticked.
        map_in_tab_without_refresh(server, 2, &row);
        a.cx_last_press = a.cx_last_press.and_then(|t| t.checked_sub(Duration::from_secs(1)));
        a.on_key(ctrl_x);
        a.pending_delete.as_mut().expect("the stale inventory let the second press through").at -= CX_SETTLE;
        assert!(a.tick_stop_arm());
        assert_eq!(DELETES.load(Ordering::SeqCst), 1);
        assert_eq!(a.message.as_ref().unwrap().0, "deleted Codex task · closed 1 pane");
        assert_eq!(server.borrow().calls("kill-pane").len(), 1);
    });
}

fn map_in_tab_without_refresh(server: &Rc<RefCell<Server>>, window: u32, row: &Session) {
    let mut s = server.borrow_mut();
    s.tabs.insert(window, TabInfo { window: wid(window), index: window, sidebar: None,
        map: PaneMap::new(), hidden: HiddenLog::new(), unread: Default::default() });
    let pane = s.add_pane(window);
    s.tabs.get_mut(&window).unwrap().map.insert(&pid(&pane), record(row));
}

#[test]
fn single_r_reconnects_only_the_selected_claude_panes_after_the_window() {
    fn worker() -> Session {
        let mut s = row();
        s.provider = Provider::Claude;
        s.codex = None;
        s.kind = model::Kind::Background;
        s.id = Some("deadbeef".into());
        s.session_id = "claude-uuid".into();
        s.pid = Some(42);
        s
    }
    with_sidebar(|a, server| {
        map_pane(a, server, 1, &worker(), "");
        map_pane(a, server, 1, &worker(), "");
        map_pane(a, server, 1, &row(), "");
        a.sessions = vec![worker()];
        a.rebuild_rows();
        a.select_first();
        a.respawn = tmux::respawn_pane;
        a.agents_poll = || Ok(model::Payload { sessions: vec![worker()], dropped: 0 });
        a.agents_respawn = agents::respawn;
        agents::test_spawn::reset();
        assert_eq!(press(a, 'R'), Action::Redraw);
        let deadline = a.restart_press.as_ref().unwrap().0;
        assert!(!a.tick_restart(deadline - Duration::from_millis(1)));
        assert!(agents::test_spawn::calls().is_empty());
        assert!(a.tick_restart(deadline));
        assert!(!a.tick_restart(deadline));
        assert!(a.pending_restart.is_none());
        assert_eq!(agents::test_spawn::joined(), vec!["respawn deadbeef"]);
        let s = server.borrow();
        let calls = s.calls("respawn-pane");
        assert_eq!(calls.len(), 2);
        assert!(calls.iter().all(|args| args.last().unwrap().contains("claude attach deadbeef")));
    });
}

#[test]
fn single_r_respawns_pi_codex_and_agy_panes_with_their_resume_commands() {
    let mut pi_row = row();
    pi_row.provider = Provider::Pi;
    pi_row.codex = None;
    pi_row.kind = model::Kind::Interactive;
    pi_row.id = Some("pi123456".into());
    pi_row.session_id = "/tmp/sessions/pi-one.jsonl".into();
    pi_row.name = "Pi session".into();

    let codex_row = row();

    let mut agy_row = row();
    agy_row.provider = Provider::Agy;
    agy_row.codex = None;
    agy_row.kind = model::Kind::Interactive;
    agy_row.id = Some("a1a1a1a1".into());
    agy_row.session_id = "a1a1a1a1-0000-4000-8000-000000000001".into();
    agy_row.cwd = "/tmp/my agy".into();
    agy_row.name = "Agy task".into();
    agy_row.status = Status::Busy;

    with_sidebar(|a, server| {
        let pi_pane = map_pane(a, server, 1, &pi_row, "");
        let codex_pane = map_pane(a, server, 1, &codex_row, "");
        let agy_pane = map_pane(a, server, 1, &agy_row, "");
        a.respawn = tmux::respawn_pane;
        agents::test_spawn::reset();

        let select = |a: &mut App, provider: Provider, id: &str| {
            let pos = a
                .rows
                .iter()
                .position(|r| matches!(r, Row::Session { idx } if a.sessions[*idx].provider == provider && a.sessions[*idx].session_id == id))
                .expect("session row");
            a.selected = pos;
        };

        // 1. Pi
        a.sessions = vec![pi_row.clone(), codex_row.clone(), agy_row.clone()];
        a.rebuild_rows();
        select(a, Provider::Pi, &pi_row.session_id);
        assert_eq!(press(a, 'R'), Action::Redraw);
        let deadline = a.restart_press.as_ref().unwrap().0;
        assert!(a.tick_restart(deadline));
        {
            let s = server.borrow();
            let calls = s.calls("respawn-pane");
            assert_eq!(calls.len(), 1);
            assert!(calls[0].contains(&pi_pane));
            assert!(calls[0].last().unwrap().contains("--session"));
            assert!(calls[0].last().unwrap().contains(&pi_row.session_id));
        }

        // 2. Codex (guard blocks when open_rejected, succeeds once cleared)
        a.codex.open_rejected = true;
        select(a, Provider::Codex, &codex_row.session_id);
        assert_eq!(press(a, 'R'), Action::Redraw);
        let deadline = a.restart_press.as_ref().unwrap().0;
        assert!(a.tick_restart(deadline));
        assert_eq!(server.borrow().calls("respawn-pane").len(), 1);
        assert!(a.message.as_ref().unwrap().0.contains("loopback"));

        a.codex.open_rejected = false;
        assert_eq!(press(a, 'R'), Action::Redraw);
        let deadline = a.restart_press.as_ref().unwrap().0;
        assert!(a.tick_restart(deadline));
        {
            let s = server.borrow();
            let calls = s.calls("respawn-pane");
            assert_eq!(calls.len(), 2);
            assert!(calls[1].contains(&codex_pane));
            assert!(calls[1].last().unwrap().contains("CODEX_REMOTE_TOKEN"));
            assert!(calls[1].last().unwrap().contains(&codex_row.session_id));
        }

        // 3. agy (includes workspace cd and suppresses unread for interrupted busy turn)
        a.observe_turns(Provider::Agy, std::slice::from_ref(&agy_row));
        select(a, Provider::Agy, &agy_row.session_id);
        assert_eq!(press(a, 'R'), Action::Redraw);
        let deadline = a.restart_press.as_ref().unwrap().0;
        assert!(a.tick_restart(deadline));
        {
            let s = server.borrow();
            let calls = s.calls("respawn-pane");
            assert_eq!(calls.len(), 3);
            assert!(calls[2].contains(&agy_pane));
            let cmd = calls[2].last().unwrap();
            assert!(cmd.contains("--conversation"));
            assert!(cmd.contains(&agy_row.session_id));
            assert!(cmd.contains("cd '/tmp/my agy' && "));
        }
        let mut agy_idle = agy_row.clone();
        agy_idle.status = Status::Idle;
        a.observe_turns(Provider::Agy, &[agy_idle]);
        assert!(!a.is_unread(Provider::Agy, &agy_row.session_id), "respawned busy agy turn is not marked unread");
        assert!(agents::test_spawn::calls().is_empty(), "non-Claude R never calls claude");
    });
}

#[test]
fn single_r_revives_parked_pane_skips_shell_and_reports_not_open() {
    let mut pi_row = row();
    pi_row.provider = Provider::Pi;
    pi_row.codex = None;
    pi_row.kind = model::Kind::Interactive;
    pi_row.id = Some("pi123456".into());
    pi_row.session_id = "/tmp/sessions/pi-parked.jsonl".into();
    pi_row.name = "Pi parked".into();

    with_sidebar(|a, server| {
        a.respawn = tmux::respawn_pane;
        a.sessions = vec![pi_row.clone()];
        a.rebuild_rows();
        a.select_first();

        // Not open: refuses cleanly with no respawn.
        assert_eq!(press(a, 'R'), Action::Redraw);
        let deadline = a.restart_press.as_ref().unwrap().0;
        assert!(a.tick_restart(deadline));
        assert!(server.borrow().calls("respawn-pane").is_empty());
        assert_eq!(a.message.as_ref().unwrap().0, "not open");

        // Shell pane: never respawned.
        let pane = map_pane(a, server, 1, &pi_row, tmux::LATCH_SHELL);
        assert_eq!(press(a, 'R'), Action::Redraw);
        let deadline = a.restart_press.as_ref().unwrap().0;
        assert!(a.tick_restart(deadline));
        assert!(server.borrow().calls("respawn-pane").is_empty());
        assert!(a.message.as_ref().unwrap().0.contains("shell"));

        // Parked pane (detached = "1", not shell): revived in place.
        server.borrow_mut().panes.iter_mut().find(|p| p.id == pane).unwrap().latch = tmux::LATCH_PARKED.into();
        assert_eq!(press(a, 'R'), Action::Redraw);
        let deadline = a.restart_press.as_ref().unwrap().0;
        assert!(a.tick_restart(deadline));
        let s = server.borrow();
        let calls = s.calls("respawn-pane");
        assert_eq!(calls.len(), 1);
        assert!(calls[0].contains(&pane));
        assert!(calls[0].last().unwrap().contains(&pi_row.session_id));
    });
}

#[test]
fn rr_from_a_codex_row_restarts_only_sidebars_and_claude_and_reports_each_skip_once() {
    with_sidebar(|a, server| {
        map_pane(a, server, 1, &row(), "");
        map_pane(a, server, 1, &row(), "1");
        let mut claude = row();
        claude.provider = Provider::Claude;
        claude.session_id = "claude-uuid".into();
        claude.id = Some("deadbeef".into());
        map_pane(a, server, 1, &claude, "");
        a.respawn = tmux::respawn_pane;
        a.agents_poll = || Ok(model::Payload { sessions: vec![], dropped: 0 });
        a.agents_respawn = agents::respawn;
        agents::test_spawn::reset();
        assert_eq!(press(a, 'R'), Action::Redraw);
        assert_eq!(press(a, 'R'), Action::Restart);
        assert!(a.restart_press.is_none());
        assert!(a.pending_restart.is_some() && server.borrow().calls.is_empty());
        a.finish_restart(); // emulate the fresh image; never exec the test process
        let s = server.borrow();
        assert_eq!(s.calls("respawn-pane").len(), 1);
        assert!(s.calls("respawn-pane")[0].last().unwrap().contains("claude attach deadbeef"));
        assert!(!s.calls("respawn-pane")[0].last().unwrap().contains("CODEX_REMOTE_TOKEN"));
        let note = &a.message.as_ref().unwrap().0;
        assert_eq!(note, "restarted 1 sidebar, 1 pane, 0 agents (1 not restarted); Codex panes skipped: 2");
        assert!(agents::test_spawn::calls().is_empty());
    });
}

/// An unread mark outlives its sidebar: `shutdown` (also `RR`'s pre-exec
/// flush) writes this window's `@ccmux_tab_unread`, and the next process in
/// the window adopts it on its first refresh.
#[test]
fn unread_marks_survive_a_sidebar_restart() {
    with_sidebar(|a, server| {
        a.unread.log.push(HiddenOp { provider: Provider::Codex, id: ID.into(), add: true, seq: 7, org: 1 });
        a.unread.dirty = true;
        a.shutdown();
        assert_eq!(server.borrow().tabs[&1].unread, a.unread.log, "flushed to my own window");
        assert!(!a.unread.dirty);

        let mut next = super::tests::app();
        next.tmux_session = a.tmux_session.clone();
        next.own_pane = Some(pid("%1"));
        next.own_state_loaded = false;
        next.refresh_panes();
        assert!(next.is_unread(Provider::Codex, ID), "adopted by the next process");
    });
}
