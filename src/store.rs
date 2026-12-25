//! Everything kept on disk: settings, bookmarks, session, history.
use crate::{extensions::Extension, torrent, turbo::Unfinished};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{collections::HashMap, fs, path::{Path, PathBuf}};

const HISTORY_CAP: usize = 3000;

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Page {
    pub url: String,
    pub title: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Bookmark {
    #[serde(flatten)]
    pub page: Page,
    /// Empty for bookmarks outside any folder.
    #[serde(default)]
    pub folder: String,
}

/// A tab as it was when Aleyo closed.
#[derive(Serialize, Deserialize, Clone)]
pub struct SavedTab {
    #[serde(flatten)]
    pub page: Page,
    #[serde(default)]
    pub group: Option<u32>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Group {
    pub id: u32,
    pub name: String,
    pub color: u8,
    pub folded: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Visit {
    pub url: String,
    pub title: String,
    /// Unix seconds of the latest visit.
    pub at: u64,
    pub count: u32,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Settings {
    pub engine: String,
    pub theme: String,
    pub restore: bool,
    pub bookmark_bar: bool,
    /// "side" or "top".
    pub tabs: String,
    pub slim: bool,
    pub accent: String,
    pub block_ads: bool,
    /// Extra filter lists.
    pub block_cookie_notices: bool,
    pub block_social: bool,
    /// Sends typed text to the search engine, so it starts off.
    pub live_suggestions: bool,
    pub sleep_tabs: bool,
    /// Several connections for big downloads, and how many.
    pub fast_downloads: bool,
    pub connections: u32,
    /// Keep uploading after a torrent finishes.
    pub share_torrents: bool,
    /// A scene name from the interface, or "picture" for the user's own.
    pub background: String,
    /// Stop blocking on a site whose page refuses to open with ads blocked.
    pub unblock_when_asked: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            engine: "DuckDuckGo".into(), theme: "system".into(), restore: true,
            bookmark_bar: true, tabs: "side".into(), slim: false, accent: "teal".into(),
            block_ads: true,
            block_cookie_notices: false,
            block_social: false,
            live_suggestions: false,
            sleep_tabs: true,
            fast_downloads: true,
            connections: 8,
            share_torrents: false,
            background: "wander".into(),
            unblock_when_asked: true,
        }
    }
}

impl Settings {
    /// The green looks that Fernway started with became Aleyo's own.
    fn rename_fernway_looks(&mut self) {
        if self.background == "hills" {
            self.background = "wander".into();
        }
        if self.accent == "fern" {
            self.accent = "teal".into();
        }
    }
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Profile {
    pub settings: Settings,
    pub bookmarks: Vec<Bookmark>,
    pub session: Vec<SavedTab>,
    pub groups: Vec<Group>,
    /// Site icons by host.
    pub icons: HashMap<String, String>,
    pub session_active: usize,
    /// How many tabs at the start of `session` are pinned.
    pub session_pinned: usize,
    /// Sites where ad blocking is switched off.
    pub shield_paused: Vec<String>,
    pub extensions: Vec<Extension>,
    pub unfinished: Vec<Unfinished>,
    pub torrents: Vec<torrent::Saved>,
}

pub struct Store {
    dir: PathBuf,
    /// Lists and pictures shared with the profile a private window came from.
    shared: PathBuf,
    /// False in a private window: nothing is written.
    keep: bool,
    pub profile: Profile,
    /// Newest first, one entry per URL.
    pub history: Vec<Visit>,
    /// History has changed since it was last written.
    unsaved: bool,
}

impl Store {
    pub fn open(dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(&dir);
        let mut profile: Profile = read(&dir.join("profile.json"));
        profile.settings.rename_fernway_looks();
        Self { profile, history: read(&dir.join("history.json")), shared: dir.clone(), keep: true, unsaved: false, dir }
    }

    /// For a private window: the settings and bookmarks of `from`, and no more.
    pub fn private(from: PathBuf, dir: PathBuf) -> Self {
        let Profile { mut settings, bookmarks, shield_paused, icons, .. } = read(&from.join("profile.json"));
        settings.rename_fernway_looks();
        let profile = Profile { settings, bookmarks, shield_paused, icons, ..Profile::default() };
        Self { profile, history: vec![], shared: from, keep: false, unsaved: false, dir }
    }

    /// The user's own home page picture, whatever its kind.
    pub fn picture(&self) -> PathBuf {
        self.shared.join("home-picture")
    }

    pub fn torrents_dir(&self) -> PathBuf {
        self.dir.join("torrents")
    }

    pub fn filters_dir(&self) -> PathBuf {
        self.shared.join("filters")
    }

    pub fn new_extension_dir(&self, name: &str) -> PathBuf {
        self.dir.join("extensions").join(name)
    }

    pub fn save_profile(&self) {
        if self.keep {
            write(&self.dir.join("profile.json"), &self.profile);
        }
    }

    /// Written now and then, not at every visit: it is one big file.
    pub fn save_history(&mut self) {
        if self.keep && std::mem::take(&mut self.unsaved) {
            write(&self.dir.join("history.json"), &self.history);
        }
    }

    pub fn visit(&mut self, url: &str, title: &str, at: u64) {
        let count = match self.history.iter().position(|v| v.url == url) {
            Some(i) => self.history.remove(i).count + 1,
            None => 1,
        };
        self.history.insert(0, Visit { url: url.into(), title: title.into(), at, count });
        self.history.truncate(HISTORY_CAP);
        self.unsaved = true;
    }

    pub fn retitle(&mut self, url: &str, title: &str) {
        if let Some(v) = self.history.iter_mut().find(|v| v.url == url) {
            v.title = title.into();
            self.unsaved = true;
        }
    }

    pub fn forget(&mut self, url: &str) {
        self.history.retain(|v| v.url != url);
        self.unsaved = true;
        self.save_history();
    }

    /// Forgets visits since `since` (Unix seconds); 0 forgets them all.
    pub fn clear_history(&mut self, since: u64) {
        self.history.retain(|v| v.at < since);
        if since == 0 {
            self.profile.icons.clear();
            self.save_profile();
        }
        self.unsaved = true;
        self.save_history();
    }

    pub fn search_history(&self, q: &str, limit: usize) -> Vec<&Visit> {
        self.history.iter().filter(|v| matches(q, &v.url, &v.title)).take(limit).collect()
    }

    pub fn top_sites(&self, limit: usize) -> Vec<&Visit> {
        let mut all: Vec<_> = self.history.iter().collect();
        all.sort_by_key(|v| std::cmp::Reverse(v.count));
        all.truncate(limit);
        all
    }

    /// Bookmarks first, then the most visited pages from history.
    pub fn suggest(&self, q: &str, limit: usize) -> Vec<Page> {
        let mut out: Vec<Page> =
            self.profile.bookmarks.iter().map(|b| &b.page).filter(|b| matches(q, &b.url, &b.title)).cloned().collect();
        let mut seen: Vec<_> = self.search_history(q, usize::MAX);
        seen.sort_by_key(|v| std::cmp::Reverse(v.count));
        for v in seen {
            if !out.iter().any(|p| p.url == v.url) {
                out.push(Page { url: v.url.clone(), title: v.title.clone() });
            }
        }
        out.truncate(limit);
        out
    }
}

fn matches(q: &str, url: &str, title: &str) -> bool {
    let hay = format!("{url} {title}").to_lowercase();
    q.to_lowercase().split_whitespace().all(|word| hay.contains(word))
}

fn read<T: DeserializeOwned + Default>(path: &Path) -> T {
    let Ok(text) = fs::read_to_string(path) else { return T::default() };
    serde_json::from_str(&text).unwrap_or_else(|e| {
        // Keep the unreadable file so nothing is lost to the next save.
        eprintln!("{}: {e}", path.display());
        let _ = fs::rename(path, path.with_extension("bad.json"));
        T::default()
    })
}

fn write<T: Serialize>(path: &Path, value: &T) {
    let tmp = path.with_extension("tmp");
    let saved = serde_json::to_vec(value)
        .map_err(std::io::Error::other)
        .and_then(|bytes| fs::write(&tmp, bytes))
        .and_then(|_| fs::rename(&tmp, path));
    if let Err(e) = saved {
        eprintln!("could not save {}: {e}", path.display());
    }
}

/// `name.ext`, then `name (2).ext`, and so on until `taken` says no.
pub fn free_path(dir: &Path, name: &str, taken: impl Fn(&Path) -> bool) -> PathBuf {
    let file = Path::new(name);
    let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("download");
    let ext = file.extension().and_then(|s| s.to_str()).map(|e| format!(".{e}")).unwrap_or_default();
    let mut path = dir.join(format!("{stem}{ext}"));
    let mut n = 2;
    while taken(&path) {
        path = dir.join(format!("{stem} ({n}){ext}"));
        n += 1;
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(name: &str) -> Store {
        let dir = std::env::temp_dir().join(format!("aleyo-test-{name}"));
        let _ = fs::remove_dir_all(&dir);
        Store::open(dir)
    }

    #[test]
    fn revisits_move_up_and_count() {
        let mut s = store("visit");
        s.visit("https://a.com/", "A", 1);
        s.visit("https://b.com/", "B", 2);
        s.visit("https://a.com/", "A", 3);
        assert_eq!(s.history.len(), 2);
        assert_eq!((s.history[0].url.as_str(), s.history[0].count), ("https://a.com/", 2));
        assert!(Store::open(s.dir.clone()).history.is_empty());
        s.save_history();
        assert_eq!(Store::open(s.dir.clone()).history.len(), 2);
    }

    #[test]
    fn suggestions_put_bookmarks_first_without_repeats() {
        let mut s = store("suggest");
        s.visit("https://rust.org/", "Rust", 1);
        s.visit("https://rust.org/book", "Book", 1);
        let page = Page { url: "https://rust.org/book".into(), title: "Book".into() };
        s.profile.bookmarks.push(Bookmark { page, folder: String::new() });
        let urls: Vec<_> = s.suggest("RUST", 9).into_iter().map(|p| p.url).collect();
        assert_eq!(urls, ["https://rust.org/book", "https://rust.org/"]);
    }

    #[test]
    fn older_profiles_still_open() {
        let s = store("older");
        let old = r#"{"settings":{"background":"hills","accent":"fern"},"bookmarks":[{"url":"https://a.com/","title":"A"}],"session":[{"url":"https://b.com/","title":"B"}]}"#;
        fs::write(s.dir.join("profile.json"), old).unwrap();
        let p = Store::open(s.dir.clone()).profile;
        assert_eq!((p.bookmarks[0].page.title.as_str(), p.bookmarks[0].folder.as_str()), ("A", ""));
        assert_eq!((p.settings.background.as_str(), p.settings.accent.as_str()), ("wander", "teal"));
        assert_eq!((p.session[0].page.title.as_str(), p.session[0].group), ("B", None));
    }

    #[test]
    fn clearing_history_respects_the_time_range() {
        let mut s = store("clear");
        s.visit("https://old.com/", "", 100);
        s.visit("https://new.com/", "", 900);
        s.save_history();
        s.clear_history(500);
        assert_eq!(s.history.iter().map(|v| v.url.as_str()).collect::<Vec<_>>(), ["https://old.com/"]);
        s.clear_history(0);
        assert!(Store::open(s.dir.clone()).history.is_empty());
    }

    #[test]
    fn private_window_writes_nothing() {
        let mut main = store("private-main");
        main.visit("https://seen.com/", "Seen", 1);
        main.save_history();
        main.profile.settings.theme = "dark".into();
        main.save_profile();
        let dir = main.dir.join("private-window");
        let mut s = Store::private(main.dir.clone(), dir.clone());
        assert_eq!((s.profile.settings.theme.as_str(), s.history.len()), ("dark", 0));
        s.visit("https://secret.com/", "", 2);
        s.save_profile();
        assert!(!dir.exists());
        assert_eq!(Store::open(main.dir.clone()).history.len(), 1);
    }

    #[test]
    fn broken_file_is_kept_aside() {
        let s = store("broken");
        fs::write(s.dir.join("profile.json"), "{oops").unwrap();
        assert!(Store::open(s.dir.clone()).profile.bookmarks.is_empty());
        assert!(s.dir.join("profile.bad.json").exists());
    }

    #[test]
    fn download_names_do_not_collide() {
        let dir = Path::new("d");
        let first = dir.join("a.zip");
        assert_eq!(free_path(dir, "a.zip", |p| p == first), dir.join("a (2).zip"));
    }
}
