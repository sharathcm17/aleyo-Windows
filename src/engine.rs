//! Hooks into the page engine that wry does not offer: full screen, downloads
//! with progress, keys pressed inside frames, the page menu and sleeping tabs.
use std::path::PathBuf;

/// What a page view reports back.
#[cfg_attr(not(windows), allow(dead_code))]
pub enum Signal {
    Fullscreen(bool),
    /// A shortcut pressed while the page, or a frame in it, had focus.
    Key(&'static str),
    /// The page was clicked or got focus.
    Focus,
    OpenLink { url: String, private: bool },
    SearchFor(String),
    Download(Progress),
    /// A download big enough to try with several connections.
    Offer(Offer),
    /// A download the page started, for Aleyo's own engine to fetch. Mac only.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Fetch(String),
}

pub struct Offer {
    pub id: u64,
    pub url: String,
    pub path: PathBuf,
    pub size: i64,
    pub agent: String,
    pub cookies: String,
}

/// What to delete. `since` is Unix seconds, 0 for everything.
#[derive(Clone, Copy)]
pub struct Clear {
    pub cookies: bool,
    pub cache: bool,
    pub since: u64,
}

/// Numbers downloads, whichever engine does them.
pub fn new_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
/// Where the browser's own copy goes while a fast download is tried beside it.
fn own_copy(path: &std::path::Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".aleyo");
    name.into()
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
/// Gives a finished own copy its real name, and says what that is.
fn settle(copy: &std::path::Path, path: &std::path::Path) -> PathBuf {
    let dir = path.parent().unwrap_or(std::path::Path::new(""));
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let free = crate::store::free_path(dir, &name, std::path::Path::exists);
    match std::fs::rename(copy, &free) {
        Ok(()) => free,
        Err(e) => {
            eprintln!("could not rename {}: {e}", copy.display());
            copy.into()
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum State {
    Active,
    Paused,
    Done,
    Failed,
    /// A torrent looking at what it already has.
    Checking,
    /// A finished torrent still uploading to others.
    Sharing,
}

pub struct Progress {
    pub id: u64,
    pub path: PathBuf,
    pub received: i64,
    /// Zero or less when the site does not say.
    pub total: i64,
    pub state: State,
}

pub use platform::*;

#[cfg(windows)]
#[allow(unsafe_op_in_unsafe_fn)] // Almost every line is a call into the engine.
mod platform {
    use super::{own_copy, settle, Clear, Offer, Progress, Signal, State};
    use crate::{store::free_path, turbo::WORTH_IT};
    use std::{
        cell::{Cell, RefCell},
        collections::HashMap,
        path::{Path, PathBuf},
        rc::Rc,
        time::{Duration, Instant},
    };
    use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
    use windows_core::{Interface, Result, BOOL, HSTRING, PWSTR};
    use wry::{WebView, WebViewExtWindows};

    type Send = Rc<dyn Fn(Signal)>;

    #[derive(Clone)]
    struct Transfer {
        operation: ICoreWebView2DownloadOperation,
        /// Set once a fast download has taken over; nothing is reported then.
        replaced: Rc<Cell<bool>>,
    }

    thread_local! {
        static TRANSFERS: RefCell<HashMap<u64, Transfer>> = RefCell::default();
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetKeyState(key: i32) -> i16;
        fn AllowSetForegroundWindow(process: u32) -> i32;
    }

    unsafe fn text(read: impl FnOnce(*mut PWSTR) -> Result<()>) -> Result<String> {
        let mut value = PWSTR::null();
        read(&mut value)?;
        Ok(take_pwstr(value))
    }

    unsafe fn flag(read: impl FnOnce(*mut BOOL) -> Result<()>) -> Result<bool> {
        let mut value = BOOL::default();
        read(&mut value)?;
        Ok(value.as_bool())
    }

    /// `fast`: whether big downloads should be offered for several connections.
    pub fn watch(view: &WebView, fast: Rc<Cell<bool>>, send: impl Fn(Signal) + 'static) {
        let send: Send = Rc::new(send);
        // Each hook stands alone, so an older engine only loses what it lacks.
        for (what, result) in unsafe {
            [
                ("full screen", fullscreen(view, send.clone())),
                ("downloads", downloads(view, fast, send.clone())),
                ("shortcuts", keys(view, send.clone())),
                ("page menu", menu(view, send)),
            ]
        } {
            if let Err(e) = result {
                eprintln!("{what} unavailable: {e}");
            }
        }
    }

    unsafe fn fullscreen(view: &WebView, send: Send) -> Result<()> {
        let handler = ContainsFullScreenElementChangedEventHandler::create(Box::new(move |core, _| {
            if let Some(core) = core {
                send(Signal::Fullscreen(flag(|v| core.ContainsFullScreenElement(v))?));
            }
            Ok(())
        }));
        view.webview().add_ContainsFullScreenElementChanged(&handler, &mut 0)
    }

    unsafe fn downloads(view: &WebView, fast: Rc<Cell<bool>>, send: Send) -> Result<()> {
        let core = view.webview();
        let handler = DownloadStartingEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else { return Ok(()) };
            let suggested = PathBuf::from(text(|v| args.ResultFilePath(v))?);
            let name = suggested.file_name().map(|n| n.to_string_lossy().into_owned());
            let dir = dirs::download_dir().unwrap_or_else(std::env::temp_dir);
            let path = free_path(&dir, name.as_deref().unwrap_or("download"), Path::exists);
            let operation = args.DownloadOperation()?;
            let url = text(|v| operation.Uri(v))?;
            let mut size = 0;
            operation.TotalBytesToReceive(&mut size)?;
            let offer = fast.get() && size >= WORTH_IT && url.starts_with("http");
            let copy = if offer { own_copy(&path) } else { path.clone() };
            args.SetResultFilePath(&HSTRING::from(copy.as_os_str()))?;
            args.SetHandled(true)?;

            let id = super::new_id();
            let replaced = Rc::new(Cell::new(false));
            TRANSFERS.with_borrow_mut(|t| t.insert(id, Transfer { operation: operation.clone(), replaced: replaced.clone() }));
            let report = {
                let (send, path) = (send.clone(), path.clone());
                Rc::new(move |op: &ICoreWebView2DownloadOperation| -> Result<State> {
                    let (mut received, mut total) = (0, 0);
                    op.BytesReceived(&mut received)?;
                    op.TotalBytesToReceive(&mut total)?;
                    let state = state(op)?;
                    if !replaced.get() {
                        let path = if state == State::Done && copy != path { settle(&copy, &path) } else { path.clone() };
                        send(Signal::Download(Progress { id, path, received, total, state }));
                    }
                    Ok(state)
                })
            };
            report(&operation)?;

            let (tell, last) = (report.clone(), Cell::new(Instant::now()));
            let on_bytes = BytesReceivedChangedEventHandler::create(Box::new(move |op, _| {
                if let Some(op) = op.filter(|_| last.get().elapsed() > Duration::from_millis(250)) {
                    last.set(Instant::now());
                    tell(&op)?;
                }
                Ok(())
            }));
            let on_state = StateChangedEventHandler::create(Box::new(move |op, _| {
                if let Some(op) = op {
                    if matches!(report(&op)?, State::Done | State::Failed) {
                        TRANSFERS.with_borrow_mut(|t| t.remove(&id));
                    }
                }
                Ok(())
            }));
            operation.add_BytesReceivedChanged(&on_bytes, &mut 0)?;
            operation.add_StateChanged(&on_state, &mut 0)?;

            if offer {
                let agent = core.Settings()?.cast::<ICoreWebView2Settings2>().and_then(|s| text(|v| s.UserAgent(v))).unwrap_or_default();
                let (send, address) = (send.clone(), url.clone());
                read_cookies(&core, &url, move |cookies| send(Signal::Offer(Offer { id, url: address, path, size, agent, cookies })))?;
            }
            Ok(())
        }));
        view.webview().cast::<ICoreWebView2_4>()?.add_DownloadStarting(&handler, &mut 0)
    }

    /// The cookies a page at this address would send, as one header value.
    pub fn cookies(view: &WebView, url: &str, found: impl FnOnce(String) + 'static) {
        if let Err(e) = unsafe { read_cookies(&view.webview(), url, found) } {
            eprintln!("cookies: {e}");
        }
    }

    unsafe fn read_cookies(core: &ICoreWebView2, url: &str, found: impl FnOnce(String) + 'static) -> Result<()> {
        let found = Cell::new(Some(found));
        let handler = GetCookiesCompletedHandler::create(Box::new(move |_, list| {
            let mut all = vec![];
            if let Some(list) = list {
                let mut count = 0;
                list.Count(&mut count)?;
                for i in 0..count {
                    let cookie = list.GetValueAtIndex(i)?;
                    all.push(format!("{}={}", text(|v| cookie.Name(v))?, text(|v| cookie.Value(v))?));
                }
            }
            if let Some(found) = found.take() {
                found(all.join("; "));
            }
            Ok(())
        }));
        core.cast::<ICoreWebView2_2>()?.CookieManager()?.GetCookies(&HSTRING::from(url), &handler)
    }

    unsafe fn state(op: &ICoreWebView2DownloadOperation) -> Result<State> {
        let mut state = COREWEBVIEW2_DOWNLOAD_STATE::default();
        op.State(&mut state)?;
        Ok(match state {
            COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS => State::Active,
            COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED => State::Done,
            _ => {
                let mut reason = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON::default();
                op.InterruptReason(&mut reason)?;
                if reason == COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_PAUSED { State::Paused } else { State::Failed }
            }
        })
    }

    pub fn control_download(id: u64, action: &str) {
        // Taken out first: the calls below can report back straight away.
        let Some(Transfer { operation: op, replaced }) = TRANSFERS.with_borrow(|t| t.get(&id).cloned()) else { return };
        if action == "replace" {
            replaced.set(true);
        }
        let result = unsafe {
            match action {
                "pause" => op.Pause(),
                "resume" => op.Resume(),
                _ => op.Cancel(),
            }
        };
        if let Err(e) = result {
            eprintln!("download {action}: {e}");
        }
    }

    unsafe fn keys(view: &WebView, send: Send) -> Result<()> {
        let tell = send.clone();
        let on_key = AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else { return Ok(()) };
            let (mut kind, mut key) = (COREWEBVIEW2_KEY_EVENT_KIND::default(), 0);
            args.KeyEventKind(&mut kind)?;
            args.VirtualKey(&mut key)?;
            let down = kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN || kind == COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN;
            let held = |k| GetKeyState(k) < 0;
            if let Some(name) = down.then(|| super::shortcut(key, held(0x11), held(0x10), held(0x12))).flatten() {
                args.SetHandled(true)?;
                tell(Signal::Key(name));
            }
            Ok(())
        }));
        let on_focus = FocusChangedEventHandler::create(Box::new(move |_, _| {
            send(Signal::Focus);
            Ok(())
        }));
        view.controller().add_AcceleratorKeyPressed(&on_key, &mut 0)?;
        view.controller().add_GotFocus(&on_focus, &mut 0)
    }

    /// Adds Aleyo's entries on top of the engine's own menu.
    unsafe fn menu(view: &WebView, send: Send) -> Result<()> {
        let environment: ICoreWebView2Environment9 = view.environment().cast()?;
        let handler = ContextMenuRequestedEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else { return Ok(()) };
            let (target, items) = (args.ContextMenuTarget()?, args.MenuItems()?);
            let add = |at: u32, label: &str, act: Box<dyn Fn()>| -> Result<()> {
                let item = environment.CreateContextMenuItem(&HSTRING::from(label), None, COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND)?;
                let selected = CustomItemSelectedEventHandler::create(Box::new(move |_, _| {
                    act();
                    Ok(())
                }));
                item.add_CustomItemSelected(&selected, &mut 0)?;
                items.InsertValueAtIndex(at, &item)
            };
            if flag(|v| target.HasSelection(v))? {
                let words = text(|v| target.SelectionText(v))?.split_whitespace().collect::<Vec<_>>().join(" ");
                if !words.is_empty() {
                    let short: String = words.chars().take(30).collect();
                    let dots = if short.len() < words.len() { "…" } else { "" };
                    // A single & would underline the next letter.
                    let label = format!("Search for \"{}{dots}\"", short.replace('&', "&&"));
                    let send = send.clone();
                    add(0, &label, Box::new(move || send(Signal::SearchFor(words.clone()))))?;
                }
            }
            if flag(|v| target.HasLinkUri(v))? {
                let url = text(|v| target.LinkUri(v))?;
                if url.starts_with("http") {
                    for (at, label, private) in [(0, "Open link in new tab", false), (1, "Open link in private tab", true)] {
                        let (send, url) = (send.clone(), url.clone());
                        add(at, label, Box::new(move || send(Signal::OpenLink { url: url.clone(), private })))?;
                    }
                }
            }
            Ok(())
        }));
        view.webview().cast::<ICoreWebView2_11>()?.add_ContextMenuRequested(&handler, &mut 0)
    }

    /// Pauses a hidden page. It keeps its state and wakes when shown again.
    pub fn sleep(view: &WebView) -> bool {
        let attempt = || unsafe {
            let core = view.webview();
            if flag(|v| core.cast::<ICoreWebView2_8>()?.IsDocumentPlayingAudio(v))? {
                return Ok(false);
            }
            let done = TrySuspendCompletedHandler::create(Box::new(|_, _| Ok(())));
            core.cast::<ICoreWebView2_3>()?.TrySuspend(&done).map(|_| true)
        };
        attempt().unwrap_or_else(|e: windows_core::Error| {
            eprintln!("tab stays awake: {e}");
            false
        })
    }

    /// Lets the engine free what a hidden page can do without. It keeps running.
    pub fn save_memory(view: &WebView, on: bool) {
        let level = if on { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW } else { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL };
        let Ok(core) = view.webview().cast::<ICoreWebView2_19>() else { return };
        if let Err(e) = unsafe { core.SetMemoryUsageTargetLevel(level) } {
            eprintln!("memory level: {e}");
        }
    }

    pub fn set_muted(view: &WebView, muted: bool) {
        if let Err(e) = view.webview().cast::<ICoreWebView2_8>().and_then(|v| unsafe { v.SetIsMuted(muted) }) {
            eprintln!("mute: {e}");
        }
    }

    pub fn pick(title: &str, kind: Option<(&str, &[&str])>) -> Option<PathBuf> {
        let dialog = rfd::FileDialog::new().set_title(title);
        match kind {
            Some((name, extensions)) => dialog.add_filter(name, extensions).pick_file(),
            None => dialog.pick_folder(),
        }
    }

    /// Shows a file in the system file manager without opening it.
    pub fn reveal(path: &Path) -> std::io::Result<()> {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("explorer").raw_arg(format!("/select,\"{}\"", path.display())).spawn().map(drop)
    }

    /// Deletes stored data of every site. `done` gets whether it worked.
    pub fn clear(view: &WebView, what: Clear, done: impl FnOnce(bool) + std::marker::Send + 'static) {
        let done = Rc::new(Cell::new(Some(done)));
        let later = done.clone();
        let attempt = || unsafe {
            let profile = view.webview().cast::<ICoreWebView2_13>()?.Profile()?.cast::<ICoreWebView2Profile2>()?;
            let mut kinds = COREWEBVIEW2_BROWSING_DATA_KINDS(0);
            if what.cookies {
                kinds.0 |= COREWEBVIEW2_BROWSING_DATA_KINDS_ALL_SITE.0;
            }
            if what.cache {
                kinds.0 |= COREWEBVIEW2_BROWSING_DATA_KINDS_DISK_CACHE.0 | COREWEBVIEW2_BROWSING_DATA_KINDS_CACHE_STORAGE.0;
            }
            let handler = ClearBrowsingDataCompletedHandler::create(Box::new(move |code| {
                if let Some(done) = later.take() {
                    done(code.is_ok());
                }
                Ok(())
            }));
            if what.since == 0 {
                profile.ClearBrowsingData(kinds, &handler)
            } else {
                // Ends tomorrow, in case a clock is slightly off.
                profile.ClearBrowsingDataInTimeRange(kinds, what.since as f64, crate::browser::now() as f64 + 86_400.0, &handler)
            }
        };
        if let Err(e) = attempt() {
            eprintln!("delete data: {e}");
            if let Some(done) = done.take() {
                done(false);
            }
        }
    }

    /// Deletes the cookies one page would send. `done` runs afterwards.
    pub fn forget_cookies(view: &WebView, url: &str, done: impl FnOnce() + 'static) {
        let attempt = || unsafe {
            let manager = view.webview().cast::<ICoreWebView2_2>()?.CookieManager()?;
            let (deleter, done) = (manager.clone(), Cell::new(Some(done)));
            let handler = GetCookiesCompletedHandler::create(Box::new(move |_, list| {
                if let Some(list) = list {
                    let mut count = 0;
                    list.Count(&mut count)?;
                    for i in 0..count {
                        deleter.DeleteCookie(&list.GetValueAtIndex(i)?)?;
                    }
                }
                if let Some(done) = done.take() {
                    done();
                }
                Ok(())
            }));
            manager.GetCookies(&HSTRING::from(url), &handler)
        };
        if let Err(e) = attempt() {
            eprintln!("cookies: {e}");
        }
    }

    /// Windows only lets the user make this choice, so this opens its settings.
    pub fn choose_default_browser() -> std::io::Result<()> {
        std::process::Command::new("explorer").arg("ms-settings:defaultapps?registeredAppUser=Aleyo").spawn().map(drop)
    }

    /// Lets the Aleyo that is already running come to the front.
    pub fn allow_foreground() {
        const ANY: u32 = u32::MAX;
        unsafe { AllowSetForegroundWindow(ANY) };
    }
}

/// Maps a Windows virtual key to a shortcut name, matching `ui/keys.js`.
#[cfg_attr(not(windows), allow(dead_code))]
fn shortcut(key: u32, ctrl: bool, shift: bool, alt: bool) -> Option<&'static str> {
    const TABS: [&str; 8] = ["tab_1", "tab_2", "tab_3", "tab_4", "tab_5", "tab_6", "tab_7", "tab_8"];
    Some(match (ctrl, shift, alt, key) {
        (false, false, false, 0x75) | (false, false, true, 0x44) => "address", // F6, Alt+D
        (false, false, false, 0x7A) => "fullscreen",                           // F11
        (true, false, false, 0x54) => "new_tab",
        (true, false, false, 0x57) => "close_tab",
        (true, false, false, 0x4C) => "address",
        (true, false, false, 0x44) => "bookmark",
        (true, false, false, 0x48) => "history",
        (true, false, false, 0x4A) => "downloads",
        (true, false, false, 0x46) => "find",
        (true, false, false, 0x09 | 0x22) => "next_tab",
        (true, true, false, 0x09) | (true, false, false, 0x21) => "prev_tab",
        (true, true, false, 0x54) => "reopen_tab",
        (true, true, false, 0x4E) => "private_window",
        (true, true, false, 0x50) => "private_tab",
        (true, true, false, 0x2E) => "clear_data",
        (true, true, false, 0x42) => "bookmark_bar",
        (true, true, false, 0x4F) => "bookmarks",
        (true, true, false, 0x58) => "extensions",
        (true, _, false, 0xBB | 0x6B) => "zoom_in",
        (true, false, false, 0xBD | 0x6D) => "zoom_out",
        (true, false, false, 0x30 | 0x60) => "zoom_reset",
        (true, false, false, 0x39) => "last_tab",
        (true, false, false, 0x31..=0x38) => TABS[(key - 0x31) as usize],
        _ => return None,
    })
}

/// Enough of the same on Linux to run and test the app during development.
#[cfg(target_os = "linux")]
mod platform {
    use super::{own_copy, settle, Clear, Offer, Progress, Signal, State};
    use crate::{store::free_path, turbo::WORTH_IT};
    use std::{cell::{Cell, RefCell}, collections::HashMap, path::{Path, PathBuf}, rc::Rc};
    use webkit2gtk::{CookieManagerExt, DownloadExt, SettingsExt, URIRequestExt, URIResponseExt, WebContextExt, WebViewExt};
    use wry::{WebView, WebViewExtUnix};

    thread_local! {
        static TRANSFERS: RefCell<HashMap<u64, (webkit2gtk::Download, Rc<Cell<bool>>)>> = RefCell::default();
    }

    pub fn watch(view: &WebView, fast: Rc<Cell<bool>>, send: impl Fn(Signal) + 'static) {
        let send = Rc::new(send);
        downloads(view, fast, send.clone());
        let tell = send.clone();
        view.webview().connect_enter_fullscreen(move |_| {
            tell(Signal::Fullscreen(true));
            true
        });
        view.webview().connect_leave_fullscreen(move |_| {
            send(Signal::Fullscreen(false));
            true
        });
    }
    fn downloads(view: &WebView, fast: Rc<Cell<bool>>, send: Rc<impl Fn(Signal) + 'static>) {
        let mine = view.webview();
        let Some(context) = mine.context() else { return };
        context.connect_download_started(move |_, download| {
            if download.web_view().as_ref() != Some(&mine) {
                return;
            }
            let id = super::new_id();
            let replaced = Rc::new(Cell::new(false));
            TRANSFERS.with_borrow_mut(|t| t.insert(id, (download.clone(), replaced.clone())));
            // Named from the address: this WebKit never asks where to save.
            let url = download.request().and_then(|r| r.uri()).unwrap_or_default().to_string();
            let name = url.split(['?', '#']).next().and_then(|u| u.rsplit('/').next()).unwrap_or("download");
            let dir = dirs::download_dir().unwrap_or_else(std::env::temp_dir);
            let path = free_path(&dir, name, Path::exists);
            let copy = own_copy(&path);
            download.set_destination(&copy.to_string_lossy());
            let report = {
                let (send, path) = (send.clone(), path.clone());
                move |d: &webkit2gtk::Download, state: State| {
                    if replaced.get() {
                        return;
                    }
                    let total = d.response().map_or(0, |r| r.content_length() as i64);
                    // Some versions save under the site's name instead of the one set above.
                    let saved = d.destination().map(|s| PathBuf::from(s.trim_start_matches("file://"))).unwrap_or_default();
                    let path = match state {
                        State::Done if saved == copy => settle(&copy, &path),
                        State::Done => saved,
                        _ => path.clone(),
                    };
                    send(Signal::Download(Progress { id, path, received: d.received_data_length() as i64, total, state }));
                }
            };
            let (fast, send, mine, asked) = (fast.clone(), send.clone(), mine.clone(), Cell::new(false));
            let tell = report.clone();
            download.connect_received_data(move |d, _| {
                let size = d.response().map_or(0, |r| r.content_length() as i64);
                if asked.replace(true) || !fast.get() || size < WORTH_IT || !url.starts_with("http") {
                    return;
                }
                tell(d, State::Active);
                let agent = WebViewExt::settings(&mine).and_then(|s| s.user_agent()).unwrap_or_default().to_string();
                let (send, address, path) = (send.clone(), url.clone(), path.clone());
                read_cookies(&mine, &url, move |cookies| send(Signal::Offer(Offer { id, url: address, path, size, agent, cookies })));
            });
            let failed = Rc::new(Cell::new(false));
            let (tell, last) = (report.clone(), Cell::new(std::time::Instant::now()));
            download.connect_received_data(move |d, _| {
                if last.get().elapsed().as_millis() > 250 {
                    last.set(std::time::Instant::now());
                    tell(d, State::Active);
                }
            });
            let (tell, flag) = (report.clone(), failed.clone());
            download.connect_failed(move |d, _| {
                flag.set(true);
                tell(d, State::Failed);
            });
            download.connect_finished(move |d| {
                TRANSFERS.with_borrow_mut(|t| t.remove(&id));
                if !failed.get() {
                    report(d, State::Done);
                }
            });
        });
    }

    pub fn cookies(view: &WebView, url: &str, found: impl FnOnce(String) + 'static) {
        read_cookies(&view.webview(), url, found);
    }

    fn read_cookies(view: &webkit2gtk::WebView, url: &str, found: impl FnOnce(String) + 'static) {
        let Some(manager) = view.context().and_then(|c| c.cookie_manager()) else { return found(String::new()) };
        manager.cookies(url, None::<&gtk::gio::Cancellable>, move |all| {
            let all = all.unwrap_or_default().into_iter();
            let pairs: Vec<_> = all.map(|mut c| format!("{}={}", c.name().unwrap_or_default(), c.value().unwrap_or_default())).collect();
            found(pairs.join("; "));
        });
    }

    pub fn clear(view: &WebView, what: Clear, done: impl FnOnce(bool) + std::marker::Send + 'static) {
        use webkit2gtk::{WebsiteDataManagerExtManual, WebsiteDataTypes as Kind};
        let Some(manager) = view.webview().website_data_manager() else { return done(false) };
        let mut kinds = Kind::empty();
        if what.cookies {
            kinds |= Kind::COOKIES | Kind::LOCAL_STORAGE | Kind::SESSION_STORAGE | Kind::INDEXEDDB_DATABASES;
        }
        if what.cache {
            kinds |= Kind::MEMORY_CACHE | Kind::DISK_CACHE | Kind::DOM_CACHE;
        }
        let span = if what.since == 0 { 0 } else { crate::browser::now().saturating_sub(what.since) };
        let span = gtk::glib::TimeSpan::from_seconds(span as i64);
        manager.clear(kinds, span, None::<&gtk::gio::Cancellable>, move |r| done(r.is_ok()));
    }

    pub fn forget_cookies(view: &WebView, url: &str, done: impl FnOnce() + 'static) {
        let Some(manager) = view.webview().context().and_then(|c| c.cookie_manager()) else { return done() };
        let deleter = manager.clone();
        manager.cookies(url, None::<&gtk::gio::Cancellable>, move |all| {
            for mut cookie in all.unwrap_or_default() {
                deleter.delete_cookie(&mut cookie, None::<&gtk::gio::Cancellable>, |_| {});
            }
            done();
        });
    }

    /// WebKit cannot pause, so only stopping works here.
    pub fn control_download(id: u64, action: &str) {
        let Some((download, replaced)) = TRANSFERS.with_borrow(|t| t.get(&id).cloned()) else { return };
        if action == "replace" {
            replaced.set(true);
        }
        if matches!(action, "replace" | "cancel") {
            download.cancel();
        }
    }
    pub fn sleep(_: &WebView) -> bool {
        true
    }
    pub fn save_memory(_: &WebView, _: bool) {}
    pub fn set_muted(view: &WebView, muted: bool) {
        view.webview().set_is_muted(muted);
    }
    pub fn pick(_: &str, kind: Option<(&str, &[&str])>) -> Option<PathBuf> {
        let bookmarks = kind.is_some_and(|k| k.1.contains(&"html"));
        std::env::var_os(if bookmarks { "ALEYO_PICK_HTML" } else { "ALEYO_PICK" }).map(PathBuf::from)
    }
    pub fn reveal(path: &Path) -> std::io::Result<()> {
        std::process::Command::new("xdg-open").arg(path.parent().unwrap_or(path)).spawn().map(drop)
    }
    pub fn choose_default_browser() -> std::io::Result<()> {
        Ok(())
    }
    pub fn allow_foreground() {}
}

/// The Mac version, on Apple's own web engine. Downloads are fetched by Aleyo's
/// fast engine (see `Signal::Fetch`); full screen is WebKit's own.
#[cfg(target_os = "macos")]
mod platform {
    use super::Clear;
    use block2::RcBlock;
    use objc2_foundation::{NSArray, NSDate, NSHTTPCookie, NSSet, NSString};
    use objc2_web_kit::*;
    use std::{
        cell::{Cell, RefCell},
        path::{Path, PathBuf},
        ptr::NonNull,
        rc::Rc,
    };
    use wry::{WebView, WebViewExtMacOS};

    pub const AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15";

    pub fn watch(view: &WebView, _: Rc<Cell<bool>>, _: impl Fn(super::Signal) + 'static) {
        // Lets players such as YouTube's fill the screen.
        unsafe { view.webview().configuration().preferences().setElementFullscreenEnabled(true) };
    }

    /// Where a download from `url` goes: the Downloads folder, under the
    /// address's last part.
    pub fn download_path(url: &str) -> PathBuf {
        let name = url.split(['?', '#']).next().and_then(|u| u.rsplit('/').next()).filter(|n| !n.is_empty()).unwrap_or("download");
        let dir = dirs::download_dir().unwrap_or_else(std::env::temp_dir);
        crate::store::free_path(&dir, name, Path::exists)
    }

    fn host_of(url: &str) -> String {
        url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_lowercase)).unwrap_or_default()
    }

    /// A cookie for `.example.com` or `example.com` belongs to `www.example.com`.
    fn belongs(cookie: &NSHTTPCookie, host: &str) -> bool {
        let domain = cookie.domain().to_string().to_lowercase();
        let domain = domain.trim_start_matches('.');
        !domain.is_empty() && (host == domain || host.ends_with(&format!(".{domain}")))
    }

    fn with_cookies(view: &WebView, url: &str, found: impl FnOnce(Vec<objc2::rc::Retained<NSHTTPCookie>>) + 'static) {
        let host = host_of(url);
        let found = RefCell::new(Some(found));
        let block = RcBlock::new(move |all: NonNull<NSArray<NSHTTPCookie>>| {
            let all = unsafe { all.as_ref() };
            let mine = all.to_vec().into_iter().filter(|c| belongs(c, &host)).collect();
            if let Some(found) = found.borrow_mut().take() {
                found(mine);
            }
        });
        unsafe { view.webview().configuration().websiteDataStore().httpCookieStore().getAllCookies(&block) };
    }

    pub fn cookies(view: &WebView, url: &str, found: impl FnOnce(String) + 'static) {
        with_cookies(view, url, move |all| {
            let pairs: Vec<_> = all.iter().map(|c| format!("{}={}", c.name(), c.value())).collect();
            found(pairs.join("; "));
        });
    }

    pub fn forget_cookies(view: &WebView, url: &str, done: impl FnOnce() + 'static) {
        let store = unsafe { view.webview().configuration().websiteDataStore().httpCookieStore() };
        with_cookies(view, url, move |all| {
            for cookie in &all {
                unsafe { store.deleteCookie_completionHandler(cookie, None) };
            }
            done();
        });
    }

    pub fn clear(view: &WebView, what: Clear, done: impl FnOnce(bool) + std::marker::Send + 'static) {
        let mut kinds: Vec<&NSString> = Vec::new();
        unsafe {
            if what.cookies {
                kinds.extend([WKWebsiteDataTypeCookies, WKWebsiteDataTypeLocalStorage, WKWebsiteDataTypeSessionStorage, WKWebsiteDataTypeIndexedDBDatabases]);
            }
            if what.cache {
                kinds.extend([WKWebsiteDataTypeMemoryCache, WKWebsiteDataTypeDiskCache, WKWebsiteDataTypeFetchCache]);
            }
        }
        let since = if what.since == 0 { NSDate::distantPast() } else { NSDate::dateWithTimeIntervalSince1970(what.since as f64) };
        let done = RefCell::new(Some(done));
        let block = RcBlock::new(move || {
            if let Some(done) = done.borrow_mut().take() {
                done(true);
            }
        });
        let kinds = NSSet::from_slice(&kinds);
        unsafe { view.webview().configuration().websiteDataStore().removeDataOfTypes_modifiedSince_completionHandler(&kinds, &since, &block) };
    }

    /// Aleyo's own engine does every download here; WebKit's are never kept.
    pub fn control_download(_: u64, _: &str) {}
    pub fn sleep(_: &WebView) -> bool {
        true
    }
    pub fn save_memory(_: &WebView, _: bool) {}
    /// WebKit has no switch for this on the Mac, so the page's players are muted.
    pub fn set_muted(view: &WebView, muted: bool) {
        let script = format!("document.querySelectorAll('video,audio').forEach(m => m.muted = {muted})");
        if let Err(e) = view.evaluate_script(&script) {
            eprintln!("mute: {e}");
        }
    }
    pub fn pick(title: &str, kind: Option<(&str, &[&str])>) -> Option<PathBuf> {
        let dialog = rfd::FileDialog::new().set_title(title);
        match kind {
            Some((name, extensions)) => dialog.add_filter(name, extensions).pick_file(),
            None => dialog.pick_folder(),
        }
    }
    pub fn reveal(path: &Path) -> std::io::Result<()> {
        std::process::Command::new("open").arg("-R").arg(path).spawn().map(drop)
    }
    /// macOS asks the user itself; this opens the setting.
    pub fn choose_default_browser() -> std::io::Result<()> {
        std::process::Command::new("open").arg("x-apple.systempreferences:com.apple.Desktop-Settings.extension").spawn().map(drop)
    }
    pub fn allow_foreground() {}
}

#[cfg(test)]
mod tests {
    use super::shortcut;

    #[test]
    fn keys_map_to_names() {
        assert_eq!(shortcut(0x54, true, false, false), Some("new_tab"));
        assert_eq!(shortcut(0x54, true, true, false), Some("reopen_tab"));
        assert_eq!(shortcut(0x33, true, false, false), Some("tab_3"));
        assert_eq!(shortcut(0x54, false, false, false), None);
        // AltGr arrives as Ctrl+Alt and types letters on many keyboards.
        assert_eq!(shortcut(0x4C, true, false, true), None);
    }
}
