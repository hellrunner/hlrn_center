#![windows_subsystem = "windows"]
mod carry;
mod catalog;
mod demo;
mod engine;
mod look;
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
        ["--demo", "search"] => (true, ui::Page::Search),
        ["--demo", "here"] => (true, ui::Page::Here),
        ["--demo", "settings"] => (true, ui::Page::Settings),
        // For checks: what the program sees, without a window.
        ["--list"] => {
            let e = engine::Engine { shared: Arc::default(), dir: store::data_dir(), wake: Arc::new(|| {}) };
            let own = e.dir.as_deref().map(|d| store::load(d, "own.json")).unwrap_or_default();
            e.shared.state().facts.home = e.dir.as_deref().map(store::Settings::load).unwrap_or_default().home;
            e.shared.state().set_own(own);
            e.check_now();
            let s = e.shared.state();
            println!("winget: {:?}, newer hlrn_center: {:?}, trouble: {:?}", s.winget, s.me, s.trouble);
            for i in &s.items {
                let x = &s.status[&i.key];
                println!("{:32} installed {:24} latest {:18} {}", i.key, format!("{:?}", x.installed), format!("{:?}", x.latest), if x.update { "UPDATE" } else { "" });
            }
            for (k, c) in &s.facts.copies {
                println!("{k}: {} {:?}, shortcut: {}", c.path.display(), c.version, c.link);
            }
            for h in engine::others(&s) {
                println!("also here: {} {} {:?}", h.name, h.version, h.id);
            }
            return Ok(());
        }
        // For checks: downloads a file and compares its checksum or signature, installs nothing.
        ["--get", key, dir] => {
            println!("{key}: {:?}", engine::get_only(key, dir.as_ref()));
            return Ok(());
        }
        // Started by the program itself, see `win::Helper`.
        ["--helper", pipe, restore, ref keys @ ..] => {
            let _ = engine::helper(pipe, restore, keys);
            return Ok(());
        }
        ["--update"] => {
            println!("{:?}", engine::update_now().map(|r| r.0));
            return Ok(());
        }
        // Settings of programs, without the list of programs.
        ["--save", file] => {
            let set = store::Set { settings: carry::collect(), ..Default::default() };
            let file = std::path::Path::new(file);
            let r = store::save(file.parent().unwrap_or(file), &file.file_name().unwrap_or_default().to_string_lossy(), &set);
            println!("{:?}: {r:?}", set.settings.iter().map(|k| (k.key.as_str(), k.files.len())).collect::<Vec<_>>());
            return Ok(());
        }
        ["--restore", file] => {
            let e = engine::Engine { shared: Arc::default(), dir: store::data_dir(), wake: Arc::new(|| {}) };
            e.shared.state().set_own(vec![]);
            e.shared.state().facts.apps = win::installed();
            let r = store::read_set(file.as_ref()).and_then(|s| {
                e.set_pending(s.settings);
                e.restore_now(&e.dir.clone().ok_or("нет папки данных")?)
            });
            println!("{r:?}");
            return Ok(());
        }
        ["--search", what] => {
            let e = engine::Engine { shared: Arc::default(), dir: None, wake: Arc::new(|| {}) };
            e.search(what);
            while e.shared.state().search == engine::Search::Busy {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            println!("{:#?}", e.shared.state().search);
            return Ok(());
        }
        // The same as ticking programs in the window.
        ["--install", ref keys @ ..] if !keys.is_empty() => {
            let e = engine::Engine { shared: Arc::default(), dir: store::data_dir(), wake: Arc::new(|| {}) };
            let own = e.dir.as_deref().map(|d| store::load(d, "own.json")).unwrap_or_default();
            e.shared.state().set_own(own);
            let store::Settings { folder, home, .. } = e.dir.as_deref().map(store::Settings::load).unwrap_or_default();
            e.shared.state().facts.home = home;
            e.look();
            let keys: Vec<String> = keys.iter().map(|k| k.to_string()).collect();
            let list = e.queue(&keys);
            e.work_now(list, &folder);
            for (key, job) in &e.shared.state().jobs {
                println!("{key}: {}", if job.busy() { "нет такой программы".into() } else { format!("{job:?}") });
            }
            return Ok(());
        }
        _ => {
            println!("--list | --install <program>... | --update | --search <name> | --save <file> | --restore <file> | --get <program> <folder> | --no-focus | --demo [work|own|here|search|settings]");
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
