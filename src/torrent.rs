//! Torrents, using the librqbit engine.
//!
//! Nothing here touches the network until the user has agreed: looking up a
//! magnet link already shows this computer's address to other people.
//! Aleyo does not listen for incoming connections.
use crate::{engine::State, store::free_path, turbo::mark_from_internet};
use librqbit::{
    torrent_from_bytes, AddTorrent, AddTorrentOptions, AddTorrentResponse, DhtSessionConfig, Magnet, ManagedTorrent,
    Session, SessionOptions, TorrentStatsState,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{runtime::Runtime, sync::OnceCell, task::JoinHandle};
use url::{Host, Url};

const LOOK_UP_FOR: Duration = Duration::from_secs(120);
const MAX_TORRENT_FILE: u64 = 20 << 20;

pub enum News {
    Found(Contents),
    NotFound(String),
    Progress { id: u64, path: PathBuf, received: u64, total: u64, state: State, up: f64, peers: usize, error: Option<String> },
}

/// What a torrent holds.
#[derive(Serialize, Clone, Debug)]
pub struct Contents {
    pub name: String,
    pub files: Vec<Entry>,
    #[serde(skip)]
    hash: String,
    /// The torrent file, with only the trackers Aleyo is willing to contact.
    #[serde(skip)]
    bytes: Vec<u8>,
}

#[derive(Serialize, Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub size: u64,
    /// Filler some torrents contain; never shown or written.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub padding: bool,
}

/// A torrent to offer again after a restart.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Saved {
    hash: String,
    pub name: String,
    folder: PathBuf,
    chosen: Vec<usize>,
    /// What "Show in folder" points at.
    pub path: PathBuf,
    pub received: u64,
    pub total: u64,
}

struct Job {
    saved: Saved,
    contents: Contents,
    private: bool,
    handle: Option<ManagedTorrentHandle>,
}

type ManagedTorrentHandle = Arc<ManagedTorrent>;
type Jobs = Arc<Mutex<HashMap<u64, Job>>>;

#[derive(Clone)]
struct Shared {
    session: Arc<OnceCell<Arc<Session>>>,
    jobs: Jobs,
    tell: Arc<dyn Fn(News) + Send + Sync>,
    /// Keep uploading after a torrent finishes.
    share: Arc<AtomicBool>,
}

pub struct Torrents {
    runtime: Runtime,
    shared: Shared,
    looking: Mutex<Option<JoinHandle<()>>>,
    /// Where torrent files are kept, to continue after a restart.
    dir: PathBuf,
}

impl Torrents {
    pub fn new(dir: PathBuf, share: bool, tell: impl Fn(News) + Send + Sync + 'static) -> std::io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
        let shared = Shared { session: Arc::default(), jobs: Jobs::default(), tell: Arc::new(tell), share: Arc::new(share.into()) };
        Ok(Self { runtime, shared, looking: Mutex::default(), dir })
    }

    pub fn set_share(&self, on: bool) {
        self.shared.share.store(on, Ordering::Relaxed);
    }

    /// Asks other people what a magnet link holds. Only after the user agreed.
    pub fn look_up(&self, magnet: &str) {
        let Ok((link, trackers)) = clean_magnet(magnet) else { return };
        let shared = self.shared.clone();
        let task = self.runtime.spawn(async move {
            let options = AddTorrentOptions { list_only: true, initial_peers: test_peers(), ..Default::default() };
            let work = async {
                let session = shared.session().await?;
                match session.add_torrent(AddTorrent::from_url(link), Some(options)).await {
                    Ok(AddTorrentResponse::ListOnly(found)) => read(&found.torrent_bytes, &trackers),
                    Ok(_) => Err("This torrent is already in your list.".into()),
                    Err(e) => Err(format!("{e:#}")),
                }
            };
            let result = tokio::time::timeout(LOOK_UP_FOR, work).await;
            (shared.tell)(match result {
                Ok(Ok(contents)) => News::Found(contents),
                Ok(Err(e)) => News::NotFound(e),
                Err(_) => News::NotFound("Nobody sharing this torrent could be found. Try again later.".into()),
            });
        });
        if let Some(old) = self.looking.lock().unwrap().replace(task) {
            old.abort();
        }
    }

    pub fn stop_looking(&self) {
        if let Some(task) = self.looking.lock().unwrap().take() {
            task.abort();
        }
    }

    pub fn has(&self, contents: &Contents) -> bool {
        self.shared.jobs.lock().unwrap().values().any(|j| j.saved.hash == contents.hash)
    }

    /// `chosen`: positions in `contents.files`.
    pub fn start(&self, id: u64, contents: Contents, chosen: Vec<usize>, downloads: &Path, private: bool) {
        let chosen: Vec<usize> = chosen.into_iter().filter(|i| contents.files.get(*i).is_some_and(|f| !f.padding)).collect();
        if chosen.is_empty() {
            return;
        }
        let total = chosen.iter().map(|i| contents.files[*i].size).sum();
        let (folder, path) = place(&contents, downloads);
        let saved = Saved { hash: contents.hash.clone(), name: contents.name.clone(), folder, chosen, path, received: 0, total };
        if !private {
            let file = self.file(&saved.hash);
            let kept = std::fs::create_dir_all(&self.dir).and_then(|_| std::fs::write(file, &contents.bytes));
            if let Err(e) = kept {
                eprintln!("this torrent will not survive a restart: {e}");
            }
        }
        self.shared.jobs.lock().unwrap().insert(id, Job { saved, contents, private, handle: None });
        self.run(id, false);
    }

    /// Puts back a torrent left from an earlier run. It waits until resumed.
    pub fn restore(&self, id: u64, saved: Saved) -> bool {
        let contents = std::fs::read(self.file(&saved.hash)).map_err(|e| e.to_string()).and_then(|b| read(&b, &[]));
        let Ok(contents) = contents.inspect_err(|e| eprintln!("{}: {e}", saved.name)) else { return false };
        self.shared.jobs.lock().unwrap().insert(id, Job { saved, contents, private: false, handle: None });
        true
    }

    pub fn pause(&self, id: u64) {
        let Some(handle) = self.handle(id) else { return };
        let shared = self.shared.clone();
        self.runtime.spawn(async move {
            if let Some(session) = shared.session.get() {
                if let Err(e) = session.pause(&handle).await {
                    eprintln!("torrent pause: {e:#}");
                }
            }
        });
    }

    pub fn resume(&self, id: u64) {
        let Some(handle) = self.handle(id) else { return self.run(id, true) };
        let shared = self.shared.clone();
        self.runtime.spawn(async move {
            if let Some(session) = shared.session.get() {
                if let Err(e) = session.unpause(&handle).await {
                    shared.fail(id, format!("{e:#}"));
                }
            }
        });
    }

    /// Stops a torrent and deletes what it had fetched, unless it is complete.
    pub fn cancel(&self, id: u64) {
        let Some(job) = self.shared.jobs.lock().unwrap().remove(&id) else { return };
        let _ = std::fs::remove_file(self.file(&job.saved.hash));
        let shared = self.shared.clone();
        self.runtime.spawn(async move { shared.drop_job(job).await });
    }

    /// Ends sharing of a finished torrent. The files stay.
    pub fn stop_sharing(&self, id: u64) {
        let shared = self.shared.clone();
        self.runtime.spawn(async move { shared.finish(id).await });
    }

    pub fn unfinished(&self) -> Vec<Saved> {
        let jobs = self.shared.jobs.lock().unwrap();
        jobs.values().filter(|j| !j.private && j.saved.received < j.saved.total).map(|j| j.saved.clone()).collect()
    }

    /// Stops everything. Private torrents leave nothing behind.
    pub fn close(&self) {
        self.stop_looking();
        let mut gone = vec![];
        {
            let mut jobs = self.shared.jobs.lock().unwrap();
            let private: Vec<u64> = jobs.iter().filter(|(_, j)| j.private).map(|(id, _)| *id).collect();
            gone.extend(private.iter().filter_map(|id| jobs.remove(id)));
        }
        let shared = self.shared.clone();
        self.runtime.block_on(async move {
            let work = async {
                for job in gone {
                    shared.drop_job(job).await;
                }
                if let Some(session) = shared.session.get() {
                    session.stop().await;
                }
            };
            let _ = tokio::time::timeout(Duration::from_secs(3), work).await;
        });
        // Anything kept for a torrent that is no longer listed.
        let wanted: Vec<PathBuf> = self.unfinished().iter().map(|s| self.file(&s.hash)).collect();
        for file in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            if !wanted.contains(&file.path()) {
                let _ = std::fs::remove_file(file.path());
            }
        }
    }

    fn handle(&self, id: u64) -> Option<ManagedTorrentHandle> {
        self.shared.jobs.lock().unwrap().get(&id)?.handle.clone()
    }

    fn file(&self, hash: &str) -> PathBuf {
        self.dir.join(format!("{hash}.torrent"))
    }

    /// `again`: the files there are this torrent's own and may be continued.
    fn run(&self, id: u64, again: bool) {
        let shared = self.shared.clone();
        self.runtime.spawn(async move {
            let (bytes, options) = {
                let jobs = shared.jobs.lock().unwrap();
                let Some(job) = jobs.get(&id) else { return };
                let options = AddTorrentOptions {
                    only_files: Some(job.saved.chosen.clone()),
                    output_folder: Some(job.saved.folder.to_string_lossy().into()),
                    overwrite: again,
                    initial_peers: test_peers(),
                    ..Default::default()
                };
                (job.contents.bytes.clone(), options)
            };
            shared.report(id, State::Checking, 0.0, 0, None);
            let added = match shared.session().await {
                Ok(session) => session.add_torrent(AddTorrent::from_bytes(bytes), Some(options)).await.map_err(|e| format!("{e:#}")),
                Err(e) => Err(e),
            };
            match added {
                Ok(AddTorrentResponse::Added(_, handle)) => {
                    let wanted = match shared.jobs.lock().unwrap().get_mut(&id) {
                        Some(job) => {
                            job.handle = Some(handle.clone());
                            true
                        }
                        None => false,
                    };
                    // Cancelled while it was being added.
                    if !wanted {
                        return shared.forget(&handle).await;
                    }
                    shared.follow(id, handle).await;
                }
                Ok(_) => shared.fail(id, "This torrent is already in your list.".into()),
                Err(e) => shared.fail(id, e),
            }
        });
    }
}

impl Shared {
    async fn session(&self) -> Result<Arc<Session>, String> {
        let start = || async {
            let options = SessionOptions {
                dht: Some(DhtSessionConfig { bootstrap_addrs: None, port: None, persistence: None }),
                disable_local_service_discovery: true,
                client_name_and_version: Some(concat!("Aleyo ", env!("CARGO_PKG_VERSION")).into()),
                ipv4_only: test_peers().is_some(),
                ..Default::default()
            };
            Session::new_with_opts(std::env::temp_dir(), options).await
        };
        self.session.get_or_try_init(start).await.cloned().map_err(|e| format!("{e:#}"))
    }

    /// Reports once a second until the torrent is gone.
    async fn follow(&self, id: u64, handle: ManagedTorrentHandle) {
        let (mut marked, mut last) = (false, None);
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if !self.jobs.lock().unwrap().contains_key(&id) {
                return;
            }
            let stats = handle.stats();
            if let Some(job) = self.jobs.lock().unwrap().get_mut(&id) {
                job.saved.received = stats.progress_bytes.min(job.saved.total);
                if stats.finished && !marked {
                    marked = true;
                    job.written().iter().for_each(|f| mark_from_internet(f));
                }
            }
            if stats.finished && !self.share.load(Ordering::Relaxed) {
                return self.finish(id).await;
            }
            let state = match stats.state {
                TorrentStatsState::Initializing { .. } => State::Checking,
                TorrentStatsState::Live if stats.finished => State::Sharing,
                TorrentStatsState::Live => State::Active,
                TorrentStatsState::Paused => State::Paused,
                TorrentStatsState::Error => State::Failed,
            };
            let (up, peers) = stats.live.as_ref().map_or((0.0, 0), |l| (l.upload_speed.mbps * 1048576.0, l.snapshot.peer_stats.live));
            // Nothing changes while paused, so say it once.
            if last.replace(state) != Some(state) || matches!(state, State::Active | State::Sharing | State::Checking) {
                self.report(id, state, up, peers as usize, stats.error);
            }
            if state == State::Failed {
                self.forget(&handle).await;
                if let Some(job) = self.jobs.lock().unwrap().get_mut(&id) {
                    job.handle = None;
                }
                return;
            }
        }
    }

    async fn finish(&self, id: u64) {
        let Some(job) = self.jobs.lock().unwrap().remove(&id) else { return };
        if let Some(handle) = &job.handle {
            self.forget(handle).await;
        }
        // Pieces overlap neighbouring files, which leaves fragments of files the
        // user did not choose. The folder was made for this torrent alone.
        for (i, file) in job.contents.files.iter().enumerate() {
            if !file.padding && !job.saved.chosen.contains(&i) {
                job.saved.remove(&file.name);
            }
        }
        let Saved { path, total, .. } = job.saved;
        (self.tell)(News::Progress { id, path, received: total, total, state: State::Done, up: 0.0, peers: 0, error: None });
    }

    async fn forget(&self, handle: &ManagedTorrentHandle) {
        if let Some(session) = self.session.get() {
            if let Err(e) = session.delete(handle.id().into(), false).await {
                eprintln!("torrent: {e:#}");
            }
        }
    }

    async fn drop_job(&self, job: Job) {
        if let Some(handle) = &job.handle {
            self.forget(handle).await;
        }
        if job.saved.received >= job.saved.total {
            return;
        }
        // Only this torrent's own files.
        for file in job.contents.files.iter().filter(|f| !f.padding) {
            job.saved.remove(&file.name);
        }
        if job.saved.path == job.saved.folder {
            let _ = std::fs::remove_dir(&job.saved.folder);
        }
    }

    fn fail(&self, id: u64, error: String) {
        self.report(id, State::Failed, 0.0, 0, Some(error));
    }

    fn report(&self, id: u64, state: State, up: f64, peers: usize, error: Option<String>) {
        let news = {
            let jobs = self.jobs.lock().unwrap();
            let Some(Saved { path, received, total, .. }) = jobs.get(&id).map(|j| j.saved.clone()) else { return };
            News::Progress { id, path, received, total, state, up, peers, error }
        };
        (self.tell)(news);
    }
}

impl Saved {
    /// Deletes one of this torrent's files, then folders that are left empty.
    fn remove(&self, name: &str) {
        let file = self.folder.join(name);
        let _ = std::fs::remove_file(&file);
        file.ancestors().skip(1).take_while(|d| *d != self.folder).for_each(|d| drop(std::fs::remove_dir(d)));
    }
}

impl Job {
    fn written(&self) -> Vec<PathBuf> {
        self.saved.chosen.iter().filter_map(|i| Some(self.saved.folder.join(&self.contents.files.get(*i)?.name))).collect()
    }
}

/// Reads a torrent file without any network use.
pub fn open_file(path: &Path) -> Result<Contents, String> {
    if std::fs::metadata(path).map_err(|e| e.to_string())?.len() > MAX_TORRENT_FILE {
        return Err("That file is too big to be a torrent file.".into());
    }
    read(&std::fs::read(path).map_err(|e| e.to_string())?, &[])
}

/// `more`: trackers known from elsewhere, such as the magnet link.
fn read(bytes: &[u8], more: &[String]) -> Result<Contents, String> {
    let meta = torrent_from_bytes(bytes).map_err(|_| "That is not a torrent file Aleyo can read.".to_string())?;
    let hash = meta.info_hash.as_string();
    let mut trackers: Vec<String> = meta.iter_announce().filter_map(|t| String::from_utf8(t.as_ref().to_vec()).ok()).collect();
    trackers.extend_from_slice(more);
    let info = meta.info.raw_bytes.as_ref().to_vec();
    let valid = meta.info.data.validate().map_err(|e| format!("This torrent is damaged or unsafe: {e}"))?;
    let name = valid.name().map(|n| n.into_owned()).unwrap_or_else(|| "Torrent".into());
    let mut files = vec![];
    for file in valid.iter_file_details() {
        let (path, padding) = (file.filename.to_pathbuf(), file.attrs().padding);
        if file.attrs().symlink {
            return Err("This torrent contains links to other files, which is unsafe.".into());
        }
        if !padding && !path.iter().all(|part| safe_name(&part.to_string_lossy())) {
            return Err(format!("This torrent has a file name Windows cannot use: {}", path.display()));
        }
        files.push(Entry { name: path.to_string_lossy().into(), size: file.len, padding });
    }
    if files.len() > 1 && !safe_name(&name) {
        return Err(format!("This torrent has a name Windows cannot use: {name}"));
    }
    let bytes = write(&info, &public_trackers(trackers));
    Ok(Contents { name, files, hash, bytes })
}

/// A torrent file with just the contents and a tracker list.
fn write(info: &[u8], trackers: &[String]) -> Vec<u8> {
    let mut out = b"d".to_vec();
    if !trackers.is_empty() {
        out.extend(b"13:announce-listl");
        for t in trackers {
            out.extend(format!("l{}:{t}e", t.len()).bytes());
        }
        out.push(b'e');
    }
    out.extend(b"4:info");
    out.extend(info);
    out.push(b'e');
    out
}

/// The name in a magnet link, or why the link is no good.
pub fn magnet_name(link: &str) -> Result<String, String> {
    let magnet = Magnet::parse(link).map_err(|_| "That magnet link is damaged.".to_string())?;
    let hash = magnet.as_id20().ok_or("Aleyo cannot use this newer kind of magnet link.")?;
    Ok(magnet.name.unwrap_or_else(|| hash.as_string()))
}

fn clean_magnet(link: &str) -> Result<(String, Vec<String>), String> {
    let magnet = Magnet::parse(link).map_err(|e| e.to_string())?;
    let hash = magnet.as_id20().ok_or("no v1 hash")?.as_string();
    let trackers = public_trackers(magnet.trackers);
    let list: String = trackers.iter().map(|t| format!("&tr={}", url::form_urlencoded::byte_serialize(t.as_bytes()).collect::<String>())).collect();
    Ok((format!("magnet:?xt=urn:btih:{hash}{list}"), trackers))
}

/// Trackers on the public internet. Others could be a trick to make Aleyo
/// send requests to a router or another device at home.
fn public_trackers(all: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for t in all {
        let Ok(url) = Url::parse(&t) else { continue };
        let public = match url.host() {
            // Addresses in udp: links arrive as plain text.
            Some(Host::Domain(name)) => match name.trim_matches(['[', ']']).parse::<IpAddr>() {
                Ok(ip) => is_public(ip),
                Err(_) => name.contains('.') && !name.ends_with(".local") && !name.ends_with(".localhost"),
            },
            Some(Host::Ipv4(ip)) => is_public(ip.into()),
            Some(Host::Ipv6(ip)) => is_public(ip.into()),
            None => false,
        };
        if public && matches!(url.scheme(), "http" | "https" | "udp") && !out.contains(&t) && out.len() < 50 {
            out.push(t);
        }
    }
    out
}

fn is_public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            let shared = a == 100 && (64..128).contains(&b);
            !(ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast() || shared)
        }
        IpAddr::V6(ip) => {
            let first = ip.segments()[0];
            !(ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() || first & 0xfe00 == 0xfc00 || first & 0xffc0 == 0xfe80)
        }
    }
}

/// Names that Windows would refuse, change, or treat as something else.
fn safe_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let numbered = |p: &str| stem.strip_prefix(p).is_some_and(|n| n.chars().count() == 1 && n.chars().all(|c| "123456789¹²³".contains(c)));
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered("COM") || numbered("LPT");
    !name.is_empty()
        && name != ".."
        && name.len() <= 240
        && !device
        && !name.ends_with(['.', ' '])
        && !name.contains(|c: char| c.is_control() || "<>:\"/\\|?*".contains(c))
}

/// The folder to write into, and the path to show. Never an existing file.
fn place(contents: &Contents, downloads: &Path) -> (PathBuf, PathBuf) {
    if let [only] = &contents.files[..] {
        let file = downloads.join(&only.name);
        if !file.exists() {
            return (downloads.into(), file);
        }
        let stem = Path::new(&only.name).file_stem().unwrap_or_default().to_string_lossy();
        let folder = free_path(downloads, &stem, Path::exists);
        return (folder.clone(), folder.join(&only.name));
    }
    let folder = free_path(downloads, &contents.name, Path::exists);
    (folder.clone(), folder)
}

/// Lets a development build find a peer on this computer.
fn test_peers() -> Option<Vec<SocketAddr>> {
    cfg!(debug_assertions).then(|| std::env::var("ALEYO_PEER").ok()?.parse().ok().map(|p| vec![p])).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn torrent(name: &str, files: &[&str], tracker: &str) -> Vec<u8> {
        let s = |s: &str| format!("{}:{s}", s.len());
        let list: String = files.iter().map(|f| format!("d6:lengthi5e4:pathl{}ee", s(f))).collect();
        let info = format!("d5:filesl{list}e4:name{}12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaae", s(name));
        format!("d8:announce{}4:info{info}e", s(tracker)).into_bytes()
    }

    #[test]
    fn home_network_trackers_are_dropped() {
        let all = ["http://192.168.1.1/x", "udp://127.0.0.1:80", "http://router/", "http://[::1]/", "http://printer.local/", "file:///etc/passwd",
            "http://100.64.0.1/", "http://[::ffff:10.0.0.1]/", "udp://tracker.example.org:1337/announce", "https://8.8.8.8/announce"];
        let kept = public_trackers(all.iter().map(|s| s.to_string()).collect());
        assert_eq!(kept, ["udp://tracker.example.org:1337/announce", "https://8.8.8.8/announce"]);
    }

    #[test]
    fn cleaning_keeps_the_hash_and_files() {
        let bytes = torrent("Album", &["one.ogg", "two.ogg"], "http://192.168.0.1/announce");
        let c = read(&bytes, &["udp://tracker.example.org:1/announce".into()]).unwrap();
        assert_eq!((c.name.as_str(), c.files.len(), c.files[1].name.as_str()), ("Album", 2, "two.ogg"));
        assert!(!String::from_utf8_lossy(&c.bytes).contains("192.168"));
        let again = read(&c.bytes, &[]).unwrap();
        assert_eq!(again.hash, c.hash);
        assert_eq!(again.hash, torrent_from_bytes(&bytes).unwrap().info_hash.as_string());
        assert!(String::from_utf8_lossy(&again.bytes).contains("tracker.example.org"));
    }

    #[test]
    fn dangerous_names_are_refused() {
        for bad in ["..", "a:b.txt", "CON", "nul.txt", "com1.log", "x ", "x.", "a|b"] {
            assert!(read(&torrent("Album", &[bad, "ok.txt"], "http://a.com/"), &[]).is_err(), "{bad}");
        }
        for good in ["console.txt", "com10.txt", ".hidden", "Füße (1).txt"] {
            assert!(safe_name(good), "{good}");
        }
    }

    #[test]
    fn magnets_are_checked() {
        let hash = "a621779b5e3d486e127c3efbca9b6f8d135f52e5";
        assert_eq!(magnet_name(&format!("magnet:?xt=urn:btih:{hash}&dn=My+File")).unwrap(), "My File");
        assert!(magnet_name("magnet:?dn=nothing").is_err());
        let (link, _) = clean_magnet(&format!("magnet:?xt=urn:btih:{hash}&tr=http%3A%2F%2F10.0.0.1%2F&tr=udp%3A%2F%2Ft.example.org%3A80")).unwrap();
        assert!(!link.contains("10.0.0.1") && link.contains("t.example.org"));
    }
}
