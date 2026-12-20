//! Turns what the user typed in the address field into a URL.
use url::Url;

pub const ENGINES: [(&str, &str); 4] = [
    ("DuckDuckGo", "https://duckduckgo.com/?q="),
    ("Google", "https://www.google.com/search?q="),
    ("Bing", "https://www.bing.com/search?q="),
    ("Brave", "https://search.brave.com/search?q="),
];

pub fn resolve(input: &str, engine: &str) -> String {
    let text = input.trim();
    let path = std::path::Path::new(text);
    if path.is_absolute() && path.is_file() {
        if let Ok(u) = Url::from_file_path(path) {
            return u.into();
        }
    }
    if let Ok(u) = Url::parse(text) {
        if matches!(u.scheme(), "http" | "https" | "file") {
            return u.into();
        }
    }
    if looks_like_host(text) {
        let host = text.split(['/', ':', '?', '#']).next().unwrap_or("");
        let local = host == "localhost" || host.parse::<std::net::Ipv4Addr>().is_ok();
        let scheme = if local { "http" } else { "https" };
        if let Ok(u) = Url::parse(&format!("{scheme}://{text}")) {
            return u.into();
        }
    }
    search(text, engine)
}

pub fn search(text: &str, engine: &str) -> String {
    let base = ENGINES.iter().find(|e| e.0 == engine).unwrap_or(&ENGINES[0]).1;
    let query: String = url::form_urlencoded::byte_serialize(text.as_bytes()).collect();
    format!("{base}{query}")
}

/// Where the engine answers suggestions, for those that offer it openly.
pub fn suggestions(engine: &str) -> Option<&'static str> {
    match engine {
        "DuckDuckGo" => Some("https://duckduckgo.com/ac/?type=list&q="),
        "Google" => Some("https://www.google.com/complete/search?client=firefox&q="),
        _ => None,
    }
}

pub fn looks_like_host(text: &str) -> bool {
    if text.is_empty() || text.contains(char::is_whitespace) || text.contains('@') {
        return false;
    }
    let authority = text.split(['/', '?', '#']).next().unwrap_or("");
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if port.is_some_and(|p| p.parse::<u16>().is_err()) {
        return false;
    }
    if host == "localhost" || host.parse::<std::net::Ipv4Addr>().is_ok() {
        return true;
    }
    let labels: Vec<&str> = host.split('.').collect();
    let tld = labels[labels.len() - 1];
    labels.len() > 1
        && labels.iter().all(|l| !l.is_empty())
        && tld.chars().count() > 1
        && !tld.chars().any(|c| c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn go(s: &str) -> String {
        resolve(s, "DuckDuckGo")
    }

    #[test]
    fn urls_and_hosts_navigate() {
        assert_eq!(go("https://a.com/x"), "https://a.com/x");
        assert_eq!(go(" example.com/a?b=1 "), "https://example.com/a?b=1");
        assert_eq!(go("localhost:3000"), "http://localhost:3000/");
        assert_eq!(go("192.168.1.1"), "http://192.168.1.1/");
    }

    #[test]
    fn everything_else_searches() {
        assert_eq!(go("rust lang"), "https://duckduckgo.com/?q=rust+lang");
        assert_eq!(go("a&b=c"), "https://duckduckgo.com/?q=a%26b%3Dc");
        for s in ["3.14", "hello.", "me@mail.com", "what: is", "rust"] {
            assert!(go(s).starts_with("https://duckduckgo.com/?q="), "{s}");
        }
    }

    #[test]
    fn script_schemes_never_run() {
        assert!(go("javascript:alert(1)").starts_with("https://duckduckgo.com/"));
        assert!(go("data:text/html,x").starts_with("https://duckduckgo.com/"));
    }
}
