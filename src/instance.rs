//! Keeps one window per profile. A second start hands its address over.
//!
//! The running app listens on this computer only. Each message must carry a
//! random key from a file in the user's own folder, so web pages and other
//! users cannot send addresses.
use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    time::Duration,
};

const WAIT: Duration = Duration::from_secs(2);

fn file(dir: &Path) -> PathBuf {
    dir.join("running")
}

/// True when a running Aleyo took the address (empty means just show it).
pub fn hand_over(dir: &Path, url: &str) -> bool {
    let attempt = || -> io::Result<bool> {
        let text = fs::read_to_string(file(dir))?;
        let (port, key) = text.split_once(' ').ok_or(io::ErrorKind::InvalidData)?;
        let port: u16 = port.parse().map_err(io::Error::other)?;
        let mut stream = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), WAIT)?;
        stream.set_read_timeout(Some(WAIT))?;
        crate::engine::allow_foreground();
        writeln!(stream, "{key} {url}")?;
        let mut reply = String::new();
        stream.take(8).read_to_string(&mut reply)?;
        Ok(reply == "ok")
    };
    attempt().unwrap_or(false)
}

/// Calls `open` with each address handed over, until it returns false.
pub fn listen(dir: &Path, open: impl Fn(String) -> bool + Send + 'static) -> io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
    let key: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    fs::create_dir_all(dir)?;
    fs::write(file(dir), format!("{} {key}", listener.local_addr()?.port()))?;
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if let Some(url) = receive(stream, &key) {
                if !open(url) {
                    return;
                }
            }
        }
    });
    Ok(())
}

fn receive(mut stream: TcpStream, key: &str) -> Option<String> {
    stream.set_read_timeout(Some(WAIT)).ok()?;
    let mut line = String::new();
    BufReader::new((&stream).take(64 * 1024)).read_line(&mut line).ok()?;
    let (given, url) = line.trim_end().split_once(' ').unwrap_or((line.trim_end(), ""));
    if given != key {
        return None;
    }
    stream.write_all(b"ok").ok()?;
    Some(url.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_needs_the_key() {
        let dir = std::env::temp_dir().join("aleyo-instance");
        let _ = fs::remove_dir_all(&dir);
        assert!(!hand_over(&dir, "https://a.com/"));
        let (tx, rx) = std::sync::mpsc::channel();
        listen(&dir, move |url| tx.send(url).is_ok()).unwrap();
        assert!(hand_over(&dir, "https://a.com/?q=a b"));
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), "https://a.com/?q=a b");
        assert!(hand_over(&dir, ""));
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), "");
        let port = fs::read_to_string(file(&dir)).unwrap().split(' ').next().unwrap().to_string();
        fs::write(file(&dir), format!("{port} wrong")).unwrap();
        assert!(!hand_over(&dir, "https://evil.com/"));
        assert!(rx.try_recv().is_err());
    }
}
