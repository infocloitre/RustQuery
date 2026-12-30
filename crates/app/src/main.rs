//! RustQuery : client de bureau pour PostgreSQL, MySQL, SQL Server et MongoDB.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod bench;
mod builder;
mod cmd;
mod colors;
mod conn;
mod data;
mod docs;
mod grid;
mod links;
mod palette;
mod pipeline;
mod prelude;
mod query;
mod settings;
mod state;
mod structure;
mod tools;
mod tour;
mod tree;
mod workspace;

use gpui::{px, size, App, Bounds, Window, WindowBounds, WindowOptions};
use gpui_component::{Root, Theme, ThemeMode};
use prelude::*;
use rustquery_core::secrets::Vault;
use rustquery_core::store::Store;

/// Langue des textes du cœur, de l'application et des composants (ERG-01).
pub fn set_lang(l: &str) {
    rustquery_core::set_english(l == "en");
    gpui_component::set_locale(if l == "en" { "en" } else { "fr" });
}

pub fn set_theme(t: &str, window: &mut Window, cx: &mut App) {
    apply_theme(t, Some(window), cx);
    let t = t.to_string();
    state::save_settings(cx, move |s| s.theme = t);
}

fn apply_theme(t: &str, window: Option<&mut Window>, cx: &mut App) {
    match t {
        "dark" => Theme::change(ThemeMode::Dark, window, cx),
        "light" => Theme::change(ThemeMode::Light, window, cx),
        _ => Theme::sync_system_appearance(window, cx),
    }
}

fn main() {
    let started = std::time::Instant::now();
    rustquery_core::init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = args.iter().position(|a| a == "--data").and_then(|i| args.get(i + 1)).map(PathBuf::from).unwrap_or_else(|| if bench::requested() || tour::requested() { std::env::temp_dir().join(format!("rustquery-bench-{}", std::process::id())) } else { Store::default_dir() });
    let store = match Store::open(&dir.join("rustquery.db")) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("{}", e.full());
            std::process::exit(1);
        }
    };
    let vault = Arc::new(if bench::requested() || tour::requested() { Vault::memory() } else { Vault::system() });
    let set: state::Settings = store.get("settings").unwrap_or_default();
    set_lang(&set.lang);

    // Planificateur seul, sans fenêtre : lancé à l'ouverture de session Windows (OUT-09).
    if args.iter().any(|a| a == "--scheduler") {
        runtime().block_on(rustquery_core::scheduler::serve(store, vault, |_| {}));
        return;
    }
    if set.scheduler {
        let (s, v) = (store.clone(), vault.clone());
        runtime().spawn(async move { rustquery_core::scheduler::serve(s, v, |_| {}).await });
    }

    gpui_platform::application().with_assets(gpui_kit_assets::AllAssets).run(move |cx: &mut App| {
        gpui_component::init(cx);
        let conns = store.connections().unwrap_or_default();
        cx.set_global(Core { store, vault, set: set.clone(), conns, sessions: Default::default(), opening: Default::default(), ws: None });
        cmd::bind(cx);
        let bounds = Bounds::centered(None, size(px(1360.), px(860.)), cx);
        let opts = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), titlebar: Some(gpui_component::TitleBar::title_bar_options()), window_min_size: Some(size(px(760.), px(480.))), app_id: Some("rustquery".into()), ..Default::default() };
        cx.open_window(opts, move |window, cx| {
            window.set_window_title("RustQuery");
            apply_theme(&set.theme, Some(window), cx);
            let w = cx.new(|cx| workspace::Workspace::new(window, cx));
            cx.global_mut::<Core>().ws = Some(w.clone());
            w.update(cx, |w, cx| w.restore(window, cx));
            let w2 = w.clone();
            window.on_window_should_close(cx, move |_, cx| {
                w2.update(cx, |w, cx| w.persist(true, cx));
                true
            });
            if std::env::var_os("RUSTQUERY_TRACE").is_some() {
                window.on_next_frame(move |_, _| eprintln!("premiere image : {} ms", started.elapsed().as_millis()));
            }
            if bench::requested() {
                bench::start(started, window, cx);
            }
            if tour::requested() {
                tour::start(window, cx);
            }
            cx.new(|cx| Root::new(w, window, cx))
        })
        .detach_and_log_err(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}
