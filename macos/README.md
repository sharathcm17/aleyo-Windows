# Aleyo for Mac

Aleyo (ಅಲೆಯೋ, "wandering") is a light, private web browser written in Rust. Wander freely.

This is the Mac version. It shares its code with Aleyo for Windows and runs on Apple's own web engine, WebKit, for Macs with Apple chips or Intel and macOS 12.3 or later.

## What it does

- Tabs at the side or on top, tab groups, split view, pinned and sleeping tabs, profiles and private windows.
- The wander start page for light and dark, with a 12-hour clock.
- Ad, tracker and cookie-banner blocking with EasyList, EasyPrivacy and Fanboy's lists, compiled into Apple's content-blocking rules. You can switch it off for one site. When a site refuses to open with ads blocked, Aleyo lets that one site through.
- Fast downloads over several connections, with pause and resume, and torrents.
- Full-screen videos with a Fit, Fill screen and Stretch button.
- Bookmarks with folders and import, history, find on page, and suggestions.

## Installing

GitHub builds `Aleyo-mac.dmg` on every push. A new version in `Cargo.toml` is published under Releases. Open the .dmg and drag Aleyo to Applications.

Aleyo is not signed with an Apple developer ID, so macOS blocks it the first time. Open System Settings > Privacy & Security, scroll down and choose Open Anyway.

## Building it yourself

On a Mac with Rust installed:

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin
sh macos/bundle.sh
```

## Not on the Mac

- Browser extensions, including Ghostery: WebKit cannot run Chrome extensions. The built-in blocker covers ads, trackers and cookie banners.
- The count of blocked items: WebKit's rules block without reporting what they stopped.

## Licence

As for Aleyo on Windows; see LICENSE and NOTICE.md.
