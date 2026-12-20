//! Ad and tracker blocking. The rules are EasyList and EasyPrivacy, matched by
//! the `adblock` crate. Requests are stopped by the engine hook in `watch`;
//! leftover ad boxes are hidden with CSS.
use adblock::{lists::ParseOptions, request::Request, Engine, FilterSet};
use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, SystemTime},
};

/// File name, address, and which choice turns it on.
const LISTS: [(&str, &str, List); 4] = [
    ("easylist.txt", "https://easylist.to/easylist/easylist.txt", List::Always),
    ("easyprivacy.txt", "https://easylist.to/easylist/easyprivacy.txt", List::Always),
    ("cookies.txt", "https://secure.fanboy.co.nz/fanboy-cookiemonster.txt", List::CookieNotices),
    ("social.txt", "https://easylist.to/easylist/fanboy-social.txt", List::Social),
];

#[derive(Clone, Copy)]
enum List {
    Always,
    CookieNotices,
    Social,
}

/// The optional lists the user wants.
#[derive(Clone, Copy, PartialEq, Default)]
pub struct Extras {
    pub cookie_notices: bool,
    pub social: bool,
}

impl Extras {
    fn lists(self) -> impl Iterator<Item = (&'static str, &'static str)> {
        let wanted = move |l: &List| match l {
            List::Always => true,
            List::CookieNotices => self.cookie_notices,
            List::Social => self.social,
        };
        LISTS.into_iter().filter(move |(_, _, l)| wanted(l)).map(|(name, url, _)| (name, url))
    }
}

const REFRESH: Duration = Duration::from_secs(4 * 24 * 3600);

/// Used until the first download finishes.
const STARTER: &str = "||doubleclick.net^$third-party
||googlesyndication.com^$third-party
||googleadservices.com^$third-party
||google-analytics.com^$third-party
||googletagservices.com^$third-party
||amazon-adsystem.com^$third-party
||adnxs.com^$third-party
||criteo.com^$third-party
||taboola.com^$third-party
||outbrain.com^$third-party
||scorecardresearch.com^$third-party";

pub struct Shield {
    engine: RefCell<Engine>,
    pub on: Cell<bool>,
    /// Sites where the user switched blocking off.
    pub paused: RefCell<HashSet<String>>,
}

impl Shield {
    pub fn new(on: bool, paused: impl IntoIterator<Item = String>) -> Self {
        Self {
            engine: RefCell::new(Engine::new_with_list_text(STARTER)),
            on: Cell::new(on),
            paused: RefCell::new(paused.into_iter().collect()),
        }
    }

    pub fn replace(&self, engine: Engine) {
        *self.engine.borrow_mut() = engine;
    }

    pub fn active_on(&self, page: &str) -> bool {
        self.on.get() && page.starts_with("http") && !self.paused.borrow().contains(&site(page))
    }

    /// `kind` is a filter-list type such as "script", "image" or "sub_frame".
    pub fn blocks(&self, url: &str, page: &str, kind: &str) -> bool {
        self.active_on(page)
            && Request::new(url, page, kind, "GET")
                .is_ok_and(|r| self.engine.borrow().check_network_request(&r).should_block())
    }

    /// A script that hides the ad boxes known for this address.
    pub fn hide_known(&self, page: &str) -> Option<String> {
        if !self.active_on(page) {
            return None;
        }
        hide(self.engine.borrow().url_cosmetic_resources(page).hide_selectors)
    }

    /// The same for general rules, given `[classes, ids]` found on the page.
    pub fn hide_seen(&self, page: &str, found: &str) -> Option<String> {
        let (classes, ids): (Vec<String>, Vec<String>) = serde_json::from_str(found).ok()?;
        let engine = self.engine.borrow();
        let rules = engine.url_cosmetic_resources(page);
        if !self.active_on(page) || rules.generichide {
            return None;
        }
        hide(engine.hidden_class_id_selectors(classes, ids, &rules.exceptions))
    }
}

/// Collects class names and ids for `hide_seen`.
pub const LOOK: &str = "(() => {
  const classes = new Set(), ids = new Set();
  for (const e of document.querySelectorAll('[class],[id]')) {
    if (e.id) ids.add(String(e.id));
    for (const c of e.classList) classes.add(c);
    if (classes.size + ids.size > 8000) break;
  }
  return [[...classes], [...ids]];
})()";

/// A constructed stylesheet works even where the page forbids inline styles.
fn hide(selectors: impl IntoIterator<Item = String>) -> Option<String> {
    let css: String = selectors.into_iter().map(|s| format!("{s}{{display:none!important}}\n")).collect();
    (!css.is_empty()).then(|| {
        format!(
            "(() => {{ const s = new CSSStyleSheet(); s.replaceSync({}); \
             document.adoptedStyleSheets = [...document.adoptedStyleSheets, s]; }})()",
            serde_json::json!(css)
        )
    })
}

/// The host of an address without "www.".
pub fn site(url: &str) -> String {
    let host = url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_lowercase)).unwrap_or_default();
    host.strip_prefix("www.").map(Into::into).unwrap_or(host)
}

/// Downloads missing or old lists, now and then every few days, on its own
/// thread. Send new `Extras` to change the choice of lists.
/// `ready` returns false once the app is gone.
pub fn keep_fresh(dir: PathBuf, mut extras: Extras, ready: impl Fn(Engine) -> bool + Send + 'static) -> mpsc::Sender<Extras> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut changed = false;
        loop {
            let mut wait = Duration::from_secs(6 * 3600);
            for (name, url) in extras.lists() {
                let path = dir.join(name);
                if !stale(&path) {
                    continue;
                }
                match download(url, &path) {
                    Ok(()) => changed = true,
                    Err(e) => {
                        eprintln!("{url}: {e}");
                        wait = Duration::from_secs(600);
                    }
                }
            }
            if changed && build(&dir, extras).is_some_and(|engine| !ready(engine)) {
                return;
            }
            changed = match rx.recv_timeout(wait) {
                Ok(new) => {
                    extras = new;
                    true
                }
                Err(mpsc::RecvTimeoutError::Timeout) => false,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            };
        }
    });
    tx
}

fn stale(path: &Path) -> bool {
    let age = fs::metadata(path).and_then(|m| m.modified()).map(|t| SystemTime::now().duration_since(t));
    !matches!(age, Ok(Ok(age)) if age < REFRESH)
}

fn download(url: &str, path: &Path) -> io::Result<()> {
    let mut response = ureq::get(url).call().map_err(io::Error::other)?;
    let text = response.body_mut().with_config().limit(30 << 20).read_to_string().map_err(io::Error::other)?;
    // An error page must not replace a good list.
    if !text.starts_with("[Adblock") || text.len() < 50_000 {
        return Err(io::Error::other("that is not a filter list"));
    }
    fs::create_dir_all(path.parent().expect("inside the data folder"))?;
    fs::write(path.with_extension("tmp"), text)?;
    fs::rename(path.with_extension("tmp"), path)
}

/// Reads the saved lists. Takes under a tenth of a second.
pub fn build(dir: &Path, extras: Extras) -> Option<Engine> {
    let mut set = FilterSet::new(false);
    let mut any = false;
    for (name, _) in extras.lists() {
        if let Ok(text) = fs::read_to_string(dir.join(name)) {
            set.add_filter_list(text, ParseOptions::default());
            any = true;
        }
    }
    any.then(|| Engine::new_with_filter_set(set))
}

pub use hook::watch;

#[cfg(windows)]
#[allow(unsafe_op_in_unsafe_fn)] // Almost every line is a call into the engine.
mod hook {
    use super::Shield;
    use std::rc::Rc;
    use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
    use windows_core::{w, Interface, Result, PWSTR};
    use wry::{WebView, WebViewExtWindows};

    /// Stops blocked requests in this view and calls `blocked` for each.
    pub fn watch(view: &WebView, shield: Rc<Shield>, blocked: impl Fn() + 'static) {
        if let Err(e) = unsafe { attach(view, shield, Rc::new(blocked)) } {
            eprintln!("ad blocking is off in this tab: {e}");
        }
    }

    unsafe fn attach(view: &WebView, shield: Rc<Shield>, blocked: Rc<dyn Fn()>) -> Result<()> {
        let (core, environment) = (view.webview(), view.environment());
        let all = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL;
        match core.cast::<ICoreWebView2_22>() {
            // Also covers requests made inside frames and workers.
            Ok(core) => core.AddWebResourceRequestedFilterWithRequestSourceKinds(
                w!("*"),
                all,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
            )?,
            Err(_) => core.AddWebResourceRequestedFilter(w!("*"), all)?,
        }
        let (guard, count) = (shield.clone(), blocked.clone());
        let on_request = WebResourceRequestedEventHandler::create(Box::new(move |core, args| {
            let (Some(core), Some(args)) = (core, args) else { return Ok(()) };
            let mut context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT::default();
            args.ResourceContext(&mut context)?;
            let Some(kind) = kind(context) else { return Ok(()) };
            let mut url = PWSTR::null();
            args.Request()?.Uri(&mut url)?;
            if guard.blocks(&take_pwstr(url), &source(&core)?, kind) {
                args.SetResponse(&environment.CreateWebResourceResponse(None, 403, w!("Blocked"), w!(""))?)?;
                count();
            }
            Ok(())
        }));
        let on_frame = NavigationStartingEventHandler::create(Box::new(move |core, args| {
            let (Some(core), Some(args)) = (core, args) else { return Ok(()) };
            let mut url = PWSTR::null();
            args.Uri(&mut url)?;
            if shield.blocks(&take_pwstr(url), &source(&core)?, "sub_frame") {
                args.SetCancel(true)?;
                blocked();
            }
            Ok(())
        }));
        let mut token = 0;
        core.add_WebResourceRequested(&on_request, &mut token)?;
        core.add_FrameNavigationStarting(&on_frame, &mut token)
    }

    unsafe fn source(core: &ICoreWebView2) -> Result<String> {
        let mut url = PWSTR::null();
        core.Source(&mut url)?;
        Ok(take_pwstr(url))
    }

    fn kind(context: COREWEBVIEW2_WEB_RESOURCE_CONTEXT) -> Option<&'static str> {
        Some(match context {
            // Pages the user opens, and frames, which `on_frame` handles.
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT => return None,
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET => "stylesheet",
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE => "image",
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA => "media",
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT => "font",
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT => "script",
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST
            | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH => "xmlhttprequest",
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_WEBSOCKET => "websocket",
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_PING => "ping",
            _ => "other",
        })
    }
}

/// On Linux requests are only counted, not stopped, so the screens can be tested.
#[cfg(target_os = "linux")]
mod hook {
    use super::Shield;
    use std::rc::Rc;
    use webkit2gtk::{URIRequestExt, WebViewExt};
    use wry::{WebView, WebViewExtUnix};

    pub fn watch(view: &WebView, shield: Rc<Shield>, blocked: impl Fn() + 'static) {
        view.webview().connect_resource_load_started(move |view, _, request| {
            let (url, page) = (request.uri().unwrap_or_default(), view.uri().unwrap_or_default());
            if shield.blocks(&url, &page, "script") {
                blocked();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starter_rules_block_third_party_ads_only() {
        let s = Shield::new(true, []);
        let ad = "https://securepubads.g.doubleclick.net/tag/js/gpt.js";
        assert!(s.blocks(ad, "https://news.example/", "script"));
        assert!(!s.blocks("https://news.example/app.js", "https://news.example/", "script"));
        assert!(!s.blocks("https://doubleclick.net/a.js", "https://www.doubleclick.net/", "script"));
        s.paused.borrow_mut().insert("news.example".into());
        assert!(!s.blocks(ad, "https://www.news.example/story", "script"));
        s.paused.borrow_mut().clear();
        s.on.set(false);
        assert!(!s.blocks(ad, "https://news.example/", "script"));
    }

    #[test]
    fn ad_boxes_are_hidden() {
        let s = Shield::new(true, []);
        s.replace(Engine::new_with_list_text("##.ad-banner\nshop.example##.promo\nquiet.example#@#.ad-banner"));
        let found = r#"[["ad-banner","story"],["main"]]"#;
        assert!(s.hide_seen("https://a.example/", found).unwrap().contains(".ad-banner{display:none"));
        assert!(s.hide_seen("https://quiet.example/", found).is_none());
        assert!(s.hide_known("https://shop.example/").unwrap().contains(".promo"));
        assert!(s.hide_seen("https://a.example/", "not json").is_none());
    }

    /// Needs the network: cargo test -- --ignored
    #[test]
    #[ignore]
    fn real_lists() {
        let dir = std::env::temp_dir().join("aleyo-lists");
        let all = Extras { cookie_notices: true, social: true };
        for (name, url) in all.lists() {
            download(url, &dir.join(name)).unwrap();
        }
        let t = std::time::Instant::now();
        let s = Shield::new(true, []);
        s.replace(build(&dir, all).unwrap());
        println!("built in {:?}", t.elapsed());
        let page = "https://www.example-news.com/";
        for (url, kind, want) in [
            ("https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js", "script", true),
            ("https://www.google-analytics.com/analytics.js", "script", true),
            ("https://static.criteo.net/js/ld/ld.js", "script", true),
            ("https://tpc.googlesyndication.com/safeframe/1-0-40/html/container.html", "sub_frame", true),
            ("https://cdn.jsdelivr.net/npm/vue@3", "script", false),
            ("https://fonts.gstatic.com/s/inter/v13/a.woff2", "font", false),
            ("https://www.example-news.com/main.css", "stylesheet", false),
        ] {
            assert_eq!(s.blocks(url, page, kind), want, "{url}");
        }
        let t = std::time::Instant::now();
        for i in 0..10_000 {
            s.blocks(&format!("https://cdn{i}.example.com/a/{i}.js"), page, "script");
        }
        println!("{:?} per request", t.elapsed() / 10_000);
    }
}
