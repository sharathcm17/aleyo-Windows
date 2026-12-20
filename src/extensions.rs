//! Chrome-format extensions: unpacking, reading the manifest, and talking to
//! the engine. The engine runs them; Aleyo keeps its own copy of the files.
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{fs, io, path::{Path, PathBuf}};

const MAX_BYTES: u64 = 300 * 1024 * 1024;
const MAX_FILES: usize = 20_000;
const MAX_ICON: u64 = 256 * 1024;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Extension {
    /// Given by the engine once installed.
    pub id: String,
    pub dir: PathBuf,
    pub name: String,
    pub version: String,
    pub description: String,
    pub permissions: Vec<String>,
    pub popup: Option<String>,
    pub options: Option<String>,
    /// A data: URL.
    pub icon: Option<String>,
    pub enabled: bool,
    /// Comes with Aleyo: can be switched off but not removed.
    pub built_in: bool,
}

impl Extension {
    pub fn page(&self, path: &str) -> String {
        format!("chrome-extension://{}/{}", self.id, path.trim_start_matches('/'))
    }
}

/// Copies a folder, .zip or .crx into `dir` and reads it. Nothing runs yet.
pub fn unpack(source: &Path, dir: PathBuf) -> Result<Extension, String> {
    let result = copy_in(source, &dir).map_err(|e| e.to_string()).and_then(|_| read(&dir));
    if result.is_err() {
        let _ = fs::remove_dir_all(&dir);
    }
    result
}

/// Puts the Ghostery that comes with Aleyo into `dir`, unless version `have`
/// is the same one. The folder never changes, because the engine makes the
/// extension's id, and so finds its settings, from that.
pub fn bundled(package: &Path, have: Option<&str>, dir: PathBuf) -> Option<Extension> {
    let version = version_in(package)?;
    if have == Some(version.as_str()) && dir.join("manifest.json").exists() {
        return None;
    }
    let _ = fs::remove_dir_all(&dir);
    match unpack(package, dir) {
        Ok(ext) => Some(Extension { built_in: true, ..ext }),
        Err(e) => {
            eprintln!("bundled extension: {e}");
            None
        }
    }
}

fn version_in(package: &Path) -> Option<String> {
    let mut archive = zip::ZipArchive::new(fs::File::open(package).ok()?).ok()?;
    let m: Value = serde_json::from_reader(archive.by_name("manifest.json").ok()?).ok()?;
    Some(m["version"].as_str()?.into())
}

fn copy_in(source: &Path, dir: &Path) -> io::Result<()> {
    let mut budget = (MAX_BYTES, MAX_FILES);
    if source.is_dir() {
        return copy_folder(source, dir, &mut budget);
    }
    // A .crx is a .zip with a signed header in front, which the reader skips.
    let mut archive = zip::ZipArchive::new(fs::File::open(source)?).map_err(io::Error::other)?;
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).map_err(io::Error::other)?;
        // None for names that would land outside the folder.
        let Some(name) = file.enclosed_name() else { continue };
        if file.is_dir() || file.is_symlink() {
            continue;
        }
        write_file(&mut file, &dir.join(name), &mut budget)?;
    }
    Ok(())
}

fn copy_folder(from: &Path, to: &Path, budget: &mut (u64, usize)) -> io::Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let (kind, target) = (entry.file_type()?, to.join(entry.file_name()));
        if kind.is_dir() {
            copy_folder(&entry.path(), &target, budget)?;
        } else if kind.is_file() {
            write_file(&mut fs::File::open(entry.path())?, &target, budget)?;
        }
    }
    Ok(())
}

fn write_file(from: &mut impl io::Read, to: &Path, budget: &mut (u64, usize)) -> io::Result<()> {
    let too_big = || io::Error::other("This extension is too large.");
    budget.1 = budget.1.checked_sub(1).ok_or_else(too_big)?;
    fs::create_dir_all(to.parent().expect("inside the extension folder"))?;
    let copied = io::copy(&mut io::Read::take(from, budget.0 + 1), &mut fs::File::create(to)?)?;
    budget.0 = budget.0.checked_sub(copied).ok_or_else(too_big)?;
    Ok(())
}

fn read(dir: &Path) -> Result<Extension, String> {
    let text = fs::read_to_string(dir.join("manifest.json"))
        .map_err(|_| "No manifest.json at the top level, so this is not an extension.".to_string())?;
    let m: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("manifest.json could not be read: {e}"))?;
    let action = ["action", "browser_action", "page_action"].iter().find_map(|k| m.get(k));
    let options = m["options_ui"]["page"].as_str().or(m["options_page"].as_str());

    let mut permissions: Vec<String> = vec![];
    let lists = [&m["permissions"], &m["host_permissions"]];
    let scripts = m["content_scripts"].as_array().into_iter().flatten().map(|s| &s["matches"]);
    for value in lists.into_iter().chain(scripts).filter_map(Value::as_array).flatten() {
        if let Some(p) = value.as_str().filter(|p| !permissions.iter().any(|q| q == p)) {
            permissions.push(p.into());
        }
    }
    let name = translated(dir, &m, "name");
    Ok(Extension {
        id: String::new(),
        dir: dir.into(),
        name: if name.is_empty() { "Unnamed extension".into() } else { name },
        version: m["version"].as_str().unwrap_or("").into(),
        description: translated(dir, &m, "description"),
        permissions,
        popup: action.and_then(|a| a["default_popup"].as_str()).filter(|p| !p.is_empty()).map(Into::into),
        options: options.map(Into::into),
        icon: icon(dir, &m["icons"]),
        enabled: true,
        built_in: false,
    })
}

/// Resolves `__MSG_key__` from the extension's default language.
fn translated(dir: &Path, m: &Value, field: &str) -> String {
    let raw = m[field].as_str().unwrap_or("");
    let Some(key) = raw.strip_prefix("__MSG_").and_then(|s| s.strip_suffix("__")) else {
        return raw.into();
    };
    let lang = m["default_locale"].as_str().unwrap_or("en");
    fs::read_to_string(dir.join("_locales").join(lang).join("messages.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(t.trim_start_matches('\u{feff}')).ok())
        .and_then(|v| {
            let found = v.as_object()?.iter().find(|(k, _)| k.eq_ignore_ascii_case(key))?.1;
            Some(found["message"].as_str()?.to_string())
        })
        .unwrap_or_else(|| key.into())
}

/// The icon closest to 48px, for the list and the toolbar.
fn icon(dir: &Path, icons: &Value) -> Option<String> {
    let best = icons.as_object()?.iter()
        .filter_map(|(size, file)| Some((size.parse::<i32>().ok()?, file.as_str()?)))
        .min_by_key(|(size, _)| (size - 48).abs())?;
    let path = dir.join(best.1.trim_start_matches('/')).canonicalize().ok()?;
    if !path.starts_with(dir.canonicalize().ok()?) || fs::metadata(&path).ok()?.len() > MAX_ICON {
        return None;
    }
    let kind = match path.extension()?.to_str()? {
        "png" => "png",
        "jpg" | "jpeg" => "jpeg",
        "webp" => "webp",
        _ => return None,
    };
    Some(format!("data:image/{kind};base64,{}", STANDARD.encode(fs::read(path).ok()?)))
}

pub use engine::{add, remove, set_enabled};

#[cfg(windows)]
mod engine {
    use std::path::{Path, PathBuf};
    use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
    use windows_core::{Interface, Result, HSTRING, PWSTR};
    use wry::{WebView, WebViewExtWindows};

    fn profile(view: &WebView) -> Result<ICoreWebView2Profile7> {
        unsafe { view.webview().cast::<ICoreWebView2_13>()?.Profile()?.cast() }
    }

    fn id_of(ext: &ICoreWebView2BrowserExtension) -> Result<String> {
        let mut id = PWSTR::null();
        unsafe { ext.Id(&mut id)? };
        Ok(take_pwstr(id))
    }

    /// `done` gets the new id, or why it failed.
    pub fn add(view: &WebView, dir: &Path, done: impl FnOnce(std::result::Result<String, String>) + 'static) {
        let done = std::rc::Rc::new(std::cell::Cell::new(Some(done)));
        let later = done.clone();
        let handler = ProfileAddBrowserExtensionCompletedHandler::create(Box::new(move |code, ext| {
            let id = code.and_then(|_| id_of(&ext.ok_or_else(windows_core::Error::empty)?));
            if let Some(done) = later.take() {
                done(id.map_err(|e| e.message()));
            }
            Ok(())
        }));
        let path = HSTRING::from(dir.as_os_str());
        if let Err(e) = profile(view).and_then(|p| unsafe { p.AddBrowserExtension(&path, &handler) }) {
            if let Some(done) = done.take() {
                done(Err(e.message()));
            }
        }
    }

    fn with_extension(
        view: &WebView,
        id: &str,
        act: impl FnOnce(&ICoreWebView2BrowserExtension) -> Result<()> + 'static,
    ) -> std::result::Result<(), String> {
        let id = id.to_string();
        let handler = ProfileGetBrowserExtensionsCompletedHandler::create(Box::new(move |code, list| {
            code?;
            let list = list.ok_or_else(windows_core::Error::empty)?;
            let mut count = 0;
            unsafe { list.Count(&mut count)? };
            for i in 0..count {
                let ext = unsafe { list.GetValueAtIndex(i)? };
                if id_of(&ext)? == id {
                    return act(&ext);
                }
            }
            Ok(())
        }));
        profile(view).and_then(|p| unsafe { p.GetBrowserExtensions(&handler) }).map_err(|e| e.message())
    }

    pub fn set_enabled(view: &WebView, id: &str, on: bool) -> std::result::Result<(), String> {
        with_extension(view, id, move |ext| {
            let handler = BrowserExtensionEnableCompletedHandler::create(Box::new(|code| code));
            unsafe { ext.Enable(on, &handler) }
        })
    }

    /// Deletes Aleyo's copy once the engine has let go of it.
    pub fn remove(view: &WebView, id: &str, dir: PathBuf) -> std::result::Result<(), String> {
        with_extension(view, id, move |ext| {
            let handler = BrowserExtensionRemoveCompletedHandler::create(Box::new(move |code| {
                code?;
                let _ = std::fs::remove_dir_all(&dir);
                Ok(())
            }));
            unsafe { ext.Remove(&handler) }
        })
    }
}

/// Linux has no extension engine. This lets the screens be tested there.
#[cfg(not(windows))]
mod engine {
    use std::path::{Path, PathBuf};
    use wry::WebView;

    pub fn add(_: &WebView, dir: &Path, done: impl FnOnce(Result<String, String>) + 'static) {
        done(Ok(dir.file_name().unwrap_or_default().to_string_lossy().into()));
    }
    pub fn set_enabled(_: &WebView, _: &str, _: bool) -> Result<(), String> {
        Ok(())
    }
    pub fn remove(_: &WebView, _: &str, dir: PathBuf) -> Result<(), String> {
        std::fs::remove_dir_all(dir).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("aleyo-ext-{name}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn package(path: &Path, header: &[u8], files: &[(&str, &str)]) {
        let mut zip = zip::ZipWriter::new(io::Cursor::new(vec![]));
        for (name, body) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(body.as_bytes()).unwrap();
        }
        let mut bytes = header.to_vec();
        bytes.extend(zip.finish().unwrap().into_inner());
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn bundled_one_is_unpacked_once_per_version() {
        let dir = temp("bundled");
        let (zip, to) = (dir.join("g.zip"), dir.join("ghostery"));
        package(&zip, b"", &[("manifest.json", r#"{"name":"G","version":"2.0"}"#)]);
        let first = bundled(&zip, None, to.clone()).unwrap();
        assert!(first.built_in && first.version == "2.0");
        assert!(bundled(&zip, Some("2.0"), to.clone()).is_none());
        assert!(bundled(&zip, Some("1.0"), to.clone()).is_some());
        fs::remove_dir_all(&to).unwrap();
        assert!(bundled(&zip, Some("2.0"), to).is_some());
        assert!(bundled(&dir.join("missing.zip"), None, dir.join("x")).is_none());
    }

    #[test]
    fn crx_is_unpacked_and_described() {
        let t = temp("crx");
        let manifest = r#"{"name":"__MSG_title__","version":"2.1","default_locale":"en",
            "permissions":["storage","tabs"],"host_permissions":["https://*/*"],
            "content_scripts":[{"matches":["https://*/*"],"js":["a.js"]}],
            "action":{"default_popup":"pop.html"},"options_ui":{"page":"opt.html"}}"#;
        package(&t.join("a.crx"), b"Cr24\x03\0\0\0\x04\0\0\0abcd", &[
            ("manifest.json", manifest),
            ("_locales/en/messages.json", r#"{"Title":{"message":"Night Reader"}}"#),
        ]);
        let e = unpack(&t.join("a.crx"), t.join("out")).unwrap();
        assert_eq!((e.name.as_str(), e.version.as_str()), ("Night Reader", "2.1"));
        assert_eq!(e.permissions, ["storage", "tabs", "https://*/*"]);
        assert_eq!((e.popup.as_deref(), e.options.as_deref()), (Some("pop.html"), Some("opt.html")));
    }

    #[test]
    fn archive_cannot_write_outside_its_folder() {
        let t = temp("slip");
        package(&t.join("a.zip"), b"", &[("../evil.txt", "x"), ("manifest.json", "{}")]);
        unpack(&t.join("a.zip"), t.join("out")).unwrap();
        assert!(!t.join("evil.txt").exists());
    }

    #[test]
    fn non_extension_is_refused_and_cleaned_up() {
        let t = temp("none");
        package(&t.join("a.zip"), b"", &[("readme.txt", "hi")]);
        assert!(unpack(&t.join("a.zip"), t.join("out")).is_err());
        assert!(!t.join("out").exists());
    }
}
