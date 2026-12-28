//! Made-up state for `--demo`: for screenshots and for a safe look around. Nothing is installed.
use crate::catalog::Own;
use crate::engine::{Job, State, Winget};
use crate::store::Record;
use crate::win::Installed;

pub fn fill(s: &mut State) {
    s.set_own(vec![
        Own { name: "Мои шрифты".into(), link: "https://example.com/files/fonts.zip".into() },
        Own { name: "ShareX".into(), link: "https://github.com/ShareX/ShareX".into() },
        Own { name: "Firefox".into(), link: "Mozilla.Firefox".into() },
    ]);
    let app = |name: &str, version: &str| Installed { name: name.into(), version: version.into(), exe: Some(r"C:\demo.exe".into()) };
    s.facts.apps = vec![app("hlrn_autostart", "1.2.1"), app("Steam", "2.10.91.91"), app("Telegram Desktop", "7.5.4"), app("Capacities", "1.73.1"), app("Google Chrome", "159.0.8154.113"), app("7-Zip 26.04 (x64)", "26.04")];
    for (k, v) in [("hlrn_autostart", "v1.3.0"), ("hlrn_bluetooth", "v0.8.0"), ("hlrn_disk", "v0.1.0"), ("hlrn_ps5_gamepad", "v0.8.0-beta"), ("capacities", "1.75.3"), ("7zip.7zip", "26.06")] {
        s.facts.latest.insert(k.into(), v.into());
    }
    s.facts.records.insert("hlrn_bluetooth".into(), Record { version: "v0.8.0".into(), path: std::env::current_exe().unwrap_or_default() });
    s.winget = Winget::Ready;
    s.judge();
}

pub fn work(s: &mut State) {
    s.working = true;
    s.jobs = [
        ("hlrn_autostart", Job::Done("Готово".into())),
        ("hlrn_disk", Job::Loading(Some(0.62))),
        ("Anthropic.Claude", Job::Waiting),
        ("Termius.Termius", Job::Failed("Нет связи с сайтом. Проверь интернет или VPN".into())),
        ("Discord.Discord", Job::Waiting),
    ]
    .map(|(k, j)| (k.to_string(), j))
    .into();
}
