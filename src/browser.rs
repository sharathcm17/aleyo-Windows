//! Tabs, page events and commands.
//!
//! One WebView draws the whole interface and fills the window. Each web page
//! is a separate WebView stacked above it. Only the interface WebView can send
//! full commands; pages can send the fixed shortcut names in `shortcut`.
use crate::{
    address, bookmarks, engine::{self, Clear, Offer, Progress, Signal, State}, extensions::{self, Extension}, instance, online,
    shield::{self, Extras, Shield},
    torrent::{self, Contents, Torrents},
    turbo::{self, News, Source, Turbo},
    store::{Bookmark, Group, Page, SavedTab, Settings, Store, Visit},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use muda::{ContextMenu, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use std::{cell::Cell, collections::HashSet, path::PathBuf, rc::Rc, sync::mpsc, time::{Duration, Instant, SystemTime, UNIX_EPOCH}};
use tao::{
    event_loop::EventLoopProxy,
    window::{Fullscreen, ProgressBarState, ProgressState, ResizeDirection, Window},
};
use wry::{
    dpi::{LogicalPosition, LogicalSize},
    NewWindowResponse, PageLoadEvent, Rect, WebContext, WebView, WebViewBuilder,
};

const UI: &str = include_str!("../ui/index.html");
const KEYS: &str = include_str!("../ui/keys.js");
const FIND: &str = include_str!("../ui/find.js");
const WATCH: &str = include_str!("../ui/watch.js");
const FIT: &str = include_str!("../ui/fit.js");
/// The address of the page's own icon, or an empty string.
const ICON: &str = "(() => { const all = [...document.querySelectorAll('link[rel~=icon i]')]; \
    const l = all.find((l) => /32|48/.test(l.sizes)) || all[0]; return l ? l.href : ''; })()";
const SLEEP_AFTER: Duration = Duration::from_secs(5 * 60);
const SPLIT_GAP: f64 = 6.0;

pub enum Event {
    Ui(String),
    Shortcut(u64, String),
    Title(u64, String),
    Load(u64, bool, String),
    /// A page in this tab asked for a new window.
    Popup(u64, String),
    /// A link from an extension popup.
    OpenTab(String),
    Blocked(u64),
    /// Class names and ids on a finished page, for hiding ad boxes.
    Seen(u64, String),
    Filters(Box<adblock::Engine>),
    Menu(String),
    ExtensionAdded(Box<Extension>, Result<String, String>),
    Signal(u64, Signal),
    Turbo(News),
    Torrent(torrent::News),
    /// A page asked to open a magnet link.
    Magnet(u64, String),
    /// Fresh cookies to continue a fast download with.
    Continue(u64, String),
    /// An icon address found on a page.
    Icon(u64, String),
    /// `[current, total]` from the find bar's search.
    Found(String),
    Suggestions(String, Vec<String>),
    /// Another start of Aleyo handed over this address. Empty: just show up.
    HandedOver(String),
    Update(String, String),
    /// Whether deleting browsing data worked.
    Cleared(bool),
    /// The Ghostery that comes with Aleyo is unpacked and can be added.
    Bundled(Box<Extension>),
    /// This tab's site was forgotten; show it afresh.
    Forgotten(u64),
    /// Once a minute.
    Tick,
    Quit,
}

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum Command {
    Ready,
    Layout(Insets),
    Key { name: String },
    Go { text: String },
    NewTab { url: String },
    Select { id: u64 },
    Close { id: u64 },
    Move { id: u64, to: usize },
    TabMenu { id: u64 },
    GroupMenu { id: u32 },
    FoldGroup { id: u32 },
    RenameGroup { id: u32, name: String },
    Find { text: String, step: i32 },
    FindClose,
    EditBookmark { url: String, title: String, folder: String },
    ImportBookmarks,
    ControlDownload { id: u64, action: String },
    OpenProfile { name: String },
    TorrentLookUp,
    TorrentStart { files: Vec<usize> },
    TorrentDecline,
    PickTorrent,
    OpenTorrent { id: u64 },
    ChooseDefault,
    PauseShield { on: bool },
    Back,
    Forward,
    Reload,
    ToggleBookmark,
    RemoveBookmark { url: String },
    Suggest { text: String },
    History { text: String },
    Forget { url: String },
    ClearData { history: bool, cookies: bool, cache: bool, hours: u64 },
    ForgetSite,
    PickPicture,
    PrivateWindow,
    ShowDownload { id: u64 },
    Settings { value: Settings },
    PickExtension { folder: bool },
    AcceptExtension,
    DeclineExtension,
    EnableExtension { id: String, on: bool },
    RemoveExtension { id: String },
    OpenPopup { id: String },
    ClosePopup,
    OpenOptions { id: String },
    Minimize,
    Maximize,
    Drag,
    Resize { dir: String },
    Quit,
}

struct Tab {
    id: u64,
    page: Page,
    private: bool,
    loading: bool,
    zoom: f64,
    pinned: bool,
    muted: bool,
    /// Requests stopped on the current page.
    blocked: u32,
    group: Option<u32>,
    icon: Option<String>,
    asleep: bool,
    last_seen: Instant,
    /// None for a start page, or a restored tab that was not opened yet.
    view: Option<WebView>,
}

#[derive(Serialize)]
struct Download {
    id: u64,
    name: String,
    received: i64,
    total: i64,
    state: State,
    /// Bytes a second, and how many connections are receiving.
    speed: f64,
    parts: usize,
    /// Done by the fast engine, which can continue after a failure.
    fast: bool,
    error: Option<String>,
    torrent: bool,
    /// For torrents: upload speed and connected people.
    up: f64,
    peers: usize,
    #[serde(skip)]
    path: PathBuf,
    #[serde(skip)]
    private: bool,
    #[serde(skip)]
    measured: (Instant, i64),
}

impl Download {
    fn new(id: u64, path: PathBuf, private: bool) -> Self {
        let (name, measured) = (String::new(), (Instant::now(), 0));
        Self { id, name, received: 0, total: 0, state: State::Active, speed: 0.0, parts: 0, fast: false, error: None, torrent: false, up: 0.0, peers: 0, path, private, measured }
    }

    fn update(&mut self, path: PathBuf, received: i64, total: i64, state: State) {
        self.name = path.file_name().unwrap_or_default().to_string_lossy().into();
        (self.path, self.received, self.total) = (path, received, total);
        let (since, before) = self.measured;
        let seconds = since.elapsed().as_secs_f64();
        if state != State::Active || self.state != State::Active {
            self.speed = 0.0;
            self.measured = (Instant::now(), received);
        } else if seconds >= 0.5 {
            let now = (received - before).max(0) as f64 / seconds;
            self.speed = if self.speed == 0.0 { now } else { self.speed * 0.6 + now * 0.4 };
            self.measured = (Instant::now(), received);
        }
        self.state = state;
    }
}

/// A torrent the user has not agreed to yet.
#[derive(Serialize)]
struct Asking {
    name: String,
    /// "ask" before any network use, then "looking", then "choose".
    step: &'static str,
    contents: Option<Contents>,
    error: Option<String>,
    private: bool,
    #[serde(skip)]
    magnet: String,
}

/// Space the interface keeps for itself around the page, in logical pixels.
#[derive(Deserialize, Default)]
struct Insets {
    top: f64,
    left: f64,
    right: f64,
    bottom: f64,
    /// Width of the shelf, and where an extension popup starts inside it.
    shelf: f64,
    popup_top: f64,
}

pub struct Browser {
    // Fields drop in order: page views, then the interface, then the window.
    tabs: Vec<Tab>,
    popup: Option<WebView>,
    ui: WebView,
    context: WebContext,
    window: Window,
    proxy: EventLoopProxy<Event>,
    store: Store,
    shield: Rc<Shield>,
    active: u64,
    next_id: u64,
    closed: Vec<Page>,
    /// Sites let through since Aleyo started, because their pages refused ads blocked.
    unblocked: HashSet<String>,
    groups: Vec<Group>,
    /// Two tabs shown side by side.
    split: Option<(u64, u64)>,
    /// The tab whose video or game fills the screen.
    fullscreen: Option<u64>,
    update: Option<(String, String)>,
    profile: String,
    /// A private window: every tab is private and nothing is kept.
    private: bool,
    data: PathBuf,
    lists: mpsc::Sender<Extras>,
    look_up: mpsc::Sender<(&'static str, String)>,
    downloads: Vec<Download>,
    /// None if its threads could not start.
    turbo: Option<Turbo>,
    fast: Rc<Cell<bool>>,
    torrents: Option<Torrents>,
    asking: Option<Asking>,
    insets: Insets,
    /// Unpacked and waiting for the user to accept its permissions.
    pending: Option<Extension>,
    ready: bool,
}

impl Browser {
    /// `profile` is empty for the main one. `data` holds every profile.
    pub fn new(window: Window, proxy: EventLoopProxy<Event>, data: PathBuf, profile: String, private: bool, url: Option<String>) -> wry::Result<Self> {
        let dir = folder(&data, &profile, private);
        let store = if private { Store::private(folder(&data, &profile, false), dir.clone()) } else { Store::open(dir.clone()) };
        let mut context = WebContext::new(Some(dir.join("web")));
        let tx = proxy.clone();
        let ui = builder(&mut context)
            .with_html(UI)
            .with_initialization_script(KEYS)
            .with_ipc_handler(move |m| drop(tx.send_event(Event::Ui(m.into_body()))))
            .with_navigation_handler(|url| !url.starts_with("http"))
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_bounds(full(&window));
        let ui = attach(ui, &window)?;

        let extras = extras(&store.profile.settings);
        let tx = proxy.clone();
        let lists = shield::keep_fresh(store.filters_dir(), extras, move |engine| tx.send_event(Event::Filters(Box::new(engine))).is_ok());
        let tx = proxy.clone();
        let look_up = online::suggestions(move |text, found| tx.send_event(Event::Suggestions(text, found)).is_ok());
        let tx = proxy.clone();
        online::check_for_update(move |version, page| drop(tx.send_event(Event::Update(version, page))));
        let tx = proxy.clone();
        log(instance::listen(&dir, move |url| tx.send_event(Event::HandedOver(url)).is_ok()));
        let tx = proxy.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(60));
            if tx.send_event(Event::Tick).is_err() {
                return;
            }
        });
        let tx = proxy.clone();
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| {
            drop(tx.send_event(Event::Menu(e.id.0)));
        })));
        let p = &store.profile;
        let shield = Rc::new(Shield::new(p.settings.block_ads, p.shield_paused.clone()));
        if let Some(engine) = shield::build(&store.filters_dir(), extras) {
            shield.replace(engine);
        }

        let groups = store.profile.groups.clone();
        let tx = std::sync::Mutex::new(proxy.clone());
        let turbo = Turbo::new(move |news| drop(tx.lock().unwrap().send_event(Event::Turbo(news))));
        let turbo = turbo.inspect_err(|e| eprintln!("fast downloads are off: {e}")).ok();
        let tx = std::sync::Mutex::new(proxy.clone());
        let share = store.profile.settings.share_torrents;
        let torrents = Torrents::new(store.torrents_dir(), share, move |news| drop(tx.lock().unwrap().send_event(Event::Torrent(news))));
        let torrents = torrents.inspect_err(|e| eprintln!("torrents are off: {e}")).ok();
        let fast = Rc::new(Cell::new(store.profile.settings.fast_downloads));
        let mut b = Self {
            tabs: vec![], popup: None, ui, context, window, proxy, store, shield,
            active: 0, next_id: 1, closed: vec![], unblocked: HashSet::new(), downloads: vec![], turbo, fast, torrents, asking: None,
            insets: Insets::default(), pending: None, ready: false,
            groups, split: None, fullscreen: None, update: None, profile, private, data, lists, look_up,
        };
        if b.store.profile.settings.restore {
            for saved in b.store.profile.session.clone() {
                b.add_tab(saved.page, false);
                b.tabs.last_mut().expect("just added").group = saved.group;
            }
            for tab in b.tabs.iter_mut().take(b.store.profile.session_pinned) {
                tab.pinned = true;
            }
            b.active = b.tabs.get(b.store.profile.session_active).map_or(0, |t| t.id);
        }
        if let Some(url) = url.filter(|url| !b.open_torrent_link(url, false)) {
            let url = address::resolve(&url, &b.store.profile.settings.engine);
            b.active = b.add_tab(page(url), false);
        }
        if b.tabs.is_empty() {
            b.add_tab(blank(), false);
        }
        if b.index(b.active).is_none() {
            b.active = b.tabs[0].id;
        }
        b.tidy();
        b.restore_downloads();
        Ok(b)
    }

    pub fn handle(&mut self, event: Event) {
        match event {
            Event::Ui(body) => match serde_json::from_str(&body) {
                Ok(cmd) => self.command(cmd),
                Err(e) => eprintln!("bad command {body}: {e}"),
            },
            Event::Shortcut(id, name) if name == "pane" => self.focus_pane(id),
            Event::Shortcut(id, name) if name.starts_with("watch:") => self.page_refuses(id, &name[6..]),
            Event::Shortcut(id, name) if id == self.active => self.shortcut(&name, true),
            Event::Shortcut(..) => {}
            Event::Title(id, title) => {
                let Some(i) = self.index(id) else { return };
                self.sync_url(i);
                let tab = &mut self.tabs[i];
                tab.page.title = title;
                if !tab.private {
                    self.store.retitle(&tab.page.url, &tab.page.title);
                }
                // Titles arrive early, so ad boxes go before the page has finished.
                self.hide_ads(i, false);
                self.push();
            }
            Event::Load(id, started, url) => {
                let Some(i) = self.index(id) else { return };
                let tab = &mut self.tabs[i];
                tab.loading = started;
                if let (true, Some(view)) = (started, &tab.view) {
                    shield::follow(view, &self.shield, &url);
                }
                if started && tab.page.url != url {
                    tab.page.title.clear();
                }
                if shield::site(&tab.page.url) != shield::site(&url) {
                    tab.icon = None;
                }
                tab.page.url = url;
                if started {
                    tab.blocked = 0;
                }
                self.hide_ads(i, started);
                let tab = &self.tabs[i];
                if !started {
                    if let Some(v) = &tab.view {
                        let (tx, id) = (self.proxy.clone(), tab.id);
                        log(v.evaluate_script_with_callback(ICON, move |found| drop(tx.send_event(Event::Icon(id, found)))));
                    }
                    if !tab.private && tab.page.url.starts_with("http") {
                        self.store.visit(&tab.page.url, &tab.page.title, now());
                    }
                    self.save_session();
                }
                self.push();
            }
            Event::Popup(id, url) => {
                let Some(i) = self.index(id) else { return };
                let (private, group) = (self.tabs[i].private, self.tabs[i].group);
                if self.shield.blocks(&url, &self.tabs[i].page.url, "other") {
                    self.handle(Event::Blocked(id));
                } else {
                    self.open(page(url), private);
                    self.join(self.active, group);
                }
            }
            Event::OpenTab(url) => self.open(page(url), false),
            Event::Blocked(id) => {
                let Some(i) = self.index(id) else { return };
                self.tabs[i].blocked += 1;
                if id == self.active {
                    self.call("showBlocked", json!(self.tabs[i].blocked));
                }
            }
            Event::Seen(id, found) => {
                let Some(tab) = self.index(id).map(|i| &self.tabs[i]) else { return };
                if let (Some(v), Some(js)) = (&tab.view, self.shield.hide_seen(&tab.page.url, &found)) {
                    log(v.evaluate_script(&js));
                }
            }
            Event::Filters(engine) => {
                self.shield.replace(*engine);
                for i in (0..self.tabs.len()).filter(|i| !self.tabs[*i].asleep).collect::<Vec<_>>() {
                    self.hide_ads(i, true);
                    self.hide_ads(i, false);
                }
            }
            Event::Menu(choice) => {
                if let Some((action, id)) = choice.strip_prefix("group.").and_then(|c| c.split_once(':')) {
                    if let Ok(id) = id.parse() {
                        self.group_action(action, id);
                    }
                } else if let Some((action, id)) = choice.split_once(':') {
                    if let Some(i) = id.parse().ok().and_then(|id| self.index(id)) {
                        self.tab_action(action, i);
                    }
                }
            }
            Event::Bundled(ext) => {
                let (tx, dir) = (self.proxy.clone(), ext.dir.clone());
                extensions::add(&self.ui, &dir, move |id| drop(tx.send_event(Event::ExtensionAdded(ext, id))));
            }
            Event::ExtensionAdded(mut ext, result) => {
                match result {
                    Ok(id) => {
                        // Adding the same extension again replaces it.
                        let list = &mut self.store.profile.extensions;
                        for old in list.iter().filter(|e| e.id == id && e.dir != ext.dir) {
                            let _ = std::fs::remove_dir_all(&old.dir);
                        }
                        // An update leaves it switched off if it was.
                        let off = list.iter().any(|e| e.id == id && !e.enabled);
                        list.retain(|e| e.id != id && !(ext.built_in && e.built_in));
                        let name = ext.name.clone();
                        ext.id = id;
                        if off && ext.built_in {
                            ext.enabled = false;
                            log(extensions::set_enabled(&self.ui, &ext.id, false));
                        }
                        list.push(*ext);
                        self.store.save_profile();
                        if off {
                            return self.push();
                        }
                        self.call("notify", json!(format!("{name} is on. Reload open pages to use it there.")));
                    }
                    Err(e) => {
                        let _ = std::fs::remove_dir_all(&ext.dir);
                        self.call("notify", json!(format!("{} could not be added. {e}", ext.name)));
                    }
                }
                self.push();
            }
            Event::Signal(id, signal) => self.signal(id, signal),
            Event::Turbo(news) => self.turbo_news(news),
            Event::Torrent(news) => self.torrent_news(news),
            Event::Magnet(id, link) => {
                // One question at a time, and only from a page in view.
                if self.asking.is_none() && self.visible().contains(&id) {
                    let private = self.index(id).is_some_and(|i| self.tabs[i].private);
                    self.open_torrent_link(&link, private);
                }
            }
            Event::Continue(id, cookies) => {
                if let Some(turbo) = &self.turbo {
                    turbo.resume(id, Some(cookies), self.store.profile.settings.connections);
                }
            }
            Event::Icon(id, found) => {
                let url: String = serde_json::from_str(&found).unwrap_or_default();
                let Some(i) = self.index(id) else { return };
                let tab = &mut self.tabs[i];
                // Small inline icons are fine for a tab but are not worth saving.
                if url.starts_with("https:") && url.len() < 500 {
                    if !tab.private {
                        let icons = &mut self.store.profile.icons;
                        if icons.len() > 1000 {
                            icons.clear();
                        }
                        icons.insert(shield::site(&tab.page.url), url.clone());
                    }
                    tab.icon = Some(url);
                } else if url.starts_with("data:image/") && url.len() < 32_000 {
                    tab.icon = Some(url);
                }
                self.push();
            }
            Event::Found(result) => {
                let count: serde_json::Value = serde_json::from_str(&result).unwrap_or_default();
                self.call("showFound", count);
            }
            Event::Suggestions(text, found) => self.call("showLive", json!({ "text": text, "found": found })),
            Event::HandedOver(url) => {
                if !url.is_empty() && !self.open_torrent_link(&url, false) {
                    let url = address::resolve(&url, &self.store.profile.settings.engine);
                    self.open(page(url), false);
                }
                self.window.set_minimized(false);
                self.window.set_focus();
            }
            Event::Update(version, address) => {
                self.update = Some((version, address));
                self.push();
            }
            Event::Cleared(ok) => self.call("showCleared", json!(ok)),
            Event::Forgotten(id) => {
                if let Some(v) = self.index(id).and_then(|i| self.tabs[i].view.as_ref()) {
                    log(v.reload());
                }
            }
            Event::Tick => {
                self.store.save_history();
                self.sleep_idle_tabs();
            }
            Event::Quit => unreachable!("handled by the event loop"),
        }
    }

    fn command(&mut self, cmd: Command) {
        match cmd {
            Command::Ready => {
                self.ready = true;
                self.add_bundled();
                self.send_picture();
                self.activate(self.active);
            }
            Command::Layout(insets) => {
                self.insets = insets;
                self.place_active();
            }
            Command::Key { name } => self.shortcut(&name, false),
            Command::Go { text } => {
                if text.trim().is_empty() {
                    return;
                }
                let i = self.active_index();
                if self.open_torrent_link(&text, self.tabs[i].private) {
                    return self.push();
                }
                let url = address::resolve(&text, &self.store.profile.settings.engine);
                self.tabs[i].page = page(url.clone());
                self.tabs[i].loading = true;
                if let Some(v) = &self.tabs[i].view {
                    log(v.load_url(&url));
                }
                self.activate(self.active);
            }
            Command::NewTab { url } => {
                self.open(page(url), false);
            }
            Command::Select { id } => self.activate(id),
            Command::Close { id } => self.close(id),
            Command::Move { id, to } => {
                if let Some(i) = self.index(id) {
                    // Pinned tabs stay together at the start.
                    let pinned = self.pinned_count();
                    let to = if self.tabs[i].pinned { to.min(pinned - 1) } else { to.max(pinned) };
                    let tab = self.tabs.remove(i);
                    let to = to.min(self.tabs.len());
                    self.tabs.insert(to, tab);
                    self.regroup(to);
                    self.tidy();
                    self.push();
                }
            }
            Command::GroupMenu { id } => self.show_group_menu(id),
            Command::FoldGroup { id } => {
                if let Some(g) = self.groups.iter_mut().find(|g| g.id == id) {
                    g.folded = !g.folded;
                }
                self.save_session();
                self.push();
            }
            Command::RenameGroup { id, name } => {
                if let Some(g) = self.groups.iter_mut().find(|g| g.id == id && !name.trim().is_empty()) {
                    g.name = name.trim().chars().take(40).collect();
                }
                self.save_session();
                self.push();
            }
            Command::Find { text, step } => {
                let tx = self.proxy.clone();
                let script = format!("({FIND})({}, {step})", json!(text));
                self.with_view(|v| {
                    let tx = tx.clone();
                    v.evaluate_script_with_callback(&script, move |r| drop(tx.send_event(Event::Found(r))))
                });
            }
            Command::FindClose => {
                self.clear_find(self.active);
                self.with_view(|v| v.focus());
            }
            Command::EditBookmark { url, title, folder } => {
                if let Some(b) = self.store.profile.bookmarks.iter_mut().find(|b| b.page.url == url) {
                    b.page.title = title.trim().into();
                    b.folder = folder.trim().into();
                }
                self.store.save_profile();
                self.push();
            }
            Command::ImportBookmarks => {
                let Some(file) = engine::pick("Import bookmarks", Some(("Bookmarks file", &["html", "htm"]))) else { return };
                let message = match std::fs::read(&file) {
                    Ok(bytes) => {
                        let marks = &mut self.store.profile.bookmarks;
                        let mut known: HashSet<String> = marks.iter().map(|b| b.page.url.clone()).collect();
                        let before = marks.len();
                        let found = bookmarks::import(&String::from_utf8_lossy(&bytes));
                        marks.extend(found.into_iter().filter(|b| known.insert(b.page.url.clone())));
                        match marks.len() - before {
                            0 => "No new bookmarks in that file.".into(),
                            1 => "Added 1 bookmark.".into(),
                            n => format!("Added {n} bookmarks."),
                        }
                    }
                    Err(e) => format!("That file could not be read. {e}"),
                };
                self.store.save_profile();
                self.push();
                self.call("notify", json!(message));
            }
            Command::TorrentLookUp => {
                if let (Some(asking), Some(torrents)) = (&mut self.asking, &self.torrents) {
                    (asking.step, asking.error) = ("looking", None);
                    torrents.look_up(&asking.magnet);
                }
                self.push();
            }
            Command::TorrentStart { files } => {
                if let (Some(asking), Some(torrents)) = (&mut self.asking, &self.torrents) {
                    if asking.contents.as_ref().is_some_and(|c| torrents.has(c)) {
                        (asking.step, asking.contents) = ("ask", None);
                        asking.error = Some("This torrent is already in your list.".into());
                    }
                }
                let ready = self.asking.take_if(|a| a.contents.is_some());
                if let (Some(Asking { contents: Some(contents), private, .. }), Some(torrents)) = (ready, &self.torrents) {
                    let id = engine::new_id();
                    let dir = dirs::download_dir().unwrap_or_else(std::env::temp_dir);
                    let mut d = Download::new(id, dir.join(&contents.name), private);
                    (d.torrent, d.name) = (true, contents.name.clone());
                    self.downloads.insert(0, d);
                    torrents.start(id, contents, files, &dir, private);
                }
                self.save_unfinished();
                self.push();
            }
            Command::TorrentDecline => {
                if let Some(torrents) = &self.torrents {
                    torrents.stop_looking();
                }
                self.asking = None;
                self.push();
            }
            Command::PickTorrent => {
                if let Some(file) = engine::pick("Open a torrent file", Some(("Torrent file", &["torrent"]))) {
                    self.ask_about_file(&file, false);
                }
            }
            Command::OpenTorrent { id } => {
                let found = self.downloads.iter().find(|d| d.id == id).map(|d| (d.path.clone(), d.private));
                if let Some((path, private)) = found {
                    self.ask_about_file(&path, private);
                }
            }
            Command::ControlDownload { id, action } => self.control_download(id, &action),
            Command::OpenProfile { name } => {
                let name = profile_name(&name);
                let started = std::env::current_exe()
                    .and_then(|exe| std::process::Command::new(exe).args(["--profile", &name]).spawn());
                log(started.map(drop));
            }
            Command::ChooseDefault => log(engine::choose_default_browser()),
            Command::TabMenu { id } => {
                if let Some(i) = self.index(id) {
                    self.show_tab_menu(i);
                }
            }
            Command::PauseShield { on } => {
                let site = shield::site(&self.tabs[self.active_index()].page.url);
                let mut paused = self.shield.paused.borrow_mut();
                if on { paused.insert(site) } else { paused.remove(&site) };
                self.store.profile.shield_paused = paused.iter().cloned().collect();
                drop(paused);
                self.store.save_profile();
                self.with_view(|v| v.reload());
                self.push();
            }
            Command::Back => self.with_view(|v| v.go_back()),
            Command::Forward => self.with_view(|v| v.go_forward()),
            Command::Reload => self.with_view(|v| v.reload()),
            Command::ToggleBookmark => self.bookmark(self.active_index(), true),
            Command::RemoveBookmark { url } => {
                self.store.profile.bookmarks.retain(|b| b.page.url != url);
                self.store.save_profile();
                self.push();
            }
            Command::Suggest { text } => {
                let found: Vec<_> = self.store.suggest(&text, 6).iter().map(|p| self.with_icon(p)).collect();
                let settings = &self.store.profile.settings;
                if settings.live_suggestions && !self.tabs[self.active_index()].private && !address::looks_like_host(&text) && !text.contains("://") {
                    if let Some(service) = address::suggestions(&settings.engine) {
                        drop(self.look_up.send((service, text.clone())));
                    }
                }
                self.call("showSuggestions", json!({ "text": text, "items": found }));
            }
            Command::History { text } => self.send_history(&text),
            Command::Forget { url } => {
                self.store.forget(&url);
                self.push();
            }
            Command::ClearData { history, cookies, cache, hours } => {
                let since = if hours == 0 { 0 } else { now().saturating_sub(hours * 3600) };
                if history {
                    self.store.clear_history(since);
                    self.closed.clear();
                    self.send_history("");
                }
                if cookies || cache {
                    let tx = self.proxy.clone();
                    engine::clear(&self.ui, Clear { cookies, cache, since }, move |ok| drop(tx.send_event(Event::Cleared(ok))));
                } else {
                    self.call("showCleared", json!(true));
                }
                self.push();
            }
            Command::ForgetSite => {
                let i = self.active_index();
                let tab = &self.tabs[i];
                if let Some(v) = tab.view.as_ref().filter(|_| tab.page.url.starts_with("http")) {
                    // What the page itself stored, besides cookies.
                    log(v.evaluate_script(FORGET));
                    let (tx, id) = (self.proxy.clone(), tab.id);
                    engine::forget_cookies(v, &tab.page.url, move || drop(tx.send_event(Event::Forgotten(id))));
                }
            }
            Command::PickPicture => {
                let kinds: &[&str] = &["png", "jpg", "jpeg", "webp"];
                let Some(file) = engine::pick("Choose a picture", Some(("Picture", kinds))) else { return };
                match picture_url(&file).and_then(|_| std::fs::copy(&file, self.store.picture()).map_err(|e| e.to_string())) {
                    Ok(_) => {
                        self.store.profile.settings.background = "picture".into();
                        self.store.save_profile();
                        self.send_picture();
                        self.push();
                    }
                    Err(e) => self.call("notify", json!(e)),
                }
            }
            Command::PrivateWindow => self.private_window(),
            Command::ShowDownload { id } => {
                if let Some(d) = self.downloads.iter().find(|d| d.id == id) {
                    log(engine::reveal(&d.path));
                }
            }
            Command::Settings { value } => {
                self.shield.on.set(value.block_ads);
                self.fast.set(value.fast_downloads);
                if let Some(torrents) = &self.torrents {
                    torrents.set_share(value.share_torrents);
                }
                if extras(&value) != extras(&self.store.profile.settings) {
                    let _ = self.lists.send(extras(&value));
                }
                self.store.profile.settings = value;
                self.store.save_profile();
                self.push();
            }
            Command::PickExtension { folder } => {
                let kind: Option<(&str, &[&str])> = (!folder).then_some(("Extension package", &["crx", "zip"]));
                let Some(source) = engine::pick("Add an extension", kind) else { return };
                self.decline_extension();
                let dir = self.store.new_extension_dir(&now().to_string());
                match extensions::unpack(&source, dir) {
                    Ok(ext) => self.pending = Some(ext),
                    Err(e) => self.call("notify", json!(e)),
                }
                self.push();
            }
            Command::AcceptExtension => {
                if let Some(ext) = self.pending.take() {
                    let (tx, dir) = (self.proxy.clone(), ext.dir.clone());
                    extensions::add(&self.ui, &dir, move |id| {
                        drop(tx.send_event(Event::ExtensionAdded(Box::new(ext), id)));
                    });
                }
            }
            Command::DeclineExtension => {
                self.decline_extension();
                self.push();
            }
            Command::EnableExtension { id, on } => {
                log(extensions::set_enabled(&self.ui, &id, on));
                if let Some(e) = self.extension(&id) {
                    e.enabled = on;
                }
                self.store.save_profile();
                self.push();
            }
            Command::RemoveExtension { id } => {
                if let Some(e) = self.extension(&id) {
                    let dir = e.dir.clone();
                    log(extensions::remove(&self.ui, &id, dir));
                }
                self.store.profile.extensions.retain(|e| e.id != id);
                self.store.save_profile();
                self.push();
            }
            Command::OpenPopup { id } => {
                let url = self.extension(&id).and_then(|e| Some(e.page(e.popup.as_ref()?)));
                if let Some(url) = url {
                    match self.create_popup(&url) {
                        Ok(v) => self.popup = Some(v),
                        Err(e) => self.call("notify", json!(e.to_string())),
                    }
                }
            }
            Command::ClosePopup => self.popup = None,
            Command::OpenOptions { id } => {
                let url = self.extension(&id).and_then(|e| Some(e.page(e.options.as_ref()?)));
                if let Some(url) = url {
                    self.open(page(url), false);
                }
            }
            Command::Minimize => self.window.set_minimized(true),
            Command::Maximize => self.window.set_maximized(!self.window.is_maximized()),
            Command::Drag => log(self.window.drag_window()),
            Command::Resize { dir } => {
                use ResizeDirection::*;
                let dir = match dir.as_str() {
                    "n" => North, "s" => South, "e" => East, "w" => West,
                    "ne" => NorthEast, "nw" => NorthWest, "se" => SouthEast, _ => SouthWest,
                };
                log(self.window.drag_resize_window(dir));
            }
            Command::Quit => drop(self.proxy.send_event(Event::Quit)),
        }
    }

    /// `from_page`: a web page could fake these, so it may only add a bookmark,
    /// never remove one. The rest is no more than a page can do with popups.
    /// A page said it will not work with ads blocked. Its site is let through once,
    /// and stays so until the user turns the shield back on there. The page itself
    /// could send this, but all it gains is its own ads shown.
    fn page_refuses(&mut self, id: u64, why: &str) {
        let Some(i) = self.index(id) else { return };
        let settings = &self.store.profile.settings;
        let url = self.tabs[i].page.url.clone();
        if !settings.unblock_when_asked || !settings.block_ads || !url.starts_with("http") {
            return;
        }
        let site = shield::site(&url);
        let shown = if why == "denied" { "This site refused to open" } else { "This site asks for its ads" };
        if !self.unblocked.insert(site.clone()) || self.shield.paused.borrow().contains(&site) {
            // Aleyo has already stopped; what still blocks is an extension.
            let ghostery = self.store.profile.extensions.iter().any(|e| e.enabled && e.name.contains("Ghostery"));
            if ghostery && i == self.active_index() {
                self.call("flash", json!(format!("{shown}. Ghostery still blocks it: open Ghostery and pause it for this site.")));
            }
            return;
        }
        let mut paused = self.shield.paused.borrow_mut();
        paused.insert(site.clone());
        self.store.profile.shield_paused = paused.iter().cloned().collect();
        drop(paused);
        self.store.save_profile();
        if let Some(v) = &self.tabs[i].view {
            log(v.reload());
        }
        if i == self.active_index() {
            self.call("flash", json!(format!("{shown}, so Aleyo stopped blocking on {site}. The shield turns it back on.")));
        }
        self.push();
    }

    fn shortcut(&mut self, name: &str, from_page: bool) {
        match name {
            "new_tab" => self.open(blank(), false),
            "private_tab" => self.open(blank(), true),
            // Only from a real key press: a page must not open windows this way.
            "private_window" if !from_page => self.private_window(),
            "clear_data" => {
                log(self.ui.focus());
                self.call("openClear", json!(null));
            }
            "close_tab" => self.close(self.active),
            "reopen_tab" => {
                if let Some(page) = self.closed.pop() {
                    self.open(page, false);
                }
            }
            "next_tab" => self.step(1),
            "prev_tab" => self.step(self.tabs.len() - 1),
            "last_tab" => self.activate(self.tabs[self.tabs.len() - 1].id),
            "address" => self.focus_address(),
            "bookmark" => self.bookmark(self.active_index(), !from_page),
            "bookmark_bar" => {
                let s = &mut self.store.profile.settings;
                s.bookmark_bar = !s.bookmark_bar;
                self.store.save_profile();
                self.push();
            }
            "extensions" if self.private => {}
            "history" | "downloads" | "bookmarks" | "extensions" => {
                log(self.ui.focus());
                self.call("togglePanel", json!(name));
            }
            "find" => {
                log(self.ui.focus());
                self.call("openFind", json!(null));
            }
            // Only from a real key press: a page must not take over the screen.
            "fullscreen" if !from_page => {
                let on = self.window.fullscreen().is_none().then_some(Fullscreen::Borderless(None));
                self.window.set_fullscreen(on);
            }
            "zoom_in" => self.zoom(|z| z + 0.1),
            "zoom_out" => self.zoom(|z| z - 0.1),
            "zoom_reset" => self.zoom(|_| 1.0),
            _ => {
                let n = name.strip_prefix("tab_").and_then(|n| n.parse::<usize>().ok());
                if let Some(id) = n.and_then(|n| self.tabs.get(n.wrapping_sub(1))).map(|t| t.id) {
                    self.activate(id);
                }
            }
        }
    }

    fn extension(&mut self, id: &str) -> Option<&mut Extension> {
        self.store.profile.extensions.iter_mut().find(|e| e.id == id)
    }

    /// Private windows run no extensions.
    fn add_bundled(&self) {
        let Some(package) = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join("ghostery.zip"))) else { return };
        if self.private {
            return;
        }
        let have = self.store.profile.extensions.iter().find(|e| e.built_in).map(|e| e.version.clone());
        let (dir, tx) = (self.store.new_extension_dir("ghostery"), self.proxy.clone());
        std::thread::spawn(move || {
            if let Some(ext) = extensions::bundled(&package, have.as_deref(), dir) {
                drop(tx.send_event(Event::Bundled(Box::new(ext))));
            }
        });
    }

    fn decline_extension(&mut self) {
        if let Some(ext) = self.pending.take() {
            log(std::fs::remove_dir_all(ext.dir));
        }
    }

    fn create_popup(&mut self, url: &str) -> wry::Result<WebView> {
        let tx = self.proxy.clone();
        let bounds = self.popup_bounds();
        let view = builder(&mut self.context)
            .with_url(url)
            .with_bounds(bounds)
            .with_new_window_req_handler(move |url, _| {
                if url.starts_with("http") {
                    drop(tx.send_event(Event::OpenTab(url)));
                }
                NewWindowResponse::Deny
            });
        attach(view, &self.window)
    }

    fn index(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    fn active_index(&self) -> usize {
        self.index(self.active).expect("active tab exists")
    }

    fn with_view(&self, f: impl Fn(&WebView) -> wry::Result<()>) {
        if let Some(v) = &self.tabs[self.active_index()].view {
            log(f(v));
        }
    }

    fn add_tab(&mut self, page: Page, private: bool) -> u64 {
        let private = private || self.private;
        let id = self.next_id;
        self.next_id += 1;
        self.tabs.push(Tab { id, page, private, loading: false, zoom: 1.0, pinned: false, muted: false, blocked: 0, group: None, icon: None, asleep: false, last_seen: Instant::now(), view: None });
        id
    }

    /// Opens a tab right after the active one and switches to it.
    fn open(&mut self, page: Page, private: bool) {
        let at = (self.active_index() + 1).max(self.pinned_count());
        let id = self.add_tab(page, private);
        let tab = self.tabs.pop().expect("just added");
        self.tabs.insert(at, tab);
        self.tidy();
        self.activate(id);
    }

    fn pinned_count(&self) -> usize {
        self.tabs.iter().filter(|t| t.pinned).count()
    }

    fn tab_count(&self, group: u32) -> usize {
        self.tabs.iter().filter(|t| t.group == Some(group)).count()
    }

    /// Keeps each group's tabs together and forgets empty groups.
    fn tidy(&mut self) {
        let known: Vec<u32> = self.groups.iter().map(|g| g.id).collect();
        let mut rest = std::mem::take(&mut self.tabs);
        for t in &mut rest {
            t.group = t.group.filter(|g| known.contains(g) && !t.pinned);
        }
        while !rest.is_empty() {
            let first = rest.remove(0);
            let group = first.group;
            self.tabs.push(first);
            if group.is_some() {
                let (same, other) = rest.into_iter().partition(|t| t.group == group);
                self.tabs.extend::<Vec<Tab>>(same);
                rest = other;
            }
        }
        let used: HashSet<u32> = self.tabs.iter().filter_map(|t| t.group).collect();
        self.groups.retain(|g| used.contains(&g.id));
    }

    /// After a drag: a tab dropped inside a group joins it, and one dragged
    /// clear of its group leaves it.
    fn regroup(&mut self, i: usize) {
        if self.tabs[i].pinned {
            return;
        }
        let near = |j: Option<usize>| j.and_then(|j| self.tabs.get(j)).and_then(|t| t.group);
        let (before, after, own) = (near(i.checked_sub(1)), near(Some(i + 1)), self.tabs[i].group);
        if before.is_some() && before == after {
            self.tabs[i].group = before;
        } else if own.is_some_and(|g| self.tab_count(g) > 1) && before != own && after != own {
            self.tabs[i].group = None;
        }
    }

    fn join(&mut self, id: u64, group: Option<u32>) {
        if let Some(i) = self.index(id) {
            self.tabs[i].group = group;
            self.tidy();
            self.save_session();
            self.push();
        }
    }

    /// The tabs on screen: the active one, or both halves of a split.
    fn visible(&self) -> Vec<u64> {
        match (self.fullscreen, self.split) {
            (Some(id), _) => vec![id],
            (None, Some((a, b))) if a == self.active || b == self.active => vec![a, b],
            _ => vec![self.active],
        }
    }

    /// Clicking the other half of a split makes it the active tab.
    fn focus_pane(&mut self, id: u64) {
        if id != self.active && self.fullscreen.is_none() && self.visible().contains(&id) {
            self.active = id;
            self.push();
        }
    }

    fn sleep_idle_tabs(&mut self) {
        if !self.store.profile.settings.sleep_tabs {
            return;
        }
        let visible = self.visible();
        let mut changed = false;
        for t in self.tabs.iter_mut().filter(|t| !t.asleep && !t.pinned && !t.loading && !visible.contains(&t.id)) {
            if let Some(v) = t.view.as_ref().filter(|_| t.last_seen.elapsed() > SLEEP_AFTER) {
                t.asleep = engine::sleep(v);
                changed |= t.asleep;
            }
        }
        if changed {
            self.push();
        }
    }

    fn clear_find(&self, id: u64) {
        if let Some(v) = self.index(id).and_then(|i| self.tabs[i].view.as_ref()) {
            log(v.evaluate_script(&format!("({FIND})('', 0)")));
        }
    }

    fn signal(&mut self, id: u64, signal: Signal) {
        match signal {
            Signal::Fullscreen(on) => {
                if on && id == self.active {
                    self.fullscreen = Some(id);
                    self.window.set_fullscreen(Some(Fullscreen::Borderless(None)));
                } else if !on && self.fullscreen == Some(id) {
                    self.fullscreen = None;
                    self.window.set_fullscreen(None);
                }
                self.place_active();
            }
            Signal::Key(name) if id == self.active => self.shortcut(name, false),
            Signal::Key(_) => {}
            Signal::Focus => self.focus_pane(id),
            Signal::OpenLink { url, private } => {
                let from = self.index(id).map(|i| &self.tabs[i]);
                let (private, group) = (private || from.is_some_and(|t| t.private), from.and_then(|t| t.group));
                self.open(page(url), private);
                self.join(self.active, group);
            }
            Signal::SearchFor(words) => {
                let private = self.index(id).is_some_and(|i| self.tabs[i].private);
                self.open(page(address::search(&words, &self.store.profile.settings.engine)), private);
            }
            Signal::Download(Progress { id: download, path, received, total, state }) => {
                let private = self.index(id).is_some_and(|i| self.tabs[i].private);
                let d = self.download(download, &path, private);
                if d.fast {
                    return;
                }
                d.update(path, received, total, state);
                if matches!(state, State::Done | State::Failed) {
                    // Finished before the fast engine was ready, or stopped.
                    if let Some(turbo) = &self.turbo {
                        turbo.cancel(download);
                    }
                }
                self.show_downloads();
            }
            #[cfg(target_os = "macos")]
            Signal::Fetch(url) => {
                let path = engine::download_path(&url);
                let (download, private) = (engine::new_id(), self.index(id).is_some_and(|i| self.tabs[i].private));
                let state = if self.turbo.is_some() { State::Active } else { State::Failed };
                self.download(download, &path, private).update(path.clone(), 0, 0, state);
                self.show_downloads();
                let view = self.index(id).and_then(|i| self.tabs[i].view.as_ref());
                if let (Some(view), true) = (view, self.turbo.is_some()) {
                    let tx = self.proxy.clone();
                    engine::cookies(view, &url.clone(), move |cookies| {
                        let offer = Offer { id: download, url, path, size: 0, agent: engine::AGENT.into(), cookies };
                        drop(tx.send_event(Event::Signal(id, Signal::Offer(offer))));
                    });
                }
            }
            #[cfg(not(target_os = "macos"))]
            Signal::Fetch(_) => {}
            Signal::Offer(Offer { id: download, url, path, size, agent, cookies }) => {
                let tab = self.index(id).map(|i| &self.tabs[i]);
                let private = tab.is_some_and(|t| t.private);
                let referer = tab.and_then(|t| turbo::referer(&t.page.url, &url));
                let going = self.downloads.iter().any(|d| d.id == download && d.state == State::Active);
                if let Some(turbo) = self.turbo.as_ref().filter(|_| going) {
                    let source = Source { url, path, size, referer, agent, cookies };
                    turbo.start(download, source, self.store.profile.settings.connections, private);
                }
            }
        }
    }

    fn download(&mut self, id: u64, path: &std::path::Path, private: bool) -> &mut Download {
        let at = self.downloads.iter().position(|d| d.id == id).unwrap_or_else(|| {
            self.downloads.insert(0, Download::new(id, path.into(), private));
            0
        });
        &mut self.downloads[at]
    }

    fn show_downloads(&self) {
        self.call("showDownloads", json!(self.downloads));
        // Also on the taskbar icon, for when the window is behind another.
        let now: Vec<_> = self.downloads.iter().filter(|d| matches!(d.state, State::Active | State::Checking)).collect();
        let (got, total) = now.iter().fold((0, 0), |(g, t), d| (g + d.received.max(0), t + d.total.max(0)));
        let known = now.iter().all(|d| d.total > 0);
        self.window.set_progress_bar(ProgressBarState {
            state: Some(if now.is_empty() { ProgressState::None } else if known { ProgressState::Normal } else { ProgressState::Indeterminate }),
            progress: (known && total > 0).then(|| (100 * got / total).min(100) as u64),
            desktop_filename: None,
        });
    }

    fn turbo_news(&mut self, news: News) {
        match news {
            News::Ready(id) => {
                let Some(d) = self.downloads.iter_mut().find(|d| d.id == id) else { return };
                if d.state == State::Active {
                    d.fast = true;
                    engine::control_download(id, "replace");
                } else if let Some(turbo) = &self.turbo {
                    turbo.cancel(id);
                }
            }
            News::Progress { id, path, received, total, state, parts, error } => {
                let Some(d) = self.downloads.iter_mut().find(|d| d.id == id && d.fast) else { return };
                let changed = d.state != state;
                d.update(path, received, total, state);
                (d.parts, d.error) = (parts, error);
                if changed {
                    self.save_unfinished();
                }
                self.show_downloads();
            }
        }
    }

    /// Takes a magnet link or the path of a torrent file. False for anything else.
    fn open_torrent_link(&mut self, text: &str, private: bool) -> bool {
        let text = text.trim();
        let path = std::path::Path::new(text);
        if text.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("magnet:")) {
            let link = format!("magnet:{}", &text[7..]);
            match torrent::magnet_name(&link) {
                Ok(name) => self.ask(Asking { name, step: "ask", contents: None, error: None, private, magnet: link }),
                Err(e) => self.ask(Asking { name: "Magnet link".into(), step: "ask", contents: None, error: Some(e), private, magnet: String::new() }),
            }
        } else if path.is_absolute() && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("torrent")) && path.is_file() {
            self.ask_about_file(path, private);
        } else {
            return false;
        }
        true
    }

    fn ask_about_file(&mut self, file: &std::path::Path, private: bool) {
        let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
        self.ask(match torrent::open_file(file) {
            Ok(contents) => Asking { name: contents.name.clone(), step: "choose", contents: Some(contents), error: None, private, magnet: String::new() },
            Err(e) => Asking { name, step: "ask", contents: None, error: Some(e), private, magnet: String::new() },
        });
    }

    fn ask(&mut self, asking: Asking) {
        if let Some(torrents) = &self.torrents {
            torrents.stop_looking();
        }
        self.asking = Some(asking);
        self.push();
        self.call("openPanel", json!("downloads"));
    }

    fn torrent_news(&mut self, news: torrent::News) {
        match news {
            torrent::News::Found(contents) => {
                if let Some(asking) = self.asking.as_mut().filter(|a| a.step == "looking") {
                    (asking.name, asking.step) = (contents.name.clone(), "choose");
                    asking.contents = Some(contents);
                }
                self.push();
            }
            torrent::News::NotFound(error) => {
                if let Some(asking) = self.asking.as_mut().filter(|a| a.step == "looking") {
                    (asking.step, asking.error) = ("ask", Some(error));
                }
                self.push();
            }
            torrent::News::Progress { id, path, received, total, state, up, peers, error } => {
                let Some(d) = self.downloads.iter_mut().find(|d| d.id == id) else { return };
                let changed = d.state != state;
                d.update(path, received as i64, total as i64, state);
                (d.up, d.peers, d.error) = (up, peers, error);
                if changed {
                    self.save_unfinished();
                }
                self.show_downloads();
            }
        }
    }

    fn control_download(&mut self, id: u64, action: &str) {
        let Some(d) = self.downloads.iter().find(|d| d.id == id) else { return };
        if d.torrent {
            let Some(torrents) = &self.torrents else { return };
            match action {
                "pause" => torrents.pause(id),
                "resume" => torrents.resume(id),
                "stop" => torrents.stop_sharing(id),
                _ => {
                    torrents.cancel(id);
                    self.downloads.retain(|d| d.id != id);
                    self.save_unfinished();
                    self.show_downloads();
                }
            }
            return;
        }
        let Some(turbo) = self.turbo.as_ref().filter(|_| d.fast) else {
            return engine::control_download(id, action);
        };
        match action {
            "pause" => turbo.pause(id),
            "resume" if d.private => turbo.resume(id, None, self.store.profile.settings.connections),
            "resume" => {
                // The site may have signed the user in again since it stopped.
                let (tx, url) = (self.proxy.clone(), turbo.address(id).unwrap_or_default());
                engine::cookies(&self.ui, &url, move |cookies| drop(tx.send_event(Event::Continue(id, cookies))));
            }
            _ => {
                turbo.cancel(id);
                self.downloads.retain(|d| d.id != id);
                self.save_unfinished();
                self.show_downloads();
            }
        }
    }

    fn restore_downloads(&mut self) {
        for left in self.store.profile.unfinished.clone() {
            let Some(turbo) = &self.turbo else { break };
            let id = engine::new_id();
            let mut d = Download::new(id, left.source.path.clone(), false);
            d.fast = true;
            d.update(left.source.path.clone(), left.received, left.source.size, State::Paused);
            self.downloads.push(d);
            turbo.restore(id, left);
        }
        let Some(torrents) = &self.torrents else { return };
        for saved in self.store.profile.torrents.clone() {
            let id = engine::new_id();
            let mut d = Download::new(id, saved.path.clone(), false);
            d.torrent = true;
            d.update(saved.path.clone(), saved.received as i64, saved.total as i64, State::Paused);
            if torrents.restore(id, saved) {
                self.downloads.push(d);
            }
        }
    }

    fn save_unfinished(&mut self) {
        if let Some(turbo) = &self.turbo {
            self.store.profile.unfinished = turbo.unfinished();
        }
        if let Some(torrents) = &self.torrents {
            self.store.profile.torrents = torrents.unfinished();
        }
        self.store.save_profile();
    }

    pub fn close_down(&mut self) {
        self.window.set_visible(false);
        self.save_session();
        self.store.save_history();
        if let Some(turbo) = &self.turbo {
            turbo.close();
        }
        if let Some(torrents) = &self.torrents {
            torrents.close();
        }
        self.save_unfinished();
        if self.private {
            // The engine may still hold some files; the next start removes those.
            let dir = folder(&self.data, &self.profile, true);
            self.tabs.clear();
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    fn hide_ads(&self, i: usize, started: bool) {
        let tab = &self.tabs[i];
        let Some(view) = &tab.view else { return };
        if started {
            if let Some(js) = self.shield.hide_known(&tab.page.url) {
                log(view.evaluate_script(&js));
            }
        } else if self.shield.active_on(&tab.page.url) {
            let (tx, id) = (self.proxy.clone(), tab.id);
            let seen = move |found| drop(tx.send_event(Event::Seen(id, found)));
            log(view.evaluate_script_with_callback(shield::LOOK, seen));
        }
    }

    /// A system menu, since the interface cannot draw on top of a page.
    fn show_tab_menu(&self, i: usize) {
        let tab = &self.tabs[i];
        let (has_page, marked) = (!tab.page.url.is_empty(), self.store.profile.bookmarks.iter().any(|b| b.page.url == tab.page.url));
        let others = self.tabs.iter().any(|t| t.id != tab.id && !t.pinned);
        let after = self.tabs[i + 1..].iter().any(|t| !t.pinned);
        let on_top = self.store.profile.settings.tabs == "top";
        let menu = Menu::new();
        let add = |action: &str, text: &str, enabled: bool| {
            log(menu.append(&MenuItem::with_id(format!("{action}:{}", tab.id), text, enabled, None)));
        };
        let line = || log(menu.append(&PredefinedMenuItem::separator()));
        add("new", "New tab after this one", true);
        add("duplicate", "Duplicate", true);
        add("reload", "Reload", has_page);
        line();
        add("pin", if tab.pinned { "Unpin" } else { "Pin" }, true);
        add("mute", if tab.muted { "Unmute" } else { "Mute" }, has_page);
        add("bookmark", if marked { "Remove bookmark" } else { "Bookmark" }, has_page && !self.private);
        add("copy", "Copy address", has_page);
        line();
        if !tab.pinned {
            let into = Submenu::new("Add to group", true);
            let choice = |action: String, text: &str| {
                log(into.append(&MenuItem::with_id(format!("{action}:{}", tab.id), text, true, None)));
            };
            choice("group_new".into(), "New group");
            for g in self.groups.iter().filter(|g| Some(g.id) != tab.group) {
                choice(format!("group_{}", g.id), &g.name.replace('&', "&&"));
            }
            log(menu.append(&into));
            if tab.group.is_some() {
                add("group_none", "Remove from group", true);
            }
        }
        if self.split.is_some_and(|(a, b)| a == tab.id || b == tab.id) {
            add("unsplit", "End split view", true);
        } else {
            let here = &self.tabs[self.active_index()];
            add("split", "Show beside current tab", has_page && tab.id != self.active && !here.page.url.is_empty());
        }
        line();
        add("close", "Close", true);
        add("close_others", "Close other tabs", others);
        add("close_after", if on_top { "Close tabs to the right" } else { "Close tabs below" }, after);
        add("reopen", "Reopen last closed tab", !self.closed.is_empty());
        self.show(menu);
    }

    fn show_group_menu(&self, id: u32) {
        let menu = Menu::new();
        let add = |action: &str, text: &str| {
            log(menu.append(&MenuItem::with_id(format!("group.{action}:{id}"), text, true, None)));
        };
        add("rename", "Rename");
        let colors = Submenu::new("Color", true);
        for (n, name) in ["Green", "Blue", "Orange", "Purple", "Yellow", "Red"].iter().enumerate() {
            log(colors.append(&MenuItem::with_id(format!("group.color{n}:{id}"), name, true, None)));
        }
        log(menu.append(&colors));
        log(menu.append(&PredefinedMenuItem::separator()));
        add("ungroup", "Ungroup");
        add("close", "Close group");
        self.show(menu);
    }

    fn show(&self, menu: Menu) {
        #[cfg(windows)]
        unsafe {
            use tao::platform::windows::WindowExtWindows;
            menu.show_context_menu_for_hwnd(self.window.hwnd() as _, None);
        }
        #[cfg(target_os = "macos")]
        unsafe {
            use tao::platform::macos::WindowExtMacOS;
            menu.show_context_menu_for_nsview(self.window.ns_view() as _, None);
        }
        #[cfg(target_os = "linux")]
        {
            use tao::platform::unix::WindowExtUnix;
            use gtk::glib::object::Cast;
            menu.show_context_menu_for_gtk_window(self.window.gtk_window().upcast_ref(), None);
            // The menu lives as long as this object, and GTK shows it later.
            std::mem::forget(menu);
        }
    }

    fn group_action(&mut self, action: &str, id: u32) {
        match action {
            "rename" => {
                log(self.ui.focus());
                self.call("renameGroup", json!(id));
                return;
            }
            "ungroup" => self.groups.retain(|g| g.id != id),
            "close" => {
                let gone: Vec<u64> = self.tabs.iter().filter(|t| t.group == Some(id)).map(|t| t.id).collect();
                if gone.len() == self.tabs.len() {
                    self.add_tab(blank(), false);
                }
                for id in gone {
                    self.close(id);
                }
            }
            _ => {
                let color = action.strip_prefix("color").and_then(|n| n.parse().ok());
                if let (Some(color), Some(g)) = (color, self.groups.iter_mut().find(|g| g.id == id)) {
                    g.color = color;
                }
            }
        }
        self.tidy();
        self.save_session();
        self.push();
    }

    fn tab_action(&mut self, action: &str, i: usize) {
        let id = self.tabs[i].id;
        match action {
            "new" | "duplicate" => {
                let page = if action == "new" { blank() } else { self.tabs[i].page.clone() };
                let private = self.tabs[i].private;
                let new = self.add_tab(page, private);
                let tab = self.tabs.pop().expect("just added");
                self.tabs.insert((i + 1).max(self.pinned_count()), tab);
                let group = self.index(id).and_then(|i| self.tabs[i].group);
                self.join(new, group);
                self.activate(new);
            }
            "split" => {
                self.split = Some((self.active, id));
                self.activate(self.active);
            }
            "unsplit" => {
                self.split = None;
                self.activate(self.active);
            }
            "group_none" => self.join(id, None),
            "group_new" => {
                let new = self.groups.iter().map(|g| g.id).max().unwrap_or(0) + 1;
                let color = (new % 6) as u8;
                self.groups.push(Group { id: new, name: format!("Group {new}"), color, folded: false });
                self.join(id, Some(new));
                self.group_action("rename", new);
            }
            "reload" => {
                if let Some(v) = &self.tabs[i].view {
                    log(v.reload());
                }
            }
            "pin" => {
                let mut tab = self.tabs.remove(i);
                tab.pinned = !tab.pinned;
                tab.group = None;
                self.tabs.insert(self.pinned_count(), tab);
                self.tidy();
                self.save_session();
                self.push();
            }
            "mute" => {
                let tab = &mut self.tabs[i];
                tab.muted = !tab.muted;
                if let Some(v) = &tab.view {
                    engine::set_muted(v, tab.muted);
                }
                self.push();
            }
            "bookmark" => self.bookmark(i, true),
            "copy" => {
                let url = self.tabs[i].page.url.clone();
                log(arboard::Clipboard::new().and_then(|mut c| c.set_text(url)));
            }
            "close" => self.close(id),
            "close_others" | "close_after" => {
                let from = if action == "close_after" { i + 1 } else { 0 };
                let gone: Vec<u64> =
                    self.tabs[from..].iter().filter(|t| t.id != id && !t.pinned).map(|t| t.id).collect();
                if gone.contains(&self.active) {
                    self.activate(id);
                }
                for id in gone {
                    self.close(id);
                }
            }
            "reopen" => self.shortcut("reopen_tab", false),
            _ => {
                if let Some(group) = action.strip_prefix("group_").and_then(|g| g.parse().ok()) {
                    self.join(id, Some(group));
                }
            }
        }
    }

    fn step(&mut self, by: usize) {
        let i = (self.active_index() + by) % self.tabs.len();
        self.activate(self.tabs[i].id);
    }

    fn close(&mut self, id: u64) {
        let Some(i) = self.index(id) else { return };
        if self.tabs.len() == 1 {
            drop(self.proxy.send_event(Event::Quit));
            return;
        }
        let tab = self.tabs.remove(i);
        let partner = self.split.and_then(|(a, b)| if a == id { Some(b) } else { (b == id).then_some(a) });
        if partner.is_some() {
            self.split = None;
        }
        if self.fullscreen == Some(id) {
            self.fullscreen = None;
            self.window.set_fullscreen(None);
        }
        if !tab.private && !tab.page.url.is_empty() {
            self.closed.push(tab.page);
        }
        self.tidy();
        if id == self.active {
            self.activate(partner.unwrap_or(self.tabs[i.min(self.tabs.len() - 1)].id));
        } else {
            self.place_active();
            self.push();
        }
        self.save_session();
    }

    fn activate(&mut self, id: u64) {
        if self.index(id).is_none() {
            return;
        }
        if id != self.active {
            self.clear_find(self.active);
            if self.fullscreen.take().is_some() {
                self.window.set_fullscreen(None);
            }
        }
        self.active = id;
        let visible = self.visible();
        for id in &visible {
            self.wake(*id);
        }
        self.place_active();
        self.push();
        match &self.tabs[self.active_index()].view {
            Some(v) => log(v.focus()),
            None => self.focus_address(),
        }
    }

    /// Makes sure a tab about to be shown has its page.
    fn wake(&mut self, id: u64) {
        let Some(i) = self.index(id) else { return };
        self.tabs[i].asleep = false;
        if self.tabs[i].view.is_some() || self.tabs[i].page.url.is_empty() {
            return;
        }
        match self.create_view(i) {
            Ok(v) => {
                let tx = self.proxy.clone();
                shield::watch(&v, self.shield.clone(), move || drop(tx.send_event(Event::Blocked(id))));
                let tx = self.proxy.clone();
                engine::watch(&v, self.fast.clone(), move |signal| drop(tx.send_event(Event::Signal(id, signal))));
                if self.tabs[i].muted {
                    engine::set_muted(&v, true);
                }
                self.tabs[i].view = Some(v);
            }
            Err(e) => eprintln!("could not open page: {e}"),
        }
    }

    fn create_view(&mut self, i: usize) -> wry::Result<WebView> {
        let bounds = self.page_bounds();
        let tab = &mut self.tabs[i];
        tab.loading = true;
        let (id, private) = (tab.id, tab.private);
        let tx = || self.proxy.clone();
        let (keys, title, load, popup, magnet) = (tx(), tx(), tx(), tx(), tx());
        let view = builder(&mut self.context)
            .with_url(&tab.page.url)
            .with_incognito(private)
            .with_devtools(true)
            .with_bounds(bounds)
            .with_initialization_script(KEYS)
            .with_initialization_script(WATCH)
            // Embedded players go full screen inside their own frame.
            .with_initialization_script_for_main_only(FIT, false)
            .with_ipc_handler(move |m| drop(keys.send_event(Event::Shortcut(id, m.into_body()))))
            .with_document_title_changed_handler(move |t| drop(title.send_event(Event::Title(id, t))))
            .with_on_page_load_handler(move |e, url| {
                let started = matches!(e, PageLoadEvent::Started);
                drop(load.send_event(Event::Load(id, started, url)));
            })
            .with_new_window_req_handler(move |url, _| {
                if url.starts_with("http") {
                    drop(popup.send_event(Event::Popup(id, url)));
                } else if url.starts_with("magnet:") {
                    drop(popup.send_event(Event::Magnet(id, url)));
                }
                NewWindowResponse::Deny
            })
            .with_navigation_handler(move |url| {
                let is_magnet = url.starts_with("magnet:");
                if is_magnet {
                    drop(magnet.send_event(Event::Magnet(id, url)));
                }
                !is_magnet
            });
        // WebKit on the Mac reports no progress, so Aleyo's own engine fetches it.
        #[cfg(target_os = "macos")]
        let view = {
            let fetch = tx();
            view.with_download_started_handler(move |url, path| {
                if url.starts_with("http") {
                    drop(fetch.send_event(Event::Signal(id, Signal::Fetch(url))));
                    return false;
                }
                *path = engine::download_path(&url);
                true
            })
        };
        attach(view, &self.window)
    }

    /// Bounds between the given left, top and right insets.
    fn inset(&self, left: f64, top: f64, right: f64) -> Rect {
        let size = self.window.inner_size().to_logical::<f64>(self.window.scale_factor());
        Rect {
            position: LogicalPosition::new(left, top).into(),
            size: LogicalSize::new(
                (size.width - left - right).max(1.0),
                (size.height - top - self.insets.bottom).max(1.0),
            )
            .into(),
        }
    }

    fn page_bounds(&self) -> Rect {
        let i = &self.insets;
        self.inset(i.left, i.top, i.right + i.shelf)
    }

    fn popup_bounds(&self) -> Rect {
        let i = &self.insets;
        let width = self.window.inner_size().to_logical::<f64>(self.window.scale_factor()).width;
        self.inset(width - i.right - i.shelf, i.popup_top, i.right)
    }

    /// Puts every page where it belongs and hides the ones not on screen.
    fn place_active(&mut self) {
        if let Some(v) = &self.popup {
            log(v.set_bounds(self.popup_bounds()));
            log(v.set_visible(self.fullscreen.is_none()));
        }
        let visible = self.visible();
        let area = if self.fullscreen.is_some() { full(&self.window) } else { self.page_bounds() };
        let scale = self.window.scale_factor();
        let (at, size) = (area.position.to_logical::<f64>(scale), area.size.to_logical::<f64>(scale));
        let width = (size.width - SPLIT_GAP * (visible.len() - 1) as f64) / visible.len() as f64;
        let now = Instant::now();
        for t in &mut self.tabs {
            let slot = visible.iter().position(|id| *id == t.id);
            if slot.is_some() {
                t.last_seen = now;
            }
            let Some(v) = &t.view else { continue };
            if let Some(slot) = slot {
                log(v.set_bounds(Rect {
                    position: LogicalPosition::new(at.x + slot as f64 * (width + SPLIT_GAP), at.y).into(),
                    size: LogicalSize::new(width.max(1.0), size.height).into(),
                }));
            }
            // In a narrow window the shelf covers the page completely.
            let shown = slot.is_some() && size.width > 1.0;
            log(v.set_visible(shown));
            engine::save_memory(v, !shown);
        }
    }

    pub fn resized(&mut self) {
        log(self.ui.set_bounds(full(&self.window)));
        self.place_active();
        self.push();
    }

    fn zoom(&mut self, change: impl Fn(f64) -> f64) {
        let i = self.active_index();
        let tab = &mut self.tabs[i];
        tab.zoom = ((change(tab.zoom) * 10.0).round() / 10.0).clamp(0.3, 3.0);
        if let Some(v) = &tab.view {
            log(v.zoom(tab.zoom));
        }
        self.push();
    }

    fn bookmark(&mut self, i: usize, can_remove: bool) {
        if self.private {
            return; // It would be lost when the window closes.
        }
        let page = self.tabs[i].page.clone();
        let marks = &mut self.store.profile.bookmarks;
        match marks.iter().position(|b| b.page.url == page.url) {
            Some(i) if can_remove => drop(marks.remove(i)),
            None if !page.url.is_empty() => marks.push(Bookmark { page, folder: String::new() }),
            _ => return,
        }
        self.store.save_profile();
        self.push();
    }

    /// Sites that change the address without a page load still update it here.
    fn sync_url(&mut self, i: usize) {
        if let Some(Ok(url)) = self.tabs[i].view.as_ref().map(|v| v.url()) {
            if url.starts_with("http") {
                self.tabs[i].page.url = url;
            }
        }
    }

    pub fn save_session(&mut self) {
        let keep: Vec<&Tab> =
            self.tabs.iter().filter(|t| !t.private && !t.page.url.is_empty()).collect();
        let active = keep.iter().position(|t| t.id == self.active).unwrap_or(0);
        let pinned = keep.iter().filter(|t| t.pinned).count();
        let pages = keep.iter().map(|t| SavedTab { page: t.page.clone(), group: t.group }).collect();
        self.store.profile.session = pages;
        self.store.profile.groups = self.groups.clone();
        self.store.profile.session_active = active;
        self.store.profile.session_pinned = pinned;
        self.store.save_profile();
    }

    fn private_window(&mut self) {
        if self.private {
            return self.open(blank(), true);
        }
        let mut arguments = vec!["--private"];
        if !self.profile.is_empty() {
            arguments.extend(["--profile", &self.profile]);
        }
        let started = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).args(arguments).spawn());
        log(started.map(drop));
    }

    /// Sent on its own, since it is far bigger than everything in `push`.
    fn send_picture(&self) {
        if self.store.profile.settings.background == "picture" {
            match picture_url(&self.store.picture()) {
                Ok(url) => self.call("setPicture", json!(url)),
                Err(e) => eprintln!("home page picture: {e}"),
            }
        }
    }

    fn focus_address(&self) {
        log(self.ui.focus());
        self.call("focusAddress", json!(null));
    }

    fn send_history(&self, text: &str) {
        let found: Vec<_> = self.store.search_history(text, 200).into_iter().map(|v| self.visit_json(v)).collect();
        self.call("showHistory", json!(found));
    }

    fn saved_icon(&self, url: &str) -> Option<&String> {
        self.store.profile.icons.get(&shield::site(url))
    }

    fn with_icon(&self, p: &Page) -> serde_json::Value {
        json!({ "url": p.url, "title": p.title, "icon": self.saved_icon(&p.url) })
    }

    fn visit_json(&self, v: &Visit) -> serde_json::Value {
        json!({ "url": v.url, "title": v.title, "at": v.at, "icon": self.saved_icon(&v.url) })
    }

    /// Sends the interface everything it needs to draw itself.
    fn push(&self) {
        let tabs: Vec<_> = self.tabs.iter().map(|t| {
            let can = |f: fn(&WebView) -> wry::Result<bool>| {
                t.view.as_ref().is_some_and(|v| f(v).unwrap_or(false))
            };
            json!({
                "id": t.id, "url": t.page.url, "title": t.page.title,
                "private": t.private, "loading": t.loading, "zoom": t.zoom,
                "pinned": t.pinned, "muted": t.muted, "blocked": t.blocked,
                "group": t.group, "asleep": t.asleep,
                "icon": t.icon.as_ref().or_else(|| if t.private { None } else { self.saved_icon(&t.page.url) }),
                "back": can(WebView::can_go_back), "forward": can(WebView::can_go_forward),
            })
        }).collect();
        let p = &self.store.profile;
        self.call("render", json!({
            "tabs": tabs, "active": self.active,
            "bookmarks": p.bookmarks.iter().map(|b| json!({
                "url": b.page.url, "title": b.page.title, "folder": b.folder, "icon": self.saved_icon(&b.page.url),
            })).collect::<Vec<_>>(),
            "settings": p.settings, "groups": self.groups,
            "split": self.split.map(|(a, b)| [a, b]),
            "profile": self.profile, "private_window": self.private, "profiles": profiles(&self.data),
            "update": self.update, "version": env!("CARGO_PKG_VERSION"), "installed": installed(),
            "engines": address::ENGINES.map(|e| e.0),
            "top": self.store.top_sites(8).into_iter().map(|v| self.visit_json(v)).collect::<Vec<_>>(),
            "downloads": self.downloads,
            "extensions": p.extensions, "pending": self.pending, "asking": self.asking,
            "paused": self.shield.paused.borrow().contains(&shield::site(&self.tabs[self.active_index()].page.url)),
            "maximized": self.window.is_maximized(), "mac": cfg!(target_os = "macos"),
        }));
    }

    fn call(&self, function: &str, arg: serde_json::Value) {
        if self.ready {
            log(self.ui.evaluate_script(&format!("{function}({arg})")));
        }
    }
}

/// Every view must agree on these engine options, since they share one profile.
fn builder(context: &mut WebContext) -> WebViewBuilder<'_> {
    let builder = WebViewBuilder::new_with_web_context(context);
    #[cfg(windows)]
    let builder = wry::WebViewBuilderExtWindows::with_browser_extensions_enabled(builder, true);
    builder
}

#[cfg(not(target_os = "linux"))]
fn attach(view: WebViewBuilder, window: &Window) -> wry::Result<WebView> {
    view.build_as_child(window)
}

#[cfg(target_os = "linux")]
fn attach(view: WebViewBuilder, window: &Window) -> wry::Result<WebView> {
    use gtk::prelude::*;
    use tao::platform::unix::WindowExtUnix;
    use wry::WebViewBuilderExtUnix;
    let vbox = window.default_vbox().expect("tao creates a box");
    let scroller = vbox.children().into_iter().find_map(|c| c.downcast::<gtk::ScrolledWindow>().ok());
    let fixed = scroller.and_then(|s| s.child()?.downcast::<gtk::Viewport>().ok()?.child());
    let fixed = fixed.and_then(|f| f.downcast::<gtk::Fixed>().ok()).unwrap_or_else(|| {
        // The scroller stops the views from stretching the window.
        let scroller = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        scroller.set_policy(gtk::PolicyType::External, gtk::PolicyType::External);
        let f = gtk::Fixed::new();
        scroller.add(&f);
        vbox.pack_start(&scroller, true, true, 0);
        scroller.show_all();
        f
    });
    view.build_gtk(&fixed)
}

/// Where a profile keeps its data. A private window has a folder of its own,
/// deleted when it closes.
pub fn folder(data: &std::path::Path, profile: &str, private: bool) -> PathBuf {
    let dir = if profile.is_empty() { data.into() } else { data.join("profiles").join(profile) };
    if private { dir.join("private-window") } else { dir }
}

/// Clears what a page stored for its own site.
const FORGET: &str = "(async () => { try { localStorage.clear(); sessionStorage.clear(); } catch {} \
    try { for (const d of await indexedDB.databases()) indexedDB.deleteDatabase(d.name); } catch {} \
    try { for (const k of await caches.keys()) caches.delete(k); } catch {} })()";

/// A picture file as a data: address, if it is a kind and size that is fine.
fn picture_url(file: &std::path::Path) -> Result<String, String> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    const MAX: u64 = 15 << 20;
    if std::fs::metadata(file).map_err(|e| e.to_string())?.len() > MAX {
        return Err("That picture is over 15 MB. Please choose a smaller one.".into());
    }
    let bytes = std::fs::read(file).map_err(|e| e.to_string())?;
    let kind = match &bytes[..] {
        [0x89, b'P', b'N', b'G', ..] => "png",
        [0xFF, 0xD8, 0xFF, ..] => "jpeg",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => "webp",
        _ => return Err("That file is not a PNG, JPEG or WebP picture.".into()),
    };
    Ok(format!("data:image/{kind};base64,{}", STANDARD.encode(bytes)))
}

/// Only letters, digits, spaces, - and _, since it becomes a folder name.
pub fn profile_name(name: &str) -> String {
    let kept: String = name.chars().filter(|c| c.is_alphanumeric() || " -_".contains(*c)).take(30).collect();
    kept.trim().into()
}

fn profiles(data: &std::path::Path) -> Vec<String> {
    let found = std::fs::read_dir(data.join("profiles")).into_iter().flatten().flatten();
    let mut names: Vec<String> = found.filter(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().into()).collect();
    names.sort();
    names
}

/// The installer puts its uninstaller next to the app.
fn installed() -> bool {
    // Inside Aleyo.app on a Mac.
    std::env::current_exe().is_ok_and(|exe| exe.with_file_name("uninstall.exe").exists() || exe.to_string_lossy().contains(".app/Contents/MacOS/"))
}

fn extras(s: &Settings) -> Extras {
    Extras { cookie_notices: s.block_cookie_notices, social: s.block_social }
}

fn page(url: String) -> Page {
    Page { url, title: String::new() }
}

fn blank() -> Page {
    page(String::new())
}

fn full(window: &Window) -> Rect {
    Rect { position: LogicalPosition::new(0, 0).into(), size: window.inner_size().into() }
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn log<E: std::fmt::Display>(result: Result<(), E>) {
    if let Err(e) = result {
        eprintln!("{e}");
    }
}
