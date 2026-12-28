//! Made-up state for `--demo`: for screenshots and for a safe look around. Nothing is installed.
use crate::catalog::Own;
use crate::engine::{Found, Here, Job, Search, State, Winget};
use crate::look::Copy;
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
    s.facts.home = r"D:\Программы".into();
    let copy = |path: &str, version: &str| Copy { path: path.into(), version: version.into(), link: true, ..Default::default() };
    s.facts.copies.insert("hlrn_bluetooth".into(), copy(r"D:\Программы\HLRN\bluetooth\hlrn_bluetooth.exe", "v0.8.0"));
    let here = |name: &str, version: &str, latest: Option<&str>, id: Option<&str>| Here { name: name.into(), version: version.into(), latest: latest.map(Into::into), id: id.map(Into::into) };
    s.facts.here = vec![
        here("Audacity 3.7.5", "3.7.5", None, Some("Audacity.Audacity")),
        here("Git", "2.56.0", Some("2.56.1"), Some("Git.Git")),
        here("Notepad++ (64-bit x64)", "8.9.6", None, Some("Notepad++.Notepad++")),
        here("OBS Studio", "32.1.0", Some("32.1.2"), Some("OBSProject.OBSStudio")),
        here("Python 3.12.10 (64-bit)", "3.12.10", None, Some("Python.Python.3.12")),
        here("Драйвер принтера", "4.2", None, None),
        here("Программа для сканера", "1.5", None, None),
    ];
    s.facts.notes.insert("hlrn_autostart".into(), "Новая вкладка \"Сон\": кто будил компьютер, кто не даёт ему уснуть прямо сейчас и кому можно запретить его будить.".into());
    s.winget = Winget::Ready;
    s.judge();
}

/// The answer to a search for "fire".
pub fn search(s: &mut State) {
    let hit = |name: &str, id: &str, version: &str| Found { name: name.into(), id: id.into(), version: version.into() };
    s.search = Search::Ready(vec![hit("Firefox Developer Edition", "Mozilla.Firefox.DeveloperEdition", "163.0"), hit("FireAlpaca", "FireAlpaca.FireAlpaca", "2.13.4"), hit("Firezone", "Firezone.Client.GUI", "1.5.8")]);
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
