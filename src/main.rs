#![windows_subsystem = "windows"]
mod catalog;
mod demo;
mod engine;
mod store;
mod theme;
mod ui;
mod win;

use std::sync::Arc;

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (demo, start) = match args[..] {
        [] | ["--no-focus"] => (false, ui::Page::List(None)),
        ["--demo"] => (true, ui::Page::List(None)),
        ["--demo", "work"] => (true, ui::Page::Work),
        ["--demo", "own"] => (true, ui::Page::List(Some(catalog::Group::Own))),
        ["--demo", "settings"] => (true, ui::Page::Settings),
        // For checks: what the program sees, without a window.
        ["--list"] => {
            let e = engine::Engine { shared: Arc::default(), dir: store::data_dir(), wake: Arc::new(|| {}) };
            let own = e.dir.as_deref().map(|d| store::load(d, "own.json")).unwrap_or_default();
            e.shared.state().set_own(own);
            e.check_now();
            let s = e.shared.state();
            println!("winget: {:?}, newer hlrn_center: {:?}, trouble: {:?}", s.winget, s.me, s.trouble);
            for i in &s.items {
                let x = &s.status[&i.key];
                println!("{:32} installed {:24} latest {:18} {}", i.key, format!("{:?}", x.installed), format!("{:?}", x.latest), if x.update { "UPDATE" } else { "" });
            }
            return Ok(());
        }
        // For checks: downloads a file and compares its checksum or signature, installs nothing.
        ["--get", key, dir] => {
            println!("{key}: {:?}", engine::get_only(key, dir.as_ref()));
            return Ok(());
        }
        // The same as ticking programs in the window.
        ["--install", ref keys @ ..] if !keys.is_empty() => {
            let e = engine::Engine { shared: Arc::default(), dir: store::data_dir(), wake: Arc::new(|| {}) };
            let own = e.dir.as_deref().map(|d| store::load(d, "own.json")).unwrap_or_default();
            e.shared.state().set_own(own);
            let folder = e.dir.as_deref().map(store::Settings::load).unwrap_or_default().folder;
            for (key, result) in e.install_now(keys, &folder) {
                println!("{key}: {result:?}");
            }
            return Ok(());
        }
        _ => {
            println!("--list | --install <program>... | --get <program> <folder> | --no-focus | --demo [work|own|settings]");
            return Ok(());
        }
    };
    let view = eframe::egui::ViewportBuilder::default().with_inner_size(ui::SIZE).with_resizable(false).with_decorations(false).with_transparent(true).with_icon(theme::icon());
    // For checks: does not take the keyboard away from the program in use.
    let view = if demo || args == ["--no-focus"] { view.with_active(false) } else { view };
    let options = eframe::NativeOptions { viewport: view, centered: true, ..Default::default() };
    let result = eframe::run_native("hlrn_center", options, Box::new(move |cc| Ok(Box::new(ui::App::new(&cc.egui_ctx, demo, start)))));
    if let Err(e) = &result {
        // There is no console, so without this the program would just not appear.
        win::show_error(&format!("Окно не открылось. Скорее всего, нужен свежий драйвер видеокарты (OpenGL 2.0 или новее).\n\n{e}"));
    }
    result
}
