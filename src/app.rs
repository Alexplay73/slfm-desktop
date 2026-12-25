//! SLFM Desktop — egui based graphical inventory manager for Second Life / OpenSim.
use crate::bridge::{self, Cmd, Ev};
use crate::filter::{
    self, Compiled, Filter, KindFilter, MatchMode, Scope, SaleFilter, SortKey, Tri, PRESET_NAMES, SL_TYPES,
};
use crate::model::Entry;
use eframe::egui;
use egui_extras::{Column, TableBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- tipler

#[derive(PartialEq, Clone, Copy, Debug)]
enum Conn {
    Idle,
    Connecting,
    Ready,
    Failed,
}

/// Which screen is showing: the login form or the inventory browser.
#[derive(PartialEq, Clone, Copy, Debug)]
enum Screen {
    Login,
    Main,
}

pub const SL_LOGIN_URI: &str = "https://login.agni.lindenlab.com/cgi-bin/login.cgi";
pub const OPENSIM_LOGIN_URI: &str = "http://144.24.167.73:9000/";

/// One saved avatar account (accounts.json). Passwords are stored in clear text, like the
/// bridge credentials file always was — the tool needs to hand them to the bridge process.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Account {
    #[serde(default)]
    user: String,
    #[serde(default)]
    uri: String,
    #[serde(default)]
    pass: String,
}

struct LoginState {
    accounts: Vec<Account>,
    sel: Option<usize>,
    user: String,
    uri: String,
    pass: String,
    remember: bool,
    fresh: bool,
    error: Option<String>,
}

fn accounts_file() -> PathBuf {
    bridge::creds_dir().join("accounts.json")
}

fn load_accounts() -> Vec<Account> {
    std::fs::read_to_string(accounts_file())
        .ok()
        .and_then(|t| serde_json::from_str::<Vec<Account>>(&t).ok())
        .unwrap_or_default()
}

fn save_accounts(list: &[Account]) {
    let dir = bridge::creds_dir();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(accounts_file(), serde_json::to_string_pretty(list).unwrap_or_default());
}

/// Short grid label for the account list.
fn grid_short(uri: &str) -> String {
    let u = uri.to_lowercase();
    if u.contains("agni") || u.contains("lindenlab") {
        "Second Life".to_string()
    } else if u.contains("9000") || u.contains("opensim") {
        "OpenSim".to_string()
    } else if uri.chars().count() > 40 {
        format!("{}…", uri.chars().take(40).collect::<String>())
    } else {
        uri.to_string()
    }
}

/// File-name-safe version of an inventory item name (used for the Notepad temp files).
fn safe_file_name(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    out = out.trim().trim_end_matches('.').trim().to_string();
    if out.is_empty() {
        out = "item".to_string();
    }
    if out.chars().count() > 80 {
        out = out.chars().take(80).collect();
    }
    out
}

/// Writes the downloaded notecard text / script source under
/// `%LOCALAPPDATA%\hermes\slfm\cache\text\<name>.lsl|.txt` and returns the path.
pub fn write_text_file(name: &str, kind: &str, text: &str) -> Result<PathBuf, String> {
    let ext = if kind == "LSLText" { "lsl" } else { "txt" };
    let dir = bridge::creds_dir().join("cache").join("text");
    std::fs::create_dir_all(&dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    let base = safe_file_name(name);
    let lower = base.to_lowercase();
    let fname = if lower.ends_with(&format!(".{ext}")) {
        base
    } else {
        format!("{base}.{ext}")
    };
    let path = dir.join(fname);
    std::fs::write(&path, text.as_bytes()).map_err(|e| format!("could not write {}: {e}", path.display()))?;
    Ok(path)
}

/// Opens a file in Windows Notepad (read only from our side: nothing is uploaded back).
pub fn open_in_notepad(path: &std::path::Path) -> Result<(), String> {
    std::process::Command::new("notepad.exe")
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("could not start Notepad: {e}"))
}

#[derive(Clone, Debug, Default)]
struct ReadyInfo {
    name: String,
    agent: String,
    root: String,
    uri: String,
}

#[derive(Clone, Debug)]
enum Pending {
    List { folder: String, scan: bool },
    Mkdir { folder: String, name: String },
    Rename { id: String, new_name: String },
    Copy { dest: String, name: String, item: String },
    Move { dest: String, dest_name: String },
    Delete,
    Info,
    AssetText { name: String, kind: String },
}

#[derive(Default)]
struct Batch {
    kind: &'static str, // "copy"
    total: usize,
    done: usize,
    errors: Vec<String>,
    label: String,
}

#[derive(Default)]
struct ScanState {
    active: bool,
    done: bool,
    canceled: bool,
    stale: bool,
    queue: VecDeque<String>,
    visited: HashSet<String>,
    folders_done: usize,
    started: Option<Instant>,
    elapsed: f64,
    error: Option<String>,
    saved_at: Option<u64>,
    partial: bool,
    dirty: bool,
}

/// Resume state of an interrupted scan
struct Resume {
    queue: VecDeque<String>,
    visited: HashSet<String>,
}

enum Dialog {
    None,
    Mkdir { name: String, fresh: bool },
    Rename { id: String, old: String, name: String, fresh: bool },
    CopyDest { ids: Vec<String>, name: String, filter: String, fresh: bool },
    MoveDest { ids: Vec<String>, filter: String, fresh: bool },
    DeleteConfirm { ids: Vec<String>, items: usize, folders: usize },
    Info { e: Entry },
    Message { title: String, body: String },
}

struct ShotState {
    path: PathBuf,
    done: Arc<AtomicBool>,
    requested: bool,
}

// ---------------------------------------------------------------- uygulama

pub struct App {
    creds_path: PathBuf,
    dll_path: PathBuf,
    cmd_tx: Option<Sender<Cmd>>,
    ev_rx: Option<Receiver<Ev>>,
    conn: Conn,
    info: Option<ReadyInfo>,
    error: Option<String>,
    started: Instant,
    screen: Screen,
    login: LoginState,

    folders: HashMap<String, Entry>,
    children: HashMap<String, Vec<String>>,
    current: Option<String>,
    entries: Vec<Entry>,
    data_version: u64,
    expanded: HashSet<String>,

    pending: Option<Pending>,
    queue: VecDeque<(String, Value, Pending)>,
    batch: Option<Batch>,

    scan: ScanState,
    resume: Option<Resume>,
    scan_items: Vec<Entry>,
    scan_folders: Vec<Entry>,

    filter: Filter,
    compiled: Compiled,
    pool: Vec<Entry>,
    view: Vec<usize>,
    pool_dirty: bool,
    view_dirty: bool,
    last_pool_fp: (Scope, Option<String>, u64),
    last_filter_fp: String,

    selected: HashSet<String>,
    current_row: Option<String>,

    dialog: Dialog,
    msg: String,
    msg_err: bool,
    msg_time: Option<Instant>,
    search_focus: bool,
    auto_scan: bool,
    show_tree: bool,
    dark: bool,
    shot: Option<ShotState>,
}

fn creds_list() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(bridge::creds_dir())
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.extension().map(|x| x.eq_ignore_ascii_case("json")).unwrap_or(false))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn cache_file(agent: &str) -> PathBuf {
    bridge::creds_dir().join("cache").join(format!("scan-{}.json", agent))
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, shot: Option<PathBuf>, creds: Option<PathBuf>, auto_scan: bool, preset: Option<usize>, auto_connect: bool) -> Self {
        install_fonts(&cc.egui_ctx);
        cc.egui_ctx.set_theme(egui::ThemePreference::Dark);
        cc.egui_ctx.all_styles_mut(|s| {
            use egui::{FontFamily, FontId, TextStyle};
            s.text_styles.insert(TextStyle::Body, FontId::new(13.5, FontFamily::Proportional));
            s.text_styles.insert(TextStyle::Button, FontId::new(13.5, FontFamily::Proportional));
            s.text_styles.insert(TextStyle::Small, FontId::new(11.5, FontFamily::Proportional));
            s.text_styles.insert(TextStyle::Monospace, FontId::new(12.5, FontFamily::Monospace));
            s.spacing.item_spacing = egui::vec2(6.0, 4.0);
            s.spacing.button_padding = egui::vec2(7.0, 3.0);
        });

        let creds_files = creds_list();
        let creds_path = creds
            .or_else(|| {
                let d = bridge::default_creds();
                if d.exists() { Some(d) } else { None }
            })
            .or_else(|| creds_files.first().cloned())
            .unwrap_or_else(bridge::default_creds);

        // login form: prefill from the last saved account, else from the existing credentials file
        let accounts = load_accounts();
        let mut login = LoginState {
            accounts,
            sel: None,
            user: String::new(),
            uri: SL_LOGIN_URI.to_string(),
            pass: String::new(),
            remember: true,
            fresh: true,
            error: None,
        };
        if let Some(a) = login.accounts.first().cloned() {
            login.sel = Some(0);
            login.user = a.user.clone();
            if !a.uri.is_empty() {
                login.uri = a.uri.clone();
            }
            login.pass = a.pass.clone();
            login.remember = !a.pass.is_empty();
        } else if let Ok(t) = std::fs::read_to_string(&creds_path) {
            if let Ok(v) = serde_json::from_str::<Value>(&t) {
                login.user = v.get("user").and_then(Value::as_str).unwrap_or("").to_string();
                login.pass = v.get("pass").and_then(Value::as_str).unwrap_or("").to_string();
                let u = v.get("uri").and_then(Value::as_str).unwrap_or("");
                if !u.is_empty() {
                    login.uri = u.to_string();
                }
            }
        }

        let mut app = App {
            creds_path,
            dll_path: bridge::default_dll(),
            cmd_tx: None,
            ev_rx: None,
            conn: Conn::Idle,
            info: None,
            error: None,
            started: Instant::now(),
            screen: if auto_connect { Screen::Main } else { Screen::Login },
            login,
            folders: HashMap::new(),
            children: HashMap::new(),
            current: None,
            entries: Vec::new(),
            data_version: 0,
            expanded: HashSet::new(),
            pending: None,
            queue: VecDeque::new(),
            batch: None,
            scan: ScanState::default(),
            resume: None,
            scan_items: Vec::new(),
            scan_folders: Vec::new(),
            filter: Filter::default(),
            compiled: Compiled::default(),
            pool: Vec::new(),
            view: Vec::new(),
            pool_dirty: true,
            view_dirty: true,
            last_pool_fp: (Scope::Listing, None, u64::MAX),
            last_filter_fp: String::new(),
            selected: HashSet::new(),
            current_row: None,
            dialog: Dialog::None,
            msg: String::new(),
            msg_err: false,
            msg_time: None,
            search_focus: false,
            auto_scan,
            show_tree: true,
            dark: true,
            shot: shot.map(|path| ShotState { path, done: Arc::new(AtomicBool::new(false)), requested: false }),
        };
        if let Some(pi) = preset {
            app.filter.apply_preset(pi);
            app.filter.scope = Scope::Inventory;
            app.pool_dirty = true;
            app.view_dirty = true;
        }
        if auto_connect {
            app.connect();
        }
        app
    }

    fn connect(&mut self) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(Cmd::Stop);
        }
        self.conn = Conn::Connecting;
        self.error = None;
        self.info = None;
        self.dialog = Dialog::None;
        self.pending = None;
        self.queue.clear();
        self.scan = ScanState::default();
        self.resume = None;
        self.scan_items.clear();
        self.scan_folders.clear();
        self.folders.clear();
        self.children.clear();
        self.entries.clear();
        self.current = None;
        self.expanded.clear();
        self.selected.clear();
        self.current_row = None;
        self.data_version += 1;
        self.pool_dirty = true;

        let (ev_tx, ev_rx) = channel::<Ev>();
        let (cmd_tx, cmd_rx) = channel::<Cmd>();
        self.ev_rx = Some(ev_rx);
        self.cmd_tx = Some(cmd_tx);
        bridge::spawn_worker(self.creds_path.clone(), self.dll_path.clone(), ev_tx, cmd_rx);
        self.set_msg("connecting…", false);
    }

    /// Login form submitted: write the credentials file the bridge reads, remember the account
    /// when asked, and start the login. The screen only switches to the browser on success.
    fn login_submit(&mut self) {
        let user = self.login.user.trim().to_string();
        let uri = self.login.uri.trim().to_string();
        let pass = self.login.pass.clone();
        if user.is_empty() || uri.is_empty() || pass.is_empty() {
            self.login.error = Some("Avatar name, password and grid address are all required.".to_string());
            return;
        }
        if !user.contains(' ') {
            self.login.error = Some("Avatar name must be 'First Last' (two words) — the bridge logs in with both parts.".to_string());
            return;
        }
        let dir = bridge::creds_dir();
        let _ = std::fs::create_dir_all(&dir);
        let path = if self.login.remember { dir.join("default.json") } else { dir.join("session.json") };
        let payload = json!({ "uri": uri, "user": user, "pass": pass });
        if let Err(e) = std::fs::write(&path, serde_json::to_string_pretty(&payload).unwrap_or_default()) {
            self.login.error = Some(format!("could not write the credentials file: {e}"));
            return;
        }
        if self.login.remember {
            // most recent account first, so the next start prefills it
            let mut list = self.login.accounts.clone();
            list.retain(|a| !(a.user.eq_ignore_ascii_case(&user) && a.uri == uri));
            list.insert(0, Account { user: user.clone(), uri: uri.clone(), pass: pass.clone() });
            save_accounts(&list);
            self.login.sel = Some(0);
            self.login.accounts = list;
        }
        self.creds_path = path;
        self.login.error = None;
        self.connect();
    }

    /// Log out and go back to the login screen (same account can reconnect or pick another).
    fn action_logout(&mut self) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(Cmd::Stop);
        }
        self.ev_rx = None;
        self.conn = Conn::Idle;
        self.info = None;
        self.error = None;
        self.dialog = Dialog::None;
        self.pending = None;
        self.queue.clear();
        self.scan = ScanState::default();
        self.resume = None;
        self.scan_items.clear();
        self.scan_folders.clear();
        self.folders.clear();
        self.children.clear();
        self.entries.clear();
        self.current = None;
        self.expanded.clear();
        self.selected.clear();
        self.current_row = None;
        self.data_version += 1;
        self.pool_dirty = true;
        self.view_dirty = true;
        self.screen = Screen::Login;
        self.login.error = None;
        self.login.fresh = true;
        self.login.pass.clear();
        self.set_msg("logged out", false);
    }

    fn set_msg(&mut self, s: impl Into<String>, err: bool) {
        self.msg = s.into();
        self.msg_err = err;
        self.msg_time = Some(Instant::now());
    }

    fn root_id(&self) -> String {
        self.info.as_ref().map(|i| i.root.clone()).unwrap_or_default()
    }

    fn agent(&self) -> String {
        self.info.as_ref().map(|i| i.agent.clone()).unwrap_or_default()
    }

    fn folder_path(&self, id: &str) -> String {
        match self.folders.get(id) {
            Some(f) => {
                if f.path.is_empty() { "/".to_string() } else { f.path.clone() }
            }
            None => "/".to_string(),
        }
    }

    fn current_path(&self) -> String {
        match &self.current {
            Some(id) => self.folder_path(id),
            None => "/".to_string(),
        }
    }

    fn folder_name(&self, id: &str) -> String {
        self.folders.get(id).map(|f| f.name.clone()).unwrap_or_else(|| "?".to_string())
    }

    // ------------------------------------------------------------ event handling

    fn poll_events(&mut self) {
        let mut events: Vec<Ev> = Vec::new();
        if let Some(rx) = &self.ev_rx {
            while let Ok(ev) = rx.try_recv() {
                events.push(ev);
                if events.len() > 4096 {
                    break;
                }
            }
        }
        for ev in events {
            match ev {
                Ev::Ready(Ok(v)) => {
                    let info = ReadyInfo {
                        name: v.get("name").and_then(Value::as_str).unwrap_or("?").to_string(),
                        agent: v.get("agent").and_then(Value::as_str).unwrap_or("").to_string(),
                        root: v.get("root").and_then(Value::as_str).unwrap_or("").to_string(),
                        uri: v.get("uri").and_then(Value::as_str).unwrap_or("").to_string(),
                    };
                    self.conn = Conn::Ready;
                    self.screen = Screen::Main;
                    self.set_msg(format!("connected: {}", info.name), false);
                    self.folders.insert(
                        info.root.clone(),
                        Entry {
                            id: info.root.clone(),
                            name: "My Inventory".to_string(),
                            kind: "folder".to_string(),
                            ftype: "RootCategory".to_string(),
                            path: String::new(),
                            ..Default::default()
                        },
                    );
                    self.expanded.insert(info.root.clone());
                    self.current = Some(info.root.clone());
                    self.info = Some(info);
                    self.load_cache();
                    // refresh the root listing
                    let root = self.root_id();
                    self.request_list(&root, false);
                    if self.auto_scan {
                        self.start_scan(self.resume.is_none());
                    }
                }
                Ev::Ready(Err(e)) => {
                    self.conn = Conn::Failed;
                    self.error = Some(e.clone());
                    if self.screen == Screen::Login {
                        self.login.error = Some(e.clone());
                    }
                    self.set_msg(format!("connection error: {e}"), true);
                }
                Ev::Resp { op: _, result } => self.on_response(result),
                Ev::Stopped => {
                    if self.conn != Conn::Failed {
                        self.conn = Conn::Idle;
                    }
                }
            }
        }
    }

    fn send_now(&mut self, op: &str, params: Value, pend: Pending) {
        self.pending = Some(pend);
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(Cmd::Call { op: op.to_string(), params });
        }
    }

    fn request_list(&mut self, folder: &str, scan: bool) {
        let fid = if Some(folder) == self.current.as_deref() || folder == self.root_id() || folder == "root" {
            folder.to_string()
        } else {
            folder.to_string()
        };
        let send_id = if fid == self.root_id() || fid == "root" { "root".to_string() } else { fid.clone() };
        self.queue.push_front(("list".to_string(), json!({ "folder": send_id }), Pending::List { folder: fid, scan }));
    }

    fn push_call(&mut self, op: &str, params: Value, pend: Pending) {
        self.queue.push_back((op.to_string(), params, pend));
    }

    /// Sends the next queued call; with an empty queue it advances the scan.
    fn pump(&mut self) {
        if self.pending.is_some() || self.conn != Conn::Ready {
            return;
        }
        if let Some((op, params, pend)) = self.queue.pop_front() {
            self.send_now(&op, params, pend);
            return;
        }
        if self.scan.active {
            while let Some(fid) = self.scan.queue.pop_front() {
                if !self.scan.visited.insert(fid.clone()) {
                    continue;
                }
                let send_id = if fid == self.root_id() { "root".to_string() } else { fid.clone() };
                self.send_now("list", json!({ "folder": send_id }), Pending::List { folder: fid, scan: true });
                return;
            }
            self.finish_scan();
            return;
        }
        if let Some(b) = self.batch.take() {
            let mut text = format!("{}: {}/{} done", b.kind, b.done, b.total);
            if !b.errors.is_empty() {
                text.push_str(&format!(" · {} error(s): {}", b.errors.len(), b.errors[0]));
            }
            let err = !b.errors.is_empty();
            self.set_msg(format!("{text} → {}", b.label), err);
            self.scan.stale = true;
            self.scan.dirty = true;
            let cur = self.current.clone();
            if let Some(c) = cur {
                self.request_list(&c, false);
            }
        }
    }

    fn on_response(&mut self, res: Result<Value, String>) {
        let pend = match self.pending.take() {
            Some(p) => p,
            None => return,
        };
        match pend {
            Pending::List { folder, scan } => {
                match res {
                    Ok(v) => {
                        if v.get("ok").and_then(Value::as_bool) == Some(true) {
                            self.absorb_list(&folder, scan, &v);
                        } else {
                            let e = v.get("error").and_then(Value::as_str).unwrap_or("unknown").to_string();
                            if scan {
                                self.scan.error = Some(e.clone());
                            }
                            self.set_msg(format!("list error: {e}"), true);
                        }
                    }
                    Err(e) => {
                        if scan {
                            self.scan.error = Some(e.clone());
                        }
                        self.set_msg(format!("list error: {e}"), true);
                    }
                }
                if scan {
                    self.scan.folders_done += 1;
                    if self.scan.folders_done % 150 == 0 {
                        self.write_cache(true);
                    }
                }
            }
            Pending::Mkdir { folder, name } => match res {
                Ok(v) if v.get("ok").and_then(Value::as_bool) == Some(true) => {
                    if v.get("confirmed").and_then(Value::as_bool) == Some(false) {
                        self.set_msg(format!("folder request sent but missing from the listing: {name} (Refresh)"), true);
                    } else {
                        self.set_msg(format!("folder created: {name}"), false);
                    }
                    self.scan.stale = true;
                    self.scan.dirty = true;
                    self.queue.push_front((
                        "list".to_string(),
                        json!({ "folder": if folder == self.root_id() { "root".to_string() } else { folder.clone() } }),
                        Pending::List { folder, scan: false },
                    ));
                }
                Ok(v) => self.set_msg(format!("mkdir: {}", err_text(&v)), true),
                Err(e) => self.set_msg(format!("mkdir: {e}"), true),
            },
            Pending::Rename { id: _, new_name } => match res {
                Ok(v) if v.get("ok").and_then(Value::as_bool) == Some(true) => {
                    self.set_msg(format!("renamed → {new_name}"), false);
                    self.scan.stale = true;
                    self.scan.dirty = true;
                    if let Some(c) = self.current.clone() {
                        self.request_list(&c, false);
                    }
                }
                Ok(v) => self.set_msg(format!("rename: {}", err_text(&v)), true),
                Err(e) => self.set_msg(format!("rename: {e}"), true),
            },
            Pending::Copy { dest, name: _, item } => {
                let mut b = self.batch.take().unwrap_or(Batch {
                    kind: "copy",
                    total: 0,
                    done: 0,
                    errors: Vec::new(),
                    label: self.folder_name(&dest),
                });
                match res {
                    Ok(v) if v.get("ok").and_then(Value::as_bool) == Some(true) => b.done += 1,
                    Ok(v) => b.errors.push(format!("{item}: {}", err_text(&v))),
                    Err(e) => b.errors.push(format!("{item}: {e}")),
                }
                self.batch = Some(b);
            }
            Pending::Move { dest: _, dest_name } => match res {
                Ok(v) if v.get("ok").and_then(Value::as_bool) == Some(true) => {
                    let n = v.get("moved").and_then(Value::as_array).map(|a| a.len()).unwrap_or(0);
                    self.set_msg(format!("{n} item(s) moved → {dest_name}"), false);
                    self.scan.stale = true;
                    self.scan.dirty = true;
                    if let Some(c) = self.current.clone() {
                        self.request_list(&c, false);
                    }
                }
                Ok(v) => self.set_msg(format!("move: {}", err_text(&v)), true),
                Err(e) => self.set_msg(format!("move: {e}"), true),
            },
            Pending::Delete => match res {
                Ok(v) if v.get("ok").and_then(Value::as_bool) == Some(true) => {
                    let n = v.get("deleted").and_then(Value::as_array).map(|a| a.len()).unwrap_or(0);
                    self.set_msg(format!("{n} item(s) deleted"), false);
                    self.scan.stale = true;
                    self.scan.dirty = true;
                    self.selected.clear();
                    if let Some(c) = self.current.clone() {
                        self.request_list(&c, false);
                    }
                }
                Ok(v) => self.set_msg(format!("delete: {}", err_text(&v)), true),
                Err(e) => self.set_msg(format!("delete: {e}"), true),
            },
            Pending::Info => match res {
                Ok(v) if v.get("ok").and_then(Value::as_bool) == Some(true) => {
                    if let Some(e) = v.get("entry") {
                        if let Ok(entry) = serde_json::from_value::<Entry>(e.clone()) {
                            self.dialog = Dialog::Info { e: entry };
                        }
                    }
                }
                Ok(v) => self.set_msg(format!("info: {}", err_text(&v)), true),
                Err(e) => self.set_msg(format!("info: {e}"), true),
            },
            Pending::AssetText { name, kind } => match res {
                Ok(v) if v.get("ok").and_then(Value::as_bool) == Some(true) => {
                    let text = v.get("text").and_then(Value::as_str).unwrap_or("").to_string();
                    match write_text_file(&name, &kind, &text) {
                        Ok(path) => match open_in_notepad(&path) {
                            Ok(_) => self.set_msg(
                                format!("opened in Notepad: {} ({} bytes, read only — edits are not uploaded)", path.display(), text.len()),
                                false,
                            ),
                            Err(e) => self.set_msg(e, true),
                        },
                        Err(e) => self.set_msg(e, true),
                    }
                }
                Ok(v) => self.set_msg(format!("read '{}' failed: {}", name, err_text(&v)), true),
                Err(e) => self.set_msg(format!("read '{name}' failed: {e}"), true),
            },
        }
    }

    fn absorb_list(&mut self, folder: &str, scan: bool, v: &Value) {
        let parent_path = self.folders.get(folder).map(|f| f.path.clone()).unwrap_or_default();
        // update the root folder name with the one the server reports
        if let Some(fv) = v.get("folder") {
            if let Some(nm) = fv.get("name").and_then(Value::as_str) {
                if let Some(f) = self.folders.get_mut(folder) {
                    f.name = nm.to_string();
                }
            }
        }
        let entries: Vec<Entry> = v
            .get("entries")
            .and_then(|e| serde_json::from_value::<Vec<Entry>>(e.clone()).ok())
            .unwrap_or_default();
        let mut out: Vec<Entry> = Vec::with_capacity(entries.len());
        for mut e in entries {
            e.parent = folder.to_string();
            if e.is_folder() {
                e.path = Entry::join(&parent_path, &e.name);
                self.insert_folder(e.clone());
                if scan {
                    self.scan_folders.push(e.clone());
                    if !self.scan.visited.contains(&e.id) && !self.scan.queue.contains(&e.id) {
                        self.scan.queue.push_back(e.id.clone());
                    }
                }
            } else {
                e.path = parent_path.clone();
                if scan {
                    self.scan_items.push(e.clone());
                }
            }
            out.push(e);
        }
        if scan {
            self.scan.saved_at = None;
        }
        let is_current = self.current.as_deref() == Some(folder);
        if !scan && is_current {
            out.sort_by(|a, b| {
                (if a.is_folder() { 0 } else { 1 }, a.name.to_lowercase()).cmp(&(if b.is_folder() { 0 } else { 1 }, b.name.to_lowercase()))
            });
            self.entries = out;
            self.data_version += 1;
            self.pool_dirty = true;
        }
    }

    fn insert_folder(&mut self, e: Entry) {
        let parent = e.parent.clone();
        self.folders.insert(e.id.clone(), e.clone());
        let kids = self.children.entry(parent).or_default();
        if !kids.contains(&e.id) {
            let key = e.name.to_lowercase();
            let pos = kids
                .iter()
                .position(|k| {
                    self.folders
                        .get(k)
                        .map(|f| f.name.to_lowercase() > key)
                        .unwrap_or(false)
                })
                .unwrap_or(kids.len());
            kids.insert(pos, e.id.clone());
        }
    }

    // ------------------------------------------------------------ tarama

    fn start_scan(&mut self, fresh: bool) {
        if self.conn != Conn::Ready {
            return;
        }
        if !fresh {
            if let Some(r) = self.resume.take() {
                self.scan.active = true;
                self.scan.done = false;
                self.scan.canceled = false;
                self.scan.stale = false;
                self.scan.partial = false;
                self.scan.queue = r.queue;
                self.scan.visited = r.visited;
                self.scan.folders_done = self.scan.visited.len();
                self.scan.started = Some(Instant::now());
                self.scan.error = None;
                self.scan.saved_at = None;
                self.data_version += 1;
                self.pool_dirty = true;
                self.set_msg(format!("scan resuming ({} folders already scanned)…", self.scan.folders_done), false);
                return;
            }
        }
        self.resume = None;
        let root = self.root_id();
        self.scan = ScanState {
            active: true,
            done: false,
            canceled: false,
            stale: false,
            queue: VecDeque::from(vec![root.clone()]),
            visited: HashSet::new(),
            folders_done: 0,
            started: Some(Instant::now()),
            elapsed: 0.0,
            error: None,
            saved_at: None,
            partial: false,
            dirty: false,
        };
        self.scan_items.clear();
        self.scan_folders.clear();
        if let Some(root_entry) = self.folders.get(&root).cloned() {
            self.scan_folders.push(root_entry);
        }
        self.set_msg("scan started…", false);
    }

    fn cancel_scan(&mut self) {
        if !self.scan.active {
            return;
        }
        self.scan.active = false;
        self.scan.canceled = true;
        self.scan.partial = true;
        self.scan.done = !self.scan_items.is_empty();
        self.resume = Some(Resume { queue: self.scan.queue.clone(), visited: self.scan.visited.clone() });
        self.write_cache(true);
        self.data_version += 1;
        self.pool_dirty = true;
        self.set_msg(
            format!(
                "scan stopped: {} folders, {} items — resume with 'Scan (resume)'",
                self.scan.folders_done,
                self.scan_items.len()
            ),
            false,
        );
    }

    fn finish_scan(&mut self) {
        self.scan.active = false;
        self.scan.done = !self.scan_items.is_empty() || self.scan.folders_done > 0;
        self.scan.elapsed = self.scan.started.map(|s| s.elapsed().as_secs_f64()).unwrap_or(0.0);
        self.data_version += 1;
        self.pool_dirty = true;
        if let Some(e) = self.scan.error.clone() {
            self.set_msg(format!("scan finished with an error: {e}"), true);
        } else {
            self.set_msg(
                format!(
                    "scan finished: {} folders, {} items · {:.1} s",
                    self.scan.folders_done,
                    self.scan_items.len(),
                    self.scan.elapsed
                ),
                false,
            );
        }
        self.scan.partial = false;
        self.write_cache(false);
    }

    fn write_cache(&self, partial: bool) {
        let agent = self.agent();
        if agent.is_empty() || (!partial && !self.scan.done) {
            return;
        }
        let p = cache_file(&agent);
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let mut payload = json!({
            "saved": now_unix(),
            "partial": partial,
            "folders": self.scan_folders,
            "items": self.scan_items,
        });
        if partial {
            payload["queue"] = json!(self.scan.queue.iter().cloned().collect::<Vec<_>>());
            payload["visited"] = json!(self.scan.visited.iter().cloned().collect::<Vec<_>>());
        }
        let tmp = p.with_extension("tmp");
        if std::fs::write(&tmp, serde_json::to_string(&payload).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }

    fn load_cache(&mut self) {
        let agent = self.agent();
        if agent.is_empty() {
            return;
        }
        let p = cache_file(&agent);
        let Ok(text) = std::fs::read_to_string(&p) else { return };
        let Ok(v) = serde_json::from_str::<Value>(&text) else { return };
        let folders: Vec<Entry> = v.get("folders").and_then(|x| serde_json::from_value(x.clone()).ok()).unwrap_or_default();
        let items: Vec<Entry> = v.get("items").and_then(|x| serde_json::from_value(x.clone()).ok()).unwrap_or_default();
        if folders.is_empty() {
            return;
        }
        for f in &folders {
            if f.id != self.root_id() {
                self.insert_folder(f.clone());
            }
        }
        self.scan_folders = folders;
        self.scan_items = items;
        self.scan.done = true;
        self.scan.stale = true;
        let partial = v.get("partial").and_then(Value::as_bool).unwrap_or(false);
        self.scan.partial = partial;
        if partial {
            let queue: VecDeque<String> = v
                .get("queue")
                .and_then(|q| serde_json::from_value::<Vec<String>>(q.clone()).ok())
                .map(VecDeque::from)
                .unwrap_or_default();
            let visited: HashSet<String> = v
                .get("visited")
                .and_then(|q| serde_json::from_value::<Vec<String>>(q.clone()).ok())
                .map(|vv| vv.into_iter().collect())
                .unwrap_or_default();
            self.scan.visited = visited;
            self.scan.queue = queue;
            self.resume = Some(Resume { queue: self.scan.queue.clone(), visited: self.scan.visited.clone() });
            self.scan.folders_done = self.scan.visited.len();
        } else {
            self.scan.folders_done = self.scan_folders.len();
        }
        self.scan.saved_at = v.get("saved").and_then(Value::as_u64).or(Some(now_unix()));
        self.scan.elapsed = 0.0;
        self.data_version += 1;
        self.pool_dirty = true;
        let when = self
            .scan
            .saved_at
            .map(|t| format!("{} min ago", (now_unix().saturating_sub(t)) / 60))
            .unwrap_or_else(|| "?".to_string());
        self.set_msg(
            format!(
                "cache loaded: {} folders, {} items (scan: {when}){}",
                self.scan_folders.len(),
                self.scan_items.len(),
                if self.scan.partial { " — partial, resume with 'Scan (resume)'" } else { "" }
            ),
            false,
        );
    }

    // ------------------------------------------------------------ view / filter

    fn rebuild_pool(&mut self) {
        let use_scan = self.scan.done && self.filter.scope != Scope::Listing;
        if use_scan {
            let mut v: Vec<Entry> = Vec::with_capacity(self.scan_items.len() + self.scan_folders.len());
            v.extend(self.scan_folders.iter().cloned());
            v.extend(self.scan_items.iter().cloned());
            if self.filter.scope == Scope::Subtree {
                let prefix = self
                    .current
                    .as_ref()
                    .and_then(|id| self.folders.get(id))
                    .map(|f| f.path.clone())
                    .unwrap_or_default();
                v.retain(|e| {
                    if e.is_folder() {
                        // includes the root record kept in scan_folders
                        e.path == prefix || e.path.starts_with(&format!("{prefix}/")) || prefix.is_empty()
                    } else {
                        e.path == prefix || e.path.starts_with(&format!("{prefix}/")) || prefix.is_empty()
                    }
                });
            }
            self.pool = v;
        } else {
            self.pool = self.entries.clone();
        }
    }

    fn ensure_view(&mut self) {
        let fp = format!(
            "{:?}|{:?}|{}|{}|{}",
            self.filter,
            self.current,
            self.data_version,
            self.scan.done,
            self.scan.folders_done
        );
        if fp != self.last_filter_fp {
            self.last_filter_fp = fp;
            self.view_dirty = true;
        }
        if self.pool_dirty {
            self.rebuild_pool();
            self.pool_dirty = false;
            self.view_dirty = true;
        }
        if !self.view_dirty {
            return;
        }
        self.compiled = self.filter.compile();
        let agent = self.agent();
        self.view = filter::apply(&self.filter, &self.compiled, &self.pool, &agent);
        self.view_dirty = false;
    }

    fn view_rows(&self) -> &[usize] {
        &self.view
    }

    fn selected_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        for &i in &self.view {
            let e = &self.pool[i];
            if self.selected.contains(&e.id) {
                ids.push(e.id.clone());
            }
        }
        if ids.is_empty() {
            if let Some(cur) = &self.current_row {
                if self.pool.iter().any(|e| &e.id == cur) {
                    ids.push(cur.clone());
                }
            }
        }
        ids
    }

    // ------------------------------------------------------------ eylemler

    fn action_new_folder(&mut self) {
        if self.current.is_none() {
            return;
        }
        self.dialog = Dialog::Mkdir { name: String::new(), fresh: true };
    }

    fn action_rename(&mut self) {
        let ids = self.selected_ids();
        if ids.len() != 1 {
            self.set_msg("select a single row to rename (or click a row)", true);
            return;
        }
        let id = &ids[0];
        if let Some(e) = self.pool.iter().find(|e| &e.id == id) {
            if e.is_folder() && e.is_system_folder() {
                self.set_msg("system folders cannot be renamed", true);
                return;
            }
            self.dialog = Dialog::Rename { id: id.clone(), old: e.name.clone(), name: e.name.clone(), fresh: true };
        }
    }

    fn action_delete(&mut self) {
        let ids = self.selected_ids();
        if ids.is_empty() {
            self.set_msg("nothing selected to delete", true);
            return;
        }
        let mut items = 0usize;
        let mut folders = 0usize;
        for id in &ids {
            if let Some(e) = self.pool.iter().find(|e| &e.id == id) {
                if e.is_folder() {
                    if e.is_system_folder() {
                        self.set_msg(format!("system folder cannot be deleted: {}", e.name), true);
                        return;
                    }
                    folders += 1;
                } else {
                    items += 1;
                }
            }
        }
        self.dialog = Dialog::DeleteConfirm { ids, items, folders };
    }

    fn action_copy(&mut self) {
        let ids = self.selected_ids();
        if ids.is_empty() {
            return;
        }
        let items: Vec<String> = ids
            .iter()
            .filter(|id| self.pool.iter().any(|e| &e.id == *id && e.is_item()))
            .cloned()
            .collect();
        if items.is_empty() {
            self.set_msg("copy works on items only (folders cannot be copied)", true);
            return;
        }
        let default_name = if items.len() == 1 {
            self.pool.iter().find(|e| e.id == items[0]).map(|e| e.name.clone()).unwrap_or_default()
        } else {
            String::new()
        };
        self.dialog = Dialog::CopyDest { ids: items, name: default_name, filter: String::new(), fresh: true };
    }

    fn action_move(&mut self) {
        let ids = self.selected_ids();
        if ids.is_empty() {
            return;
        }
        self.dialog = Dialog::MoveDest { ids, filter: String::new(), fresh: true };
    }

    fn action_info(&mut self) {
        let ids = self.selected_ids();
        if ids.len() != 1 {
            return;
        }
        if let Some(e) = self.pool.iter().find(|e| e.id == ids[0]).cloned() {
            if e.is_folder() && self.scan.done && self.scan.saved_at.is_none() {
                self.dialog = Dialog::Info { e };
            } else {
                self.dialog = Dialog::Info { e };
            }
        }
    }

    /// Download the notecard text / script source of the selected row and open it in Notepad.
    fn action_open_text(&mut self) {
        let ids = self.selected_ids();
        if ids.len() != 1 {
            self.set_msg("select one notecard or script to open in Notepad", true);
            return;
        }
        self.action_open_text_id(ids[0].clone());
    }

    fn action_open_text_id(&mut self, id: String) {
        let Some(e) = self.pool.iter().find(|e| e.id == id).cloned() else {
            self.set_msg("item is not in the current result list", true);
            return;
        };
        if e.is_folder() || (e.type_ != "Notecard" && e.type_ != "LSLText") {
            self.set_msg(format!("Notepad can only open Notecards and scripts (this is {})", e.type_label()), true);
            return;
        }
        self.push_call(
            "readasset",
            json!({ "id": id }),
            Pending::AssetText { name: e.name.clone(), kind: e.type_.clone() },
        );
        self.set_msg(format!("downloading '{}' …", e.name), false);
    }

    fn do_mkdir(&mut self, name: String) {
        let Some(folder) = self.current.clone() else { return };
        let send_folder = if folder == self.root_id() { "root".to_string() } else { folder.clone() };
        self.push_call("mkdir", json!({ "parent": send_folder, "name": name }), Pending::Mkdir { folder, name });
    }

    fn do_rename(&mut self, id: String, new_name: String) {
        self.push_call("rename", json!({ "id": id, "name": new_name }), Pending::Rename { id, new_name });
    }

    fn do_copy(&mut self, ids: Vec<String>, dest: String, dest_name: String, single_name: String) {
        let total = ids.len();
        let single = total == 1 && !single_name.trim().is_empty();
        self.batch = Some(Batch { kind: "copy", total, done: 0, errors: Vec::new(), label: dest_name.clone() });
        for id in ids {
            let item = self.pool.iter().find(|e| e.id == id).map(|e| e.name.clone()).unwrap_or_else(|| id.clone());
            let mut params = json!({ "id": id, "dest": dest });
            if single {
                params["name"] = json!(single_name.trim());
            }
            self.push_call("copy", params, Pending::Copy { dest: dest.clone(), name: single_name.clone(), item });
        }
    }

    fn do_move(&mut self, ids: Vec<String>, dest: String, dest_name: String) {
        self.push_call("move", json!({ "ids": ids, "dest": dest }), Pending::Move { dest, dest_name });
    }

    fn do_delete(&mut self, ids: Vec<String>) {
        self.push_call("delete", json!({ "ids": ids }), Pending::Delete);
    }

    fn do_info_fresh(&mut self, id: String) {
        self.push_call("info", json!({ "id": id }), Pending::Info);
    }

    fn open_folder(&mut self, id: &str) {
        if self.current.as_deref() == Some(id) {
            return;
        }
        self.current = Some(id.to_string());
        self.entries.clear();
        self.selected.clear();
        self.current_row = None;
        self.data_version += 1;
        self.pool_dirty = true;
        self.request_list(id, false);
    }

    fn refresh_current(&mut self) {
        if let Some(c) = self.current.clone() {
            self.request_list(&c, false);
            self.set_msg("refreshing…", false);
        }
    }

    fn export_csv(&mut self) {
        let rows: Vec<&Entry> = self.view.iter().map(|&i| &self.pool[i]).collect();
        if rows.is_empty() {
            self.set_msg("no results to export", true);
            return;
        }
        let default_name = format!("slfm-filter-{}.csv", now_stamp());
        let picked = rfd::FileDialog::new().set_title("Save as CSV").set_file_name(&default_name).add_filter("CSV", &["csv"]).save_file();
        if let Some(path) = picked {
            match filter::export_csv(&path, &rows) {
                Ok(n) => self.set_msg(format!("wrote {n} CSV rows: {}", path.display()), false),
                Err(e) => self.set_msg(format!("could not write CSV: {e}"), true),
            }
        }
    }

    fn tree_rows(&self) -> Vec<(String, usize, bool)> {
        let mut out = Vec::new();
        let root = self.root_id();
        if root.is_empty() {
            return out;
        }
        fn walk(app: &App, id: &str, depth: usize, out: &mut Vec<(String, usize, bool)>) {
            let kids = app.children.get(id);
            let has = kids.map(|k| !k.is_empty()).unwrap_or(false);
            out.push((id.to_string(), depth, has));
            if app.expanded.contains(id) {
                if let Some(kids) = kids {
                    for k in kids {
                        walk(app, k, depth + 1, out);
                    }
                }
            }
        }
        walk(self, &root, 0, &mut out);
        out
    }
}

fn err_text(v: &Value) -> String {
    if let Some(e) = v.get("error").and_then(Value::as_str) {
        return e.to_string();
    }
    if let Some(errs) = v.get("errors").and_then(Value::as_array) {
        return errs.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; ");
    }
    "unknown error".to_string()
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn now_stamp() -> String {
    chrono::Local::now().format("%Y%m%d-%H%M%S").to_string()
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let cand = [
        ("segoe", r"C:\Windows\Fonts\segoeui.ttf"),
        ("segoe", r"C:\Windows\Fonts\arial.ttf"),
    ];
    for (name, path) in cand {
        if fonts.font_data.contains_key(name) {
            break;
        }
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert(name.to_string(), Arc::new(egui::FontData::from_owned(bytes)));
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, name.to_string());
            break;
        }
    }
    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\consola.ttf") {
        fonts.font_data.insert("consola".to_string(), Arc::new(egui::FontData::from_owned(bytes)));
        fonts.families.entry(egui::FontFamily::Monospace).or_default().insert(0, "consola".to_string());
    }
    ctx.set_fonts(fonts);
}

// ---------------------------------------------------------------- eframe::App

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let ctx = &ctx;
        self.poll_events();

        if self.screen == Screen::Login {
            self.ui_login(ui);
            self.ui_dialogs(ctx);
        } else {
        self.pump();
        self.ensure_view();

        // keyboard shortcuts
        if matches!(self.dialog, Dialog::None) {
            let (f5, f2, del, ctrl_f, f4) = ctx.input(|i| {
                (
                    i.key_pressed(egui::Key::F5),
                    i.key_pressed(egui::Key::F2),
                    i.key_pressed(egui::Key::Delete),
                    i.modifiers.command && i.key_pressed(egui::Key::F),
                    i.key_pressed(egui::Key::F4),
                )
            });
            if f5 {
                self.refresh_current();
            }
            if f2 {
                self.action_rename();
            }
            if del && !ctx.egui_wants_keyboard_input() {
                self.action_delete();
            }
            if ctrl_f {
                self.search_focus = true;
            }
            if f4 {
                self.action_open_text();
            }
        }

        self.ui_top(ui);
        self.ui_status(ui);
        if self.show_tree {
            self.ui_tree(ui);
        }
        self.ui_filters(ui);
        self.ui_center(ui);
        self.ui_dialogs(ctx);
        }

        // screenshot mode (used for verification)
        if self.shot.is_some() {
            let ready_shot = {
                let sh = self.shot.as_ref().unwrap();
                let timing_ok = self.started.elapsed() > Duration::from_millis(1200);
                !sh.requested
                    && timing_ok
                    && (self.screen == Screen::Login || (self.conn == Conn::Ready && !self.entries.is_empty()))
            };
            if ready_shot {
                let sh = self.shot.as_ref().unwrap();
                let path = sh.path.clone();
                let done = Arc::clone(&sh.done);
                let ctx2 = ctx.clone();
                ctx.request_screenshot(move |img| {
                    let [w, h] = img.resolution();
                    let raw = img.as_raw().to_vec();
                    let _ = image::save_buffer(&path, &raw, w as u32, h as u32, image::ColorType::Rgba8);
                    done.store(true, Ordering::SeqCst);
                    ctx2.request_repaint();
                });
                if let Some(s) = &mut self.shot {
                    s.requested = true;
                }
            }
            let done = self.shot.as_ref().unwrap().done.load(Ordering::SeqCst);
            if done {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }

        // repaint scheduling
        if self.conn == Conn::Connecting || self.pending.is_some() || self.scan.active || !self.queue.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(60));
        }
    }
}

// ---------------------------------------------------------------- UI pieces

impl App {
    /// Login screen: pick a saved account or type the avatar name / password / grid URI.
    fn ui_login(&mut self, ui: &mut egui::Ui) {
        let mut submit = false;
        egui::CentralPanel::default().show(ui, |ui| {
            ui.add_space((ui.available_height() * 0.07).clamp(8.0, 80.0));
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new("SLFM Desktop").strong().size(28.0));
                ui.label(
                    egui::RichText::new("Second Life / OpenSim inventory manager — sign in to an avatar")
                        .color(egui::Color32::from_gray(150)),
                );
            });
            ui.add_space(16.0);
            let form_w = 520.0;
            let pad = ((ui.available_width() - form_w) / 2.0).max(0.0);
            ui.horizontal(|ui| {
                ui.add_space(pad);
                ui.vertical(|ui| {
                    ui.set_width(form_w);
                    egui::Frame::group(ui.style()).inner_margin(14.0).show(ui, |ui| {
                        ui.set_width(form_w - 28.0);
                        if !self.login.accounts.is_empty() {
                            ui.label(egui::RichText::new("Saved accounts").strong());
                            ui.add_space(2.0);
                            let accounts = self.login.accounts.clone();
                            for (i, a) in accounts.iter().enumerate() {
                                let label = format!("👤 {}   ·   {}", a.user, grid_short(&a.uri));
                                let resp = ui
                                    .selectable_label(self.login.sel == Some(i), label)
                                    .on_hover_text(a.uri.clone());
                                if resp.clicked() {
                                    self.login.sel = Some(i);
                                    self.login.user = a.user.clone();
                                    self.login.uri = a.uri.clone();
                                    self.login.pass = a.pass.clone();
                                    self.login.remember = !a.pass.is_empty();
                                    self.login.error = None;
                                }
                            }
                            ui.add_space(6.0);
                            ui.separator();
                            ui.add_space(4.0);
                        }
                        ui.horizontal(|ui| {
                            ui.add_sized([110.0, 20.0], egui::Label::new("Avatar name"));
                            let r = ui.add(
                                egui::TextEdit::singleline(&mut self.login.user)
                                    .hint_text("First Last")
                                    .desired_width(330.0),
                            );
                            if self.login.fresh {
                                r.request_focus();
                                self.login.fresh = false;
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.add_sized([110.0, 20.0], egui::Label::new("Password"));
                            let r = ui.add(
                                egui::TextEdit::singleline(&mut self.login.pass)
                                    .password(true)
                                    .desired_width(330.0),
                            );
                            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                submit = true;
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.add_sized([110.0, 20.0], egui::Label::new("Grid address"));
                            ui.add(
                                egui::TextEdit::singleline(&mut self.login.uri)
                                    .hint_text(SL_LOGIN_URI)
                                    .desired_width(330.0),
                            )
                            .on_hover_text("SL: https://login.agni.lindenlab.com/cgi-bin/login.cgi\nOpenSim: http://<host>:9000/");
                        });
                        ui.horizontal(|ui| {
                            ui.add_space(110.0);
                            if ui.small_button("Second Life").clicked() {
                                self.login.uri = SL_LOGIN_URI.to_string();
                            }
                            if ui.small_button("OpenSim").clicked() {
                                self.login.uri = OPENSIM_LOGIN_URI.to_string();
                            }
                        });
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut self.login.remember, "Remember this account");
                            ui.label(
                                egui::RichText::new("(saved in accounts.json; unchecked = session.json only)")
                                    .small()
                                    .color(egui::Color32::from_gray(130)),
                            );
                        });
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            let busy = self.conn == Conn::Connecting;
                            let filled = !self.login.user.trim().is_empty()
                                && !self.login.pass.is_empty()
                                && !self.login.uri.trim().is_empty();
                            if ui.add_enabled(!busy && filled, egui::Button::new("➜  Connect")).clicked() {
                                submit = true;
                            }
                            if busy {
                                ui.spinner();
                                ui.label("logging in… (can take up to a minute)");
                            }
                        });
                        if let Some(err) = &self.login.error {
                            ui.add_space(4.0);
                            ui.add(egui::Label::new(
                                egui::RichText::new(format!("⚠ {err}")).color(egui::Color32::from_rgb(240, 120, 110)),
                            ).wrap());
                        }
                    });
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new(format!("Account list and credential files: {}", bridge::creds_dir().display()))
                            .small()
                            .color(egui::Color32::from_gray(130)),
                    );
                });
            });
        });
        if submit {
            self.login_submit();
        }
    }

    fn ui_top(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("top").show(ui, |ui| {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("SLFM Desktop").strong().size(15.0));
                let (col, txt) = match self.conn {
                    Conn::Ready => (egui::Color32::from_rgb(90, 200, 120), "connected"),
                    Conn::Connecting => (egui::Color32::from_rgb(230, 190, 60), "connecting…"),
                    Conn::Failed => (egui::Color32::from_rgb(230, 90, 90), "error"),
                    Conn::Idle => (egui::Color32::GRAY, "closed"),
                };
                ui.colored_label(col, format!("● {txt}"));
                if let Some(info) = &self.info {
                    ui.label(egui::RichText::new(format!("{} · {}", info.name, info.uri)).small());
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let theme_btn = ui.button(if self.dark { "☀ light theme" } else { "🌙 dark theme" });
                    if theme_btn.clicked() {
                        self.dark = !self.dark;
                        ui.ctx().set_theme(if self.dark { egui::ThemePreference::Dark } else { egui::ThemePreference::Light });
                    }
                    if ui.add_enabled(self.conn != Conn::Connecting, egui::Button::new("⟳ Reconnect")).clicked() {
                        self.connect();
                    }
                    if ui
                        .button("⇄ Account")
                        .on_hover_text("log out and sign in as another avatar")
                        .clicked()
                    {
                        self.action_logout();
                    }
                    ui.label(egui::RichText::new("identity:").small());
                });
            });

            ui.horizontal(|ui| {
                // arama
                ui.label("🔍");
                let edit = egui::TextEdit::singleline(&mut self.filter.query)
                    .id(egui::Id::unique("search"))
                    .hint_text("Quick search: name, description, creator… (Ctrl+F)")
                    .desired_width(300.0);
                let r = ui.add(edit);
                if self.search_focus {
                    r.request_focus();
                    self.search_focus = false;
                }
                if r.changed() {
                    self.view_dirty = true;
                }
                ui.separator();
                if !self.scan.active {
                    if self.resume.is_some() {
                        let label = format!("⤓ Scan (resume: {} folders)", self.scan.visited.len().max(self.scan.folders_done));
                        if ui.add_enabled(self.conn == Conn::Ready, egui::Button::new(label)).clicked() {
                            self.start_scan(false);
                        }
                        if ui.add_enabled(self.conn == Conn::Ready, egui::Button::new("restart")).clicked() {
                            self.start_scan(true);
                        }
                    } else if ui.add_enabled(self.conn == Conn::Ready, egui::Button::new("⤓ Scan (whole inventory)")).clicked() {
                        self.start_scan(true);
                    }
                } else if ui.button("■ Stop").clicked() {
                    self.cancel_scan();
                }
                if ui.add_enabled(self.conn == Conn::Ready, egui::Button::new("Refresh (F5)")).clicked() {
                    self.refresh_current();
                }
                ui.checkbox(&mut self.show_tree, "Tree");
                ui.checkbox(&mut self.auto_scan, "Scan on connect");

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let n_sel = self.selected.len();
                    let n_view = self.view.len();
                    ui.label(egui::RichText::new(format!("{n_view} results · {n_sel} selected")).small().color(egui::Color32::from_gray(160)));
                });
            });

            ui.horizontal(|ui| {
                let ready = self.conn == Conn::Ready;
                let has_sel = !self.selected.is_empty() || self.current_row.is_some();
                if ui.add_enabled(ready, egui::Button::new("＋ New folder")).clicked() {
                    self.action_new_folder();
                }
                if ui.add_enabled(ready && has_sel, egui::Button::new("Rename (F2)")).clicked() {
                    self.action_rename();
                }
                if ui.add_enabled(ready && has_sel, egui::Button::new("Copy →")).clicked() {
                    self.action_copy();
                }
                if ui.add_enabled(ready && has_sel, egui::Button::new("Move →")).clicked() {
                    self.action_move();
                }
                if ui.add_enabled(ready && has_sel, egui::Button::new("Delete")).clicked() {
                    self.action_delete();
                }
                if ui.add_enabled(ready && has_sel, egui::Button::new("Info")).clicked() {
                    self.action_info();
                }
                let one_text = {
                    let ids = self.selected_ids();
                    ids.len() == 1
                        && self
                            .pool
                            .iter()
                            .any(|e| e.id == ids[0] && (e.type_ == "Notecard" || e.type_ == "LSLText"))
                };
                if ui
                    .add_enabled(ready && one_text, egui::Button::new("📝 Open in Notepad (F4)"))
                    .on_hover_text(
                        "download the notecard text or script source and open it in Notepad\n(read only — nothing is uploaded back to the grid)",
                    )
                    .clicked()
                {
                    self.action_open_text();
                }
                ui.separator();
                if ui.add_enabled(!self.view.is_empty(), egui::Button::new("⤒ Export CSV…")).clicked() {
                    self.export_csv();
                }
                if has_sel && ui.button("Clear selection").clicked() {
                    self.selected.clear();
                }
            });
            ui.add_space(2.0);
        });
    }

    fn ui_status(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                let (col, txt) = if self.msg_err {
                    (egui::Color32::from_rgb(240, 120, 110), self.msg.clone())
                } else {
                    (egui::Color32::from_rgb(120, 200, 140), self.msg.clone())
                };
                ui.colored_label(col, txt);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let scope_note = match self.filter.scope {
                        Scope::Listing => "source: this folder's listing".to_string(),
                        _ => {
                            if self.scan.done {
                                let when = if let Some(t) = self.scan.saved_at {
                                    format!("cache {}", (now_unix().saturating_sub(t)) / 60)
                                } else {
                                    format!("scan {:.0} s", self.scan.elapsed)
                                };
                                format!(
                                    "source: {} folders / {} items ({when}){}{}",
                                    self.scan.folders_done,
                                    self.scan_items.len(),
                                    if self.scan.partial { " · partial" } else { "" },
                                    if self.scan.dirty { " · STALE, rescan" } else { "" }
                                )
                            } else if self.scan.active {
                                format!("scanning: {} folders, {} items…", self.scan.folders_done, self.scan_items.len())
                            } else {
                                "source: no scan — press 'Scan'".to_string()
                            }
                        }
                    };
                    ui.label(egui::RichText::new(scope_note).small().color(egui::Color32::from_gray(150)));
                    ui.separator();
                    ui.label(egui::RichText::new(format!("{}/{}", self.view.len(), self.pool.len())).small());
                });
            });
        });
    }

    fn ui_tree(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("tree").resizable(true).default_size(280.0).size_range(180.0..=560.0).show(ui, |ui| {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Folders").strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("root").clicked() {
                        let r = self.root_id();
                        if !r.is_empty() {
                            self.open_folder(&r);
                        }
                    }
                });
            });
            ui.separator();
            let rows = self.tree_rows();
            let cur = self.current.clone();
            egui::ScrollArea::both().auto_shrink([false, false]).id_salt("tree_scroll").show(ui, |ui| {
                for (id, depth, has_kids) in rows {
                    ui.horizontal(|ui| {
                        ui.add_space(depth as f32 * 12.0);
                        if has_kids {
                            let expanded = self.expanded.contains(&id);
                            if ui.small_button(if expanded { "▾" } else { "▸" }).clicked() {
                                if expanded {
                                    self.expanded.remove(&id);
                                } else {
                                    self.expanded.insert(id.clone());
                                }
                            }
                        } else {
                            ui.add_space(22.0);
                        }
                        let name = self.folder_name(&id);
                        let is_sel = cur.as_deref() == Some(id.as_str());
                        let label = ui.selectable_label(is_sel, name);
                        if label.clicked() {
                            self.open_folder(&id);
                        }
                        if label.double_clicked() && has_kids {
                            if self.expanded.contains(&id) {
                                self.expanded.remove(&id);
                            } else {
                                self.expanded.insert(id.clone());
                            }
                        }
                    });
                }
            });
        });
    }

    fn ui_filters(&mut self, ui: &mut egui::Ui) {
        egui::Panel::right("filters").resizable(true).default_size(330.0).size_range(240.0..=560.0).show(ui, |ui| {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Advanced filter").strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("clear").clicked() {
                        self.filter.reset();
                        self.view_dirty = true;
                    }
                });
            });
            ui.separator();
            egui::ScrollArea::vertical().auto_shrink([false, false]).id_salt("filters_scroll").show(ui, |ui| {
                // presets
                egui::ComboBox::from_id_salt("preset")
                    .width(ui.available_width())
                    .selected_text("Apply preset…")
                    .show_ui(ui, |ui| {
                        for (i, n) in PRESET_NAMES.iter().enumerate() {
                            if ui.selectable_label(false, *n).clicked() {
                                self.filter.apply_preset(i);
                                self.view_dirty = true;
                            }
                        }
                    });

                ui.add_space(6.0);
                ui.label(egui::RichText::new("TEXT").small().strong());
                let te = ui.add(egui::TextEdit::singleline(&mut self.filter.query).hint_text("search word(s)").desired_width(f32::INFINITY));
                if te.changed() {
                    self.view_dirty = true;
                }
                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(&mut self.filter.f_name, "Name");
                    ui.checkbox(&mut self.filter.f_desc, "Description");
                    ui.checkbox(&mut self.filter.f_creator, "Creator");
                    ui.checkbox(&mut self.filter.f_uuid, "UUID");
                    ui.checkbox(&mut self.filter.f_path, "Path");
                });
                egui::ComboBox::from_id_salt("mode")
                    .width(ui.available_width())
                    .selected_text(self.filter.mode.label())
                    .show_ui(ui, |ui| {
                        for m in MatchMode::all() {
                            ui.selectable_value(&mut self.filter.mode, m, m.label());
                        }
                    });
                ui.checkbox(&mut self.filter.case_sensitive, "Case sensitive");
                if let Some(err) = &self.compiled.error {
                    ui.colored_label(egui::Color32::from_rgb(240, 120, 110), err);
                }

                ui.add_space(6.0);
                ui.label(egui::RichText::new("SCOPE").small().strong());
                egui::ComboBox::from_id_salt("scope")
                    .width(ui.available_width())
                    .selected_text(self.filter.scope.label())
                    .show_ui(ui, |ui| {
                        for s in Scope::all() {
                            ui.selectable_value(&mut self.filter.scope, s, s.label());
                        }
                    });
                if self.filter.scope != Scope::Listing {
                    if self.scan.done {
                        ui.label(
                            egui::RichText::new(format!(
                                "{} folders, {} items scanned{}",
                                self.scan.folders_done,
                                self.scan_items.len(),
                                if self.filter.scope == Scope::Subtree {
                                    format!(" · subtree: {}", self.current_path())
                                } else {
                                    String::new()
                                }
                            ))
                            .small()
                            .color(egui::Color32::from_gray(150)),
                        );
                    } else if self.scan.active {
                        ui.label(
                            egui::RichText::new(format!(
                                "scanning… {} folders / {} items",
                                self.scan.folders_done,
                                self.scan_items.len()
                            ))
                            .small()
                            .color(egui::Color32::from_rgb(230, 190, 60)),
                        );
                    } else {
                        ui.colored_label(
                            egui::Color32::from_rgb(230, 190, 60),
                            "This scope needs a scan — showing the current folder listing instead.",
                        );
                    }
                }

                ui.add_space(6.0);
                ui.label(egui::RichText::new("TYPE").small().strong());
                egui::ComboBox::from_id_salt("kind")
                    .width(ui.available_width())
                    .selected_text(self.filter.kind.label())
                    .show_ui(ui, |ui| {
                        for k in KindFilter::all() {
                            ui.selectable_value(&mut self.filter.kind, k, k.label());
                        }
                    });
                let mut tchoices: Vec<String> = SL_TYPES.iter().map(|s| s.to_string()).collect();
                for e in &self.pool {
                    if e.is_item() && !e.type_.is_empty() && !tchoices.contains(&e.type_) {
                        tchoices.push(e.type_.clone());
                    }
                }
                egui::CollapsingHeader::new(format!("Type list ({} selected)", self.filter.types.len()))
                    .id_salt("types_hdr")
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if ui.small_button("none").clicked() {
                                self.filter.types.clear();
                                self.view_dirty = true;
                            }
                        });
                        egui::ScrollArea::vertical().max_height(190.0).id_salt("types_scroll").show(ui, |ui| {
                            for t in &tchoices {
                                let mut on = self.filter.types.contains(t);
                                if ui.checkbox(&mut on, t).changed() {
                                    if on {
                                        self.filter.types.insert(t.clone());
                                    } else {
                                        self.filter.types.remove(t);
                                    }
                                    self.view_dirty = true;
                                }
                            }
                        });
                    });

                ui.add_space(6.0);
                ui.label(egui::RichText::new("PERMISSIONS (items)").small().strong());
                ui.horizontal(|ui| {
                    ui.label("Copy C");
                    egui::ComboBox::from_id_salt("reqc").width(90.0).selected_text(self.filter.req_c.label()).show_ui(ui, |ui| {
                        for t in Tri::all() {
                            ui.selectable_value(&mut self.filter.req_c, t, t.label());
                        }
                    });
                    ui.label("Mod M");
                    egui::ComboBox::from_id_salt("reqm").width(90.0).selected_text(self.filter.req_m.label()).show_ui(ui, |ui| {
                        for t in Tri::all() {
                            ui.selectable_value(&mut self.filter.req_m, t, t.label());
                        }
                    });
                });
                ui.horizontal(|ui| {
                    ui.label("Transfer T");
                    egui::ComboBox::from_id_salt("reqt").width(90.0).selected_text(self.filter.req_t.label()).show_ui(ui, |ui| {
                        for t in Tri::all() {
                            ui.selectable_value(&mut self.filter.req_t, t, t.label());
                        }
                    });
                    if ui.small_button("CMT").clicked() {
                        self.filter.req_c = Tri::Yes;
                        self.filter.req_m = Tri::Yes;
                        self.filter.req_t = Tri::Yes;
                    }
                    if ui.small_button("no-copy").clicked() {
                        self.filter.req_c = Tri::No;
                    }
                    if ui.small_button("reset").clicked() {
                        self.filter.req_c = Tri::Any;
                        self.filter.req_m = Tri::Any;
                        self.filter.req_t = Tri::Any;
                    }
                });

                ui.add_space(6.0);
                ui.label(egui::RichText::new("SALE").small().strong());
                egui::ComboBox::from_id_salt("sale")
                    .width(ui.available_width())
                    .selected_text(self.filter.sale.label())
                    .show_ui(ui, |ui| {
                        for s in SaleFilter::all() {
                            ui.selectable_value(&mut self.filter.sale, s, s.label());
                        }
                    });
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.filter.price_enabled, "Price");
                    ui.add_enabled(self.filter.price_enabled, egui::DragValue::new(&mut self.filter.price_min).prefix("min L$ ").range(0..=9_999_999));
                    ui.add_enabled(
                        self.filter.price_enabled,
                        egui::DragValue::new(&mut self.filter.price_max).prefix("max L$ ").range(0..=9_999_999).speed(1.0),
                    );
                });
                ui.label(egui::RichText::new("max 0 = unlimited · for-sale items only").small().color(egui::Color32::from_gray(140)));

                ui.add_space(6.0);
                ui.label(egui::RichText::new("DATE (created)").small().strong());
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.filter.date_from).hint_text("from YYYY-MM-DD").desired_width(130.0));
                    ui.label("→");
                    ui.add(egui::TextEdit::singleline(&mut self.filter.date_to).hint_text("to YYYY-MM-DD").desired_width(130.0));
                });
                ui.horizontal(|ui| {
                    if ui.small_button("7 days").clicked() {
                        self.filter.date_from = filter::days_ago(7);
                    }
                    if ui.small_button("30 days").clicked() {
                        self.filter.date_from = filter::days_ago(30);
                    }
                    if ui.small_button("1 year").clicked() {
                        self.filter.date_from = filter::days_ago(365);
                    }
                    if ui.small_button("clear").clicked() {
                        self.filter.date_from.clear();
                        self.filter.date_to.clear();
                    }
                });

                ui.add_space(6.0);
                ui.label(egui::RichText::new("OTHER").small().strong());
                ui.checkbox(&mut self.filter.flags_nonzero, "flags ≠ 0");
                ui.checkbox(&mut self.filter.asset_empty, "empty asset UUID (objects)");
                ui.checkbox(&mut self.filter.creator_me, "created by me only");
                ui.horizontal(|ui| {
                    ui.label("description:");
                    egui::ComboBox::from_id_salt("descp").width(95.0).selected_text(self.filter.desc_present.label()).show_ui(ui, |ui| {
                        for t in Tri::all() {
                            ui.selectable_value(&mut self.filter.desc_present, t, t.label());
                        }
                    });
                });
                ui.horizontal(|ui| {
                    ui.label("creator UUID:");
                    ui.add(egui::TextEdit::singleline(&mut self.filter.creator_text).desired_width(160.0));
                });
                ui.checkbox(&mut self.filter.hide_system_folders, "hide system folders");

                ui.add_space(6.0);
                ui.label(egui::RichText::new("SORTING").small().strong());
                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt("sort").width(150.0).selected_text(self.filter.sort.label()).show_ui(ui, |ui| {
                        for s in SortKey::all() {
                            ui.selectable_value(&mut self.filter.sort, s, s.label());
                        }
                    });
                    ui.checkbox(&mut self.filter.sort_desc, "↓ descending");
                });
                ui.checkbox(&mut self.filter.folders_first, "folders first");
                ui.add_space(10.0);
            });
        });
    }

    fn ui_center(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            if self.conn != Conn::Ready {
                ui.centered_and_justified(|ui| {
                    if let Some(e) = &self.error {
                        ui.colored_label(egui::Color32::from_rgb(240, 120, 110), format!("Could not connect:\n{e}"));
                    } else {
                        ui.spinner();
                    }
                });
                return;
            }
            // title row: current folder + scope + scan warnings
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(self.current_path()).strong().size(14.5));
                if self.filter.scope != Scope::Listing && !self.scan.done && !self.scan.active {
                    ui.colored_label(
                        egui::Color32::from_rgb(230, 190, 60),
                        "⚠ whole-inventory filters need 'Scan' — filtering this folder's listing right now",
                    );
                }
                if self.scan.done && self.scan.dirty {
                    ui.colored_label(egui::Color32::from_rgb(230, 190, 60), "⚠ scan is stale (inventory changed) — press 'Scan' to refresh");
                } else if self.scan.done && self.scan.saved_at.is_some() && !self.scan.partial {
                    let dk = now_unix().saturating_sub(self.scan.saved_at.unwrap_or(0)) / 60;
                    ui.label(
                        egui::RichText::new(format!("from cache ({dk} min ago) — press 'Scan' to refresh"))
                            .small()
                            .color(egui::Color32::from_gray(140)),
                    );
                }
            });
            ui.separator();

            let view = self.view.clone();
            if view.is_empty() {
                ui.add_space(20.0);
                ui.label(
                    egui::RichText::new(if self.pool.is_empty() {
                        "This folder is empty."
                    } else {
                        "No entries match the filter."
                    })
                    .color(egui::Color32::from_gray(150)),
                );
                return;
            }

            let row_h = 20.0;
            let mut toggle: Option<String> = None;
            let mut click_row: Option<String> = None;
            let mut dbl_click: Option<String> = None;
            TableBuilder::new(ui)
                .id_salt("main_table")
                .striped(true)
                .sense(egui::Sense::click())
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                .column(Column::exact(24.0))
                .column(Column::remainder().at_least(240.0).clip(true))
                .column(Column::exact(88.0))
                .column(Column::exact(38.0))
                .column(Column::exact(96.0))
                .column(Column::exact(74.0))
                .column(Column::initial(170.0).at_least(90.0).clip(true).resizable(true))
                .header(22.0, |mut h| {
                    h.col(|ui| {
                        let all = view.iter().all(|&i| self.selected.contains(&self.pool[i].id));
                        let mut all2 = all;
                        if ui.checkbox(&mut all2, "").changed() {
                            if all2 {
                                for &i in &view {
                                    toggle = Some(format!("+{}", self.pool[i].id));
                                }
                            }
                        }
                    });
                    h.col(|ui| {
                        ui.strong("Name");
                    });
                    h.col(|ui| {
                        ui.strong("Type");
                    });
                    h.col(|ui| {
                        ui.strong("Perms");
                    });
                    h.col(|ui| {
                        ui.strong("Sale");
                    });
                    h.col(|ui| {
                        ui.strong("Date");
                    });
                    h.col(|ui| {
                        ui.strong("Folder path");
                    });
                })
                .body(|body| {
                    body.rows(row_h, view.len(), |mut row| {
                        let idx = row.index();
                        let e: Entry = self.pool[view[idx]].clone();
                        let is_sel = self.selected.contains(&e.id);
                        let is_cur = self.current_row.as_deref() == Some(e.id.as_str());
                        row.set_selected(is_sel || is_cur);
                        row.col(|ui| {
                            let mut on = is_sel;
                            if ui.checkbox(&mut on, "").changed() {
                                if on {
                                    self.selected.insert(e.id.clone());
                                } else {
                                    self.selected.remove(&e.id);
                                }
                            }
                        });
                        row.col(|ui| {
                            let txt = if e.is_folder() { format!("[{}]", e.name) } else { e.name.clone() };
                            let r = ui.selectable_label(false, txt).on_hover_text(format!("{}\n{}\n{}", e.name, e.type_label(), e.path));
                            if r.clicked() {
                                click_row = Some(e.id.clone());
                            }
                            if r.double_clicked() {
                                dbl_click = Some(e.id.clone());
                            }
                        });
                        row.col(|ui| {
                            ui.label(e.type_label());
                        });
                        row.col(|ui| {
                            ui.label(egui::RichText::new(e.perms.clone()).monospace());
                        });
                        row.col(|ui| {
                            ui.label(e.sale_label());
                        });
                        row.col(|ui| {
                            ui.label(egui::RichText::new(e.created_short()).small());
                        });
                        row.col(|ui| {
                            ui.label(egui::RichText::new(e.path.clone()).small().color(egui::Color32::from_gray(150)));
                        });
                    });
                });
            if let Some(id) = toggle {
                if let Some(rest) = id.strip_prefix('+') {
                    self.selected.insert(rest.to_string());
                }
            }
            if let Some(id) = click_row {
                self.selected.clear();
                self.selected.insert(id.clone());
                self.current_row = Some(id);
            }
            if let Some(id) = dbl_click {
                let is_folder = self.pool.iter().find(|e| e.id == id).map(|e| e.is_folder()).unwrap_or(false);
                if is_folder {
                    self.open_folder(&id);
                } else {
                    self.current_row = Some(id.clone());
                    self.action_info();
                }
            }
        });
    }

    fn ui_dialogs(&mut self, ctx: &egui::Context) {
        let dialog = std::mem::replace(&mut self.dialog, Dialog::None);
        match dialog {
            Dialog::None => {}
            Dialog::Mkdir { mut name, fresh } => {
                let mut submit = false;
                let mut cancel = false;
                egui::Modal::new(egui::Id::unique("dlg_mkdir")).show(ctx, |ui| {
                    ui.set_width(380.0);
                    ui.heading("New folder");
                    ui.label(egui::RichText::new(format!("Location: {}", self.current_path())).small());
                    let r = ui.add(egui::TextEdit::singleline(&mut name).hint_text("folder name").desired_width(f32::INFINITY));
                    if fresh {
                        r.request_focus();
                    }
                    if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        submit = true;
                    }
                    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        cancel = true;
                    }
                    ui.horizontal(|ui| {
                        if ui.add_enabled(!name.trim().is_empty(), egui::Button::new("Create")).clicked() {
                            submit = true;
                        }
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                    });
                });
                if submit {
                    let n = name.trim().to_string();
                    if !n.is_empty() {
                        self.do_mkdir(n);
                    }
                } else if !cancel {
                    self.dialog = Dialog::Mkdir { name, fresh: false };
                }
            }
            Dialog::Rename { id, old, mut name, fresh } => {
                let mut submit = false;
                let mut cancel = false;
                egui::Modal::new(egui::Id::unique("dlg_rename")).show(ctx, |ui| {
                    ui.set_width(420.0);
                    ui.heading("Rename");
                    ui.label(egui::RichText::new(format!("Current name: {old}")).small());
                    let r = ui.add(egui::TextEdit::singleline(&mut name).desired_width(f32::INFINITY));
                    if fresh {
                        r.request_focus();
                    }
                    if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        submit = true;
                    }
                    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        cancel = true;
                    }
                    ui.horizontal(|ui| {
                        if ui.add_enabled(!name.trim().is_empty() && name.trim() != old, egui::Button::new("Save")).clicked() {
                            submit = true;
                        }
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                    });
                });
                if submit {
                    self.do_rename(id, name.trim().to_string());
                } else if !cancel {
                    self.dialog = Dialog::Rename { id, old, name, fresh: false };
                }
            }
            Dialog::CopyDest { ids, mut name, filter: mut filter_text, fresh } => {
                let mut picked: Option<(String, String)> = None;
                let mut cancel = false;
                let mut keep = true;
                let mut folders: Vec<(String, String, String)> = self
                    .folders
                    .values()
                    .map(|f| (f.id.clone(), if f.path.is_empty() { "/".to_string() } else { f.path.clone() }, f.name.clone()))
                    .collect();
                folders.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()));
                let single = ids.len() == 1;
                egui::Modal::new(egui::Id::unique("dlg_copy")).show(ctx, |ui| {
                    ui.set_width(520.0);
                    ui.heading(format!("Copy {} item(s) — destination folder", ids.len()));
                    if single {
                        ui.horizontal(|ui| {
                            ui.label("New name:");
                            ui.add(egui::TextEdit::singleline(&mut name).desired_width(f32::INFINITY));
                        });
                    }
                    let r = ui.add(egui::TextEdit::singleline(&mut filter_text).hint_text("search destination folder…").desired_width(f32::INFINITY));
                    if fresh {
                        r.request_focus();
                    }
                    egui::ScrollArea::vertical().max_height(300.0).id_salt("copydest_scroll").show(ui, |ui| {
                        let q = filter_text.to_lowercase();
                        let mut shown = 0usize;
                        for (id, path, _n) in &folders {
                            if !q.is_empty() && !path.to_lowercase().contains(&q) {
                                continue;
                            }
                            shown += 1;
                            if shown > 400 {
                                ui.label("… (more results)");
                                break;
                            }
                            if ui.selectable_label(false, path).clicked() {
                                picked = Some((id.clone(), path.clone()));
                            }
                        }
                    });
                    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        cancel = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
                if let Some((dest, path)) = picked {
                    let dest_name = path.rsplit('/').next().unwrap_or(&path).to_string();
                    self.do_copy(ids.clone(), dest, dest_name, name.clone());
                    keep = false;
                }
                if keep && !cancel {
                    self.dialog = Dialog::CopyDest { ids, name, filter: filter_text, fresh: false };
                }
            }
            Dialog::MoveDest { ids, filter: mut filter_text, fresh } => {
                let mut picked: Option<(String, String)> = None;
                let mut cancel = false;
                let mut keep = true;
                let mut folders: Vec<(String, String)> = self
                    .folders
                    .values()
                    .map(|f| (f.id.clone(), if f.path.is_empty() { "/".to_string() } else { f.path.clone() }))
                    .collect();
                folders.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()));
                egui::Modal::new(egui::Id::unique("dlg_move")).show(ctx, |ui| {
                    ui.set_width(520.0);
                    ui.heading(format!("Move {} item(s) — destination folder", ids.len()));
                    let r = ui.add(egui::TextEdit::singleline(&mut filter_text).hint_text("search destination folder…").desired_width(f32::INFINITY));
                    if fresh {
                        r.request_focus();
                    }
                    egui::ScrollArea::vertical().max_height(300.0).id_salt("movedest_scroll").show(ui, |ui| {
                        let q = filter_text.to_lowercase();
                        let mut shown = 0usize;
                        for (id, path) in &folders {
                            if !q.is_empty() && !path.to_lowercase().contains(&q) {
                                continue;
                            }
                            shown += 1;
                            if shown > 400 {
                                ui.label("… (more results)");
                                break;
                            }
                            if ui.selectable_label(false, path).clicked() {
                                picked = Some((id.clone(), path.clone()));
                            }
                        }
                    });
                    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        cancel = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
                if let Some((dest, path)) = picked {
                    let dest_name = path.rsplit('/').next().unwrap_or(&path).to_string();
                    if ids.iter().any(|i| i == &dest) {
                        self.set_msg("a folder cannot be moved into itself", true);
                        self.dialog = Dialog::MoveDest { ids, filter: filter_text, fresh: false };
                        return;
                    }
                    self.do_move(ids.clone(), dest, dest_name);
                    keep = false;
                }
                if keep && !cancel {
                    self.dialog = Dialog::MoveDest { ids, filter: filter_text, fresh: false };
                }
            }
            Dialog::DeleteConfirm { ids, items, folders } => {
                let mut confirm = false;
                let mut cancel = false;
                egui::Modal::new(egui::Id::unique("dlg_delete")).show(ctx, |ui| {
                    ui.set_width(460.0);
                    ui.heading("Delete permanently");
                    if folders > 0 {
                        ui.label(format!(
                            "Delete {items} item(s) and {folders} folder(s)?\nFolders are deleted with their contents (moved to Trash first, then purged)."
                        ));
                    } else {
                        ui.label(format!("Permanently delete {items} item(s)?"));
                    }
                    ui.colored_label(egui::Color32::from_rgb(240, 120, 110), "THIS CANNOT BE UNDONE.");
                    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        cancel = true;
                    }
                    ui.horizontal(|ui| {
                        if ui.button(egui::RichText::new("Yes, delete").color(egui::Color32::from_rgb(255, 170, 160))).clicked() {
                            confirm = true;
                        }
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                    });
                });
                if confirm {
                    self.do_delete(ids);
                } else if !cancel {
                    self.dialog = Dialog::DeleteConfirm { ids, items, folders };
                }
            }
            Dialog::Info { e } => {
                let mut close = false;
                let mut open_text = false;
                let is_text = !e.is_folder() && (e.type_ == "Notecard" || e.type_ == "LSLText");
                egui::Modal::new(egui::Id::unique("dlg_info")).show(ctx, |ui| {
                    ui.set_width(640.0);
                    ui.heading(&e.name);
                    egui::ScrollArea::vertical().max_height(420.0).id_salt("info_scroll").show(ui, |ui| {
                        let mut kv = |k: &str, v: &str| {
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(k).strong().color(egui::Color32::from_gray(160)));
                                ui.add(egui::Label::new(egui::RichText::new(v).monospace()).wrap());
                            });
                        };
                        if e.is_folder() {
                            kv("Folder", "yes");
                            kv("UUID", &e.id);
                            kv("Parent", &e.parent);
                            kv("Type (ftype)", &e.ftype);
                            kv("Path", &e.path);
                            kv("Item count (cache)", &e.desc_count.map(|n| n.to_string()).unwrap_or_else(|| "?".into()));
                        } else {
                            kv("Type", &format!("{} / {}", e.type_, e.inv_type));
                            kv("Permissions (C/M/T)", &e.perms);
                            kv("UUID", &e.id);
                            kv("Folder", &format!("{} ({})", e.path, e.parent));
                            kv("Asset", &e.asset);
                            kv("Creator", &e.creator);
                            kv("Sale", &format!("{} · L$ {}", e.sale_type, e.sale_price.unwrap_or(0)));
                            kv("Flags", &format!("{}", e.flags.unwrap_or(0)));
                            kv("Created", &e.created);
                            ui.separator();
                            ui.label(egui::RichText::new("Description").strong());
                            ui.add(egui::Label::new(if e.desc.is_empty() { "(empty)" } else { &e.desc }).wrap());
                        }
                    });
                    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        close = true;
                    }
                    ui.horizontal(|ui| {
                        if is_text && ui.button("📝 Open in Notepad").clicked() {
                            open_text = true;
                        }
                        if ui.button("Kapat").clicked() {
                            close = true;
                        }
                    });
                });
                if open_text {
                    self.action_open_text_id(e.id.clone());
                    self.dialog = Dialog::Info { e };
                } else if !close {
                    self.dialog = Dialog::Info { e };
                }
            }
            Dialog::Message { title, body } => {
                let mut close = false;
                egui::Modal::new(egui::Id::unique("dlg_msg")).show(ctx, |ui| {
                    ui.set_width(480.0);
                    ui.heading(&title);
                    ui.label(&body);
                    if ui.button("Tamam").clicked() {
                        close = true;
                    }
                });
                if !close {
                    self.dialog = Dialog::Message { title, body };
                }
            }
        }
    }
}
