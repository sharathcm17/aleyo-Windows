//! Fast downloads: several connections at once, using the engine of Mister
//! Download Manager (see NOTICE.md).
//!
//! The browser's own download starts first. A job here tries the same address
//! beside it and only says `Ready` once it receives the same file in parts.
//! If it cannot, it goes away quietly and the browser's download carries on.
use crate::engine::State;
use http::{HeaderMap, HeaderValue};
use mdm_engine::{
    download::{ConnStatus, State as Step}, hosts::HostLimits, naming::part_path, state::state_path, Destination, Download,
    FileHook, Options, Proxy, Request, Snapshot,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::runtime::Runtime;
use url::Url;

/// Smaller files finish before extra connections can help.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub const WORTH_IT: i64 = 5 << 20;

pub enum News {
    /// This job has the file; the browser's own download can stop.
    Ready(u64),
    Progress { id: u64, path: PathBuf, received: i64, total: i64, state: State, parts: usize, error: Option<String> },
}

/// What it takes to fetch a file. Cookies are never written to disk.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Source {
    pub url: String,
    pub path: PathBuf,
    pub size: i64,
    pub referer: Option<String>,
    pub agent: String,
    #[serde(skip)]
    pub cookies: String,
}

/// A download to offer again after a restart.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Unfinished {
    pub source: Source,
    pub received: i64,
}

struct Job {
    source: Source,
    private: bool,
    ready: bool,
    received: i64,
    /// None while paused.
    running: Option<Arc<Download>>,
}

type Jobs = Arc<Mutex<HashMap<u64, Job>>>;

pub struct Turbo {
    runtime: Runtime,
    jobs: Jobs,
    tell: Arc<dyn Fn(News) + Send + Sync>,
    limits: Arc<HostLimits>,
}

impl Turbo {
    pub fn new(tell: impl Fn(News) + Send + Sync + 'static) -> std::io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
        Ok(Self { runtime, jobs: Jobs::default(), tell: Arc::new(tell), limits: Arc::default() })
    }

    pub fn start(&self, id: u64, source: Source, connections: u32, private: bool) {
        let Ok(url) = Url::parse(&source.url) else { return };
        let request = Request { url, headers: headers(&source), dest: Destination::Free(source.path.clone()) };
        let options = self.options(&source, connections);
        let _inside = self.runtime.enter();
        let download = Arc::new(Download::start(request, options));
        let job = Job { source, private, ready: false, received: 0, running: Some(download.clone()) };
        self.jobs.lock().unwrap().insert(id, job);
        self.follow(id, download);
    }

    /// Puts back a download left from an earlier run. It waits until resumed.
    pub fn restore(&self, id: u64, left: Unfinished) {
        let job = Job { source: left.source, private: false, ready: true, received: left.received, running: None };
        self.jobs.lock().unwrap().insert(id, job);
    }

    /// The address of a paused or failed job, to look up fresh cookies.
    pub fn address(&self, id: u64) -> Option<String> {
        self.jobs.lock().unwrap().get(&id).map(|j| j.source.url.clone())
    }

    /// `cookies`: fresh ones, or None to use those from the start.
    pub fn resume(&self, id: u64, cookies: Option<String>, connections: u32) {
        let mut jobs = self.jobs.lock().unwrap();
        let Some(job) = jobs.get_mut(&id).filter(|j| j.running.is_none()) else { return };
        if let Some(cookies) = cookies {
            job.source.cookies = cookies;
        }
        let _inside = self.runtime.enter();
        let options = self.options(&job.source, connections);
        match Download::resume(state_path(&job.source.path), headers(&job.source), options) {
            Ok(download) => {
                let download = Arc::new(download);
                job.running = Some(download.clone());
                drop(jobs);
                self.follow(id, download);
            }
            Err(e) => {
                let news = progress(id, job, State::Failed, 0, Some(e.to_string()));
                drop(jobs);
                (self.tell)(news);
            }
        }
    }

    pub fn pause(&self, id: u64) {
        if let Some(d) = self.jobs.lock().unwrap().get(&id).and_then(|j| j.running.as_ref()) {
            d.cancel();
        }
    }

    /// Stops a job and deletes what it had fetched.
    pub fn cancel(&self, id: u64) {
        let Some(job) = self.jobs.lock().unwrap().remove(&id) else { return };
        match job.running {
            // `follow` deletes the files once the engine has let go of them.
            Some(d) => d.cancel(),
            None => wipe(&job.source.path),
        }
    }

    /// What to offer again next time. Private downloads are left out.
    pub fn unfinished(&self) -> Vec<Unfinished> {
        let jobs = self.jobs.lock().unwrap();
        let kept = jobs.values().filter(|j| j.ready && !j.private);
        kept.map(|j| Unfinished { source: j.source.clone(), received: j.received }).collect()
    }

    /// Stops everything, waiting briefly for the engine to save its place.
    pub fn close(&self) {
        let gone: Vec<u64> = {
            let jobs = self.jobs.lock().unwrap();
            jobs.iter().filter(|(_, j)| j.private || !j.ready).map(|(id, _)| *id).collect()
        };
        for id in gone {
            self.cancel(id);
        }
        let running: Vec<_> = self.jobs.lock().unwrap().values().filter_map(|j| j.running.clone()).collect();
        running.iter().for_each(|d| d.cancel());
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until && running.iter().any(|d| !ended(d.snapshot().state)) {
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    fn options(&self, source: &Source, connections: u32) -> Options {
        let mut options = Options {
            max_connections: connections,
            // Never go around a proxy or VPN the computer is set to use.
            proxy: Proxy::System,
            host_limits: Some(self.limits.clone()),
            on_file_created: Some(FileHook::new(mark_from_internet)),
            expected_size: u64::try_from(source.size).ok(),
            ..Options::default()
        };
        if !source.agent.is_empty() {
            options.speak_as(source.agent.clone());
        }
        options
    }

    /// Reports on a running download until it ends.
    fn follow(&self, id: u64, download: Arc<Download>) {
        let (jobs, tell) = (self.jobs.clone(), self.tell.clone());
        self.runtime.spawn(async move {
            loop {
                let shot = download.snapshot();
                let over = ended(shot.state);
                for news in look(id, &jobs, &download, &shot) {
                    tell(news);
                }
                if over {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        });
    }
}

/// One look at a download: updates its job and says what there is to tell.
fn look(id: u64, jobs: &Jobs, download: &Download, shot: &Snapshot) -> Vec<News> {
    let mut jobs = jobs.lock().unwrap();
    let Some(job) = jobs.get_mut(&id) else {
        // Cancelled by the user, or not needed after all.
        if ended(shot.state) && shot.state != Step::Done {
            if let Some(path) = &shot.file {
                wipe(path);
            }
        }
        return vec![];
    };
    if let Some(path) = &shot.file {
        job.source.path = path.clone();
    }
    job.received = shot.downloaded as i64;
    let mut news = vec![];
    if !job.ready {
        let same = shot.size == u64::try_from(job.source.size).ok();
        if shot.downloaded > 0 && shot.resumable == Some(true) && same {
            job.ready = true;
            news.push(News::Ready(id));
        } else if ended(shot.state) || shot.resumable == Some(false) || (shot.downloaded > 0 && shot.size.is_some() && !same) {
            // No parts, refused, or a different file: leave it to the browser.
            if let Some(error) = &shot.error {
                eprintln!("fast download not possible: {error}");
            }
            download.cancel();
            let path = job.source.path.clone();
            jobs.remove(&id);
            if ended(shot.state) {
                wipe(&path);
            }
            return vec![];
        } else {
            return vec![];
        }
    }
    let state = match shot.state {
        Step::Done => State::Done,
        Step::Failed => State::Failed,
        Step::Cancelled | Step::Stopping => State::Paused,
        _ => State::Active,
    };
    if ended(shot.state) {
        job.running = None;
    }
    let parts = shot.connections.iter().filter(|c| matches!(c.status, ConnStatus::Receiving)).count();
    news.push(progress(id, job, state, parts, shot.error.clone()));
    if state == State::Done {
        jobs.remove(&id);
    }
    news
}

fn progress(id: u64, job: &Job, state: State, parts: usize, error: Option<String>) -> News {
    News::Progress { id, path: job.source.path.clone(), received: job.received, total: job.source.size, state, parts, error }
}

fn ended(step: Step) -> bool {
    matches!(step, Step::Done | Step::Failed | Step::Cancelled)
}

/// Deletes the unfinished file and its notes, never a finished one.
fn wipe(path: &Path) {
    let _ = std::fs::remove_file(part_path(path));
    let _ = std::fs::remove_file(state_path(path));
}

fn headers(source: &Source) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in [("cookie", Some(&source.cookies)), ("referer", source.referer.as_ref())] {
        if let Some(value) = value.filter(|v| !v.is_empty()).and_then(|v| HeaderValue::from_str(v).ok()) {
            map.insert(name, value);
        }
    }
    map
}

/// What a browser sends as Referer: the full page to its own site, only the
/// site to others, and nothing from https to http.
pub fn referer(page: &str, file: &str) -> Option<String> {
    let (mut page, file) = (Url::parse(page).ok()?, Url::parse(file).ok()?);
    if !matches!(page.scheme(), "http" | "https") || (page.scheme() == "https" && file.scheme() == "http") {
        return None;
    }
    if page.origin() != file.origin() {
        return Some(format!("{}/", page.origin().ascii_serialization()));
    }
    page.set_fragment(None);
    let _ = page.set_username("");
    let _ = page.set_password(None);
    Some(page.into())
}

/// Windows checks files with this mark before running them, as it does for
/// every browser's downloads. The mark stays when the file gets its name.
#[cfg_attr(not(windows), allow(unused_variables))]
pub fn mark_from_internet(part: &Path) {
    #[cfg(windows)]
    {
        let mut stream = part.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        if let Err(e) = std::fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n") {
            eprintln!("could not mark the download: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn referer_follows_browser_rules() {
        let r = |p, f| referer(p, f);
        assert_eq!(r("https://a.com/x?q=1#top", "https://a.com/f.zip").as_deref(), Some("https://a.com/x?q=1"));
        assert_eq!(r("https://a.com/secret", "https://b.com/f.zip").as_deref(), Some("https://a.com/"));
        assert_eq!(r("https://a.com/x", "http://a.com/f.zip"), None);
        assert_eq!(r("", "http://a.com/f.zip"), None);
    }

    #[test]
    fn cookies_are_not_saved() {
        let source = Source { url: "https://a.com/f".into(), path: "f".into(), size: 1, referer: None, agent: "x".into(), cookies: "session=1".into() };
        assert!(!serde_json::to_string(&Unfinished { source, received: 0 }).unwrap().contains("session"));
    }
}
