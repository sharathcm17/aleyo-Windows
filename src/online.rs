//! The two small things Aleyo itself asks the internet for, besides filter
//! lists: search suggestions (off unless the user turns them on) and updates.
use std::{io, sync::mpsc, time::Duration};

fn get(url: &str) -> io::Result<String> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(8))).build().into();
    let mut response = agent.get(url).header("User-Agent", "Aleyo").call().map_err(io::Error::other)?;
    response.body_mut().with_config().limit(1 << 20).read_to_string().map_err(io::Error::other)
}

/// Returns a sender of `(service, text)`. Only the newest text is looked up.
pub fn suggestions(found: impl Fn(String, Vec<String>) -> bool + Send + 'static) -> mpsc::Sender<(&'static str, String)> {
    let (tx, rx) = mpsc::channel::<(&'static str, String)>();
    std::thread::spawn(move || {
        while let Ok(mut next) = rx.recv() {
            // Wait for a short pause in typing.
            while let Ok(newer) = rx.recv_timeout(Duration::from_millis(180)) {
                next = newer;
            }
            let (service, text) = next;
            let query: String = url::form_urlencoded::byte_serialize(text.as_bytes()).collect();
            match get(&format!("{service}{query}")) {
                Ok(body) if !found(text, read(&body)) => return,
                Ok(_) => {}
                Err(e) => eprintln!("suggestions: {e}"),
            }
        }
    });
    tx
}

/// The reply looks like `["typed", ["one", "two"], ...]`.
fn read(body: &str) -> Vec<String> {
    let reply: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let words = reply[1].as_array().into_iter().flatten().filter_map(|v| v.as_str());
    words.take(5).map(Into::into).collect()
}

/// `owner/name` on GitHub, set when building: ALEYO_REPO=... cargo build
const REPO: Option<&str> = option_env!("ALEYO_REPO");

/// Reports `(version, page)` when a newer release exists.
pub fn check_for_update(newer: impl Fn(String, String) + Send + 'static) {
    let Some(repo) = REPO else { return };
    std::thread::spawn(move || match get(&format!("https://api.github.com/repos/{repo}/releases/latest")) {
        Ok(body) => {
            let release: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
            let version = release["tag_name"].as_str().unwrap_or("").trim_start_matches('v').to_string();
            if number(&version) > number(env!("CARGO_PKG_VERSION")) {
                newer(version, format!("https://github.com/{repo}/releases/latest"));
            }
        }
        Err(e) => eprintln!("update check: {e}"),
    });
}

fn number(version: &str) -> Vec<u32> {
    version.split('.').map(|n| n.parse().unwrap_or(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_are_read() {
        assert_eq!(read(r#"["ru",["rust","ruby"],[],{"x":1}]"#), ["rust", "ruby"]);
        assert!(read("<html>").is_empty());
        assert!(number("1.10.0") > number("1.9.3"));
    }
}
