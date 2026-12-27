#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod address;
mod bookmarks;
mod browser;
mod engine;
mod extensions;
mod instance;
mod online;
mod shield;
mod store;
mod torrent;
mod turbo;

use browser::{Browser, Event};
use tao::{
    dpi::LogicalSize,
    event::{Event as Tao, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    window::WindowBuilder,
};

/// `aleyo [--profile NAME] [--private] [--open] [ADDRESS]`. After --open the next
/// argument is always an address, so links from other apps cannot set options.
fn arguments(mut args: impl Iterator<Item = String>) -> (String, bool, Option<String>) {
    let (mut profile, mut private, mut url) = (String::new(), false, None);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--profile" => profile = browser::profile_name(&args.next().unwrap_or_default()),
            "--private" => private = true,
            "--open" => {
                url = args.next();
                break;
            }
            _ => url = Some(arg),
        }
    }
    (profile, private, url)
}

/// The app was called Fernway until version 0.13. Someone who used it keeps
/// the old folder: the engine ties logins and extensions to where it is.
fn data_dir(local: std::path::PathBuf) -> std::path::PathBuf {
    let (new, old) = (local.join("Aleyo"), local.join("Fernway"));
    if !new.exists() && old.join("profile.json").exists() { old } else { new }
}

fn main() -> wry::Result<()> {
    let (profile, private, url) = arguments(std::env::args().skip(1));
    let data = std::env::var_os("ALEYO_DATA").map(std::path::PathBuf::from).unwrap_or_else(|| {
        data_dir(dirs::data_local_dir().unwrap_or_else(std::env::temp_dir))
    });
    let folder = browser::folder(&data, &profile, private);
    if instance::hand_over(&folder, url.as_deref().unwrap_or("")) {
        return Ok(());
    }
    if private {
        // Left behind if an earlier private window was cut off.
        let _ = std::fs::remove_dir_all(&folder);
    }
    let events = EventLoopBuilder::<Event>::with_user_event().build();
    let builder = WindowBuilder::new()
        .with_title(if private { "Aleyo (private)" } else { "Aleyo" })
        .with_decorations(false)
        .with_inner_size(LogicalSize::new(1280.0, 820.0))
        .with_min_inner_size(LogicalSize::new(480.0, 360.0));
    #[cfg(windows)]
    let builder = {
        use tao::platform::windows::{IconExtWindows, WindowBuilderExtWindows};
        builder
            .with_undecorated_shadow(true)
            .with_window_icon(tao::window::Icon::from_resource(1, None).ok())
    };
    // A Mac window keeps its own red, yellow and green buttons over the page.
    #[cfg(target_os = "macos")]
    let builder = {
        use tao::platform::macos::WindowBuilderExtMacOS;
        builder.with_decorations(true).with_titlebar_transparent(true).with_fullsize_content_view(true).with_title_hidden(true)
    };
    let window = builder.build(&events).expect("could not open a window");
    #[cfg(target_os = "macos")]
    std::mem::forget(mac_menu());
    let mut browser = match Browser::new(window, events.create_proxy(), data, profile, private, url) {
        Ok(browser) => browser,
        Err(e) => {
            #[cfg(not(target_os = "linux"))]
            rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Error)
                .set_title("Aleyo could not start")
                .set_description(if cfg!(windows) {
                    format!("Aleyo needs the Microsoft WebView2 Runtime. Install it from Microsoft, then open Aleyo again.\n\nDetails: {e}")
                } else {
                    format!("Aleyo needs macOS 12.3 or later.\n\nDetails: {e}")
                })
                .show();
            return Err(e);
        }
    };

    events.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Tao::UserEvent(Event::Quit)
            | Tao::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                browser.close_down();
                *flow = ControlFlow::Exit;
            }
            Tao::UserEvent(e) => browser.handle(e),
            Tao::WindowEvent { event: WindowEvent::Resized(_), .. } => browser.resized(),
            _ => {}
        }
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn fernway_data_is_kept() {
        let local = std::env::temp_dir().join("aleyo-data-dir");
        let _ = std::fs::remove_dir_all(&local);
        assert_eq!(super::data_dir(local.clone()), local.join("Aleyo"));
        std::fs::create_dir_all(local.join("Fernway")).unwrap();
        std::fs::write(local.join("Fernway/profile.json"), "{}").unwrap();
        assert_eq!(super::data_dir(local.clone()), local.join("Fernway"));
        std::fs::create_dir_all(local.join("Aleyo")).unwrap();
        assert_eq!(super::data_dir(local.clone()), local.join("Aleyo"));
    }

    #[test]
    fn links_cannot_set_options() {
        let parse = |a: &[&str]| super::arguments(a.iter().map(|s| s.to_string()));
        assert_eq!(parse(&["--profile", "../Work", "a.com"]), ("Work".into(), false, Some("a.com".into())));
        assert_eq!(parse(&["--private"]), (String::new(), true, None));
        assert_eq!(parse(&["--open", "--profile", "x"]), (String::new(), false, Some("--profile".into())));
    }
}

/// Copy, paste and the other editing keys only work in pages on a Mac when
/// the app has an Edit menu.
#[cfg(target_os = "macos")]
fn mac_menu() -> muda::Menu {
    use muda::{Menu, PredefinedMenuItem as Item, Submenu};
    let menu = Menu::new();
    let app = Submenu::with_items("Aleyo", true, &[&Item::about(None, None), &Item::separator(), &Item::hide(None), &Item::hide_others(None), &Item::separator(), &Item::quit(None)]);
    let edit = Submenu::with_items("Edit", true, &[&Item::undo(None), &Item::redo(None), &Item::separator(), &Item::cut(None), &Item::copy(None), &Item::paste(None), &Item::select_all(None)]);
    let window = Submenu::with_items("Window", true, &[&Item::minimize(None), &Item::fullscreen(None)]);
    for sub in [app, edit, window] {
        if let Err(e) = sub.and_then(|sub| menu.append(&sub)) {
            eprintln!("menu: {e}");
        }
    }
    menu.init_for_nsapp();
    menu
}
