<p align="center"><img src="assets/aleyo.svg" width="96" alt=""></p>
<h1 align="center">Aleyo</h1>
<p align="center"><b>Wander freely.</b><br>A small web browser for Windows, with ad blocking, fast downloads and torrents built in.</p>
<p align="center"><a href="https://github.com/sharathcm17/aleyo-Windows/releases/latest"><b>Download for Windows</b></a> · <a href="https://sharathcm17.github.io/aleyo-Windows/">Website</a> · <a href="https://github.com/sharathcm17/aleyo-android">Aleyo for Android</a></p>

![Aleyo's start page in the light theme](docs/light.png)

*Aleyo* (ಅಲೆಯೋ) is everyday Kannada for "wandering". *Ale* also means "wave".

## What it does

- **Blocks ads and trackers** from the start, and comes with Ghostery. If a site
  refuses to open while its ads are blocked, Aleyo stops blocking on that site.
- **Downloads faster** where a site limits the speed of each connection, by using several at once. Paused downloads continue after a restart.
- **Torrents**: magnet links and `.torrent` files, with a choice of files.
- **Private window** that forgets its history, cookies and logins when closed.
- **Tabs down the side or across the top**, with groups, pinning, two pages side by side, and sleep for unused ones.
- **Extensions** in Chrome's format, from a file or folder. Not all of them work.
- **Light and dark start pages**, or a picture of your own.

| Dark theme | Settings |
| --- | --- |
| ![Start page in the dark theme](docs/dark.png) | ![Settings](docs/settings.png) |

## Install

1. Download `aleyo-setup.exe` from [Releases](https://github.com/sharathcm17/aleyo-Windows/releases/latest) and open it.
2. Windows may say it does not know the publisher, because the installer is not
   signed with a paid certificate. If you trust this page, choose **More info**,
   then **Run anyway**.

For 64-bit Windows 10 and 11. It installs for your own account only and needs no
administrator. Pages are shown by Microsoft's WebView2, which Windows 11 has; on
Windows 10 the installer offers Microsoft's download page if it is missing.

Aleyo says so in Settings when there is a newer version. It keeps no account and
does not save passwords.

`aleyo.exe example.com` opens an address, and `--profile NAME` another profile.

## Build on Windows

    cargo run --release

With the default MSVC toolchain no extra DLL is needed. The first build fetches
Rust 1.98 and the download engine, and takes several minutes.

`installer/build.sh` builds the installer on Linux (needs mingw-w64 and nsis).

### Making a release

Raise `version` in `Cargo.toml` and push to `main`. GitHub runs the tests, builds
the installer and puts it under Releases (`.github/workflows/release.yml`).
Pushes that leave the version alone are only tested and built.

Installed copies look for new releases in this repository. In a copy of the
project, set `ALEYO_REPO=owner/name` when building to use your own.

## Layout

| File | What it does |
| --- | --- |
| `src/main.rs` | Window and event loop |
| `src/browser.rs` | Tabs, page events, commands, shortcuts |
| `src/address.rs` | Decides between opening an address and searching |
| `src/engine.rs` | Full screen, downloads, page menu, sleeping tabs, shortcuts inside frames |
| `src/turbo.rs` | Fast downloads with several connections |
| `src/torrent.rs` | Torrents |
| `src/instance.rs` | One window per profile; takes links from other apps |
| `src/online.rs` | Search suggestions and update check |
| `src/bookmarks.rs` | Imports an exported bookmarks file |
| `ui/find.js` | Find on page |
| `src/extensions.rs` | Unpacks, reads and installs extensions |
| `src/shield.rs` | Blocks ads and trackers, keeps the filter lists fresh |
| `src/store.rs` | Settings, bookmarks, session, history on disk |
| `ui/index.html` | The whole interface; colours and sizes are the variables at the top |
| `ui/keys.js` | Keyboard shortcuts, loaded into every page |

Data is stored in `%LOCALAPPDATA%\Aleyo`, other profiles under `profiles` in it.
Aleyo was called Fernway up to version 0.12. If you used it, your data stays in
`%LOCALAPPDATA%\Fernway` and Aleyo goes on using it there, so logins and
extensions keep working. The installer removes the old app itself.

## Shortcuts

| Keys | Action |
| --- | --- |
| Ctrl+T, Ctrl+W, Ctrl+Shift+T | New, close, reopen tab |
| Ctrl+Shift+N | New private window |
| Ctrl+Shift+P | New private tab |
| Ctrl+Shift+Delete | Delete browsing data |
| Ctrl+Tab, Ctrl+Shift+Tab, Ctrl+1 to 9 | Switch tabs |
| Ctrl+L, Alt+D, F6 | Address field |
| Ctrl+D, Ctrl+Shift+O, Ctrl+Shift+B | Bookmark page, bookmark list, bookmark row |
| Ctrl+H, Ctrl+J, Ctrl+Shift+X | History, downloads, extensions |
| Ctrl+F | Find on page |
| F11 | Full screen |
| Ctrl+plus, Ctrl+minus, Ctrl+0 | Zoom |

Ctrl+R, Ctrl+P, F12 and Alt+arrows are handled by WebView2. Middle-click
closes a tab, right-click opens its menu, drag reorders it.

## Home page

Settings, Home page: four drawn scenes that follow the light or dark theme,
Plain, or a picture of your own (PNG, JPEG or WebP, up to 15 MB). A copy of the
picture is kept in Aleyo's data folder.

## Private window

The moon button next to New tab opens it. It runs on its own, with logins and
cookies separate from the main window. It reads your settings and bookmarks but
saves nothing: closing it deletes its history, cookies and cache. Files you
download stay. Extensions are off. Sites, your employer and your internet
provider can still see your visits.

## Delete browsing data

Settings, Delete browsing data: history, cookies and site data, and the cache,
for the last hour, day, week or all time. To delete one site's cookies only,
open the shield in the address field on that site.

## Ghostery

Comes with Aleyo and starts by itself, next to Aleyo's own ad blocker. Its
button is in the toolbar; switch it off under Extensions. While on, it sends
anonymous statistics about trackers to WhoTracks.Me. It does not run in private
tabs, where Aleyo's own blocker still does.

`assets/ghostery.zip` is Ghostery 10.6.18 for Chromium, built unchanged from
https://github.com/ghostery/ghostery-extension at commit 0b8d36fd with
`npm ci --ignore-scripts && node scripts/build.js chromium`, then zipped. It is only updated with
Aleyo; its block lists are partly refreshed by itself.

## Extensions

Open Extensions (Ctrl+Shift+X) and add a `.crx` or `.zip` file, or an unpacked
folder. Aleyo lists what the extension can do before anything is installed.
`sample-extension` is a small one to try first: it tints every page.

WebView2 runs the extension, and it supports fewer extension features than a
full browser. Expect trouble with extensions that manage tabs or windows, add
right-click items, or need their own side panel. There is no store page and no
automatic updating: add a newer file to update. Extensions stay off in private tabs.

## Fast downloads

Files of 5 MB and more are tried with 8 connections at once (4, 8 or 16 in
Settings). The normal download starts first and keeps going unless the fast one
proves it receives the same file in parts, so links that work only once, or
sites that refuse this, still download. It helps where a site limits the speed
of each connection. Where your own line is the limit, it makes no difference.

Paused and interrupted fast downloads can be continued after a restart. The
engine is from Mister Download Manager, see `NOTICE.md`.

## Torrents

Click a magnet link, or open a `.torrent` file from the Downloads panel. Aleyo
asks before it contacts anyone, then lets you choose files.

- Other people in a torrent can see your internet address. Torrents do not use
  the proxy set in Windows.
- You upload while you download. Uploading stops when the torrent finishes,
  unless "Keep sharing torrents after they finish" is on.
- Aleyo does not accept incoming connections, so it finds fewer people than a
  dedicated torrent app. uTP peers and v2-only magnet links are not supported.
- Trackers on a home network are ignored, and file names Windows cannot use
  safely are refused.
- Torrents from private tabs are not remembered. Unfinished ones are deleted
  when Aleyo closes.

Only download and share what you are allowed to.

## Ad blocking

On by default. The shield in the address field shows how many requests were
stopped on the page; click it to switch blocking off for one site or everywhere.

Rules come from EasyList and EasyPrivacy, and if switched on EasyList Cookie and
Fanboy Social, by the EasyList authors
(https://easylist.to), licensed GPL-3.0-or-later or CC BY-SA 3.0-or-later.
Aleyo does not include the lists. It downloads them at first start and
refreshes them every 4 days. A short built-in list is used until then. Matching
is done by the `adblock` crate by Brave (MPL-2.0).

Some video ads, such as those served from the same address as the video, are
not blocked.

`cargo test -- --ignored` also tests against the live lists.

## Licence

GPL-3.0-or-later, because the download engine is. See `LICENSE` and `NOTICE.md`.
