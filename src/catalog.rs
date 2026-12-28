//! What can be installed and where it comes from.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Hlrn,
    Work,
    Net,
    Talk,
    Media,
    Pc,
    Own,
}

impl Group {
    pub const ALL: [Self; 7] = [Self::Hlrn, Self::Work, Self::Net, Self::Talk, Self::Media, Self::Pc, Self::Own];

    pub fn name(self) -> &'static str {
        match self {
            Self::Hlrn => "Программы HLRN",
            Self::Work => "Работа",
            Self::Net => "Интернет и игры",
            Self::Talk => "Общение",
            Self::Media => "Музыка и видео",
            Self::Pc => "Железо",
            Self::Own => "Свои ссылки",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// Package id in winget, the installer built into Windows.
    Winget(String),
    /// One exe from the latest GitHub release, kept in `<dir>` of the folder for portable programs.
    /// `setup`: the program can install itself with `--install`.
    App { repo: &'static str, exe: &'static str, dir: &'static str, setup: bool },
    /// A folder with `latest.yml` (electron-updater) next to the installer.
    Yml { base: &'static str, args: &'static str, signer: &'static str },
    /// A constant address of an installer. Its version is not known before the download.
    Setup { url: &'static str, args: &'static str, signer: &'static str },
    /// Latest release of any GitHub repository, saved into the user's folder.
    Repo(String),
    /// Any file, saved into the user's folder; archives are unpacked.
    File(String),
}

#[derive(Clone, Debug)]
pub struct Item {
    /// Stays the same between versions: lists of programs are saved with it.
    pub key: String,
    pub name: String,
    pub note: String,
    pub group: Group,
    pub source: Source,
    /// How Windows names it among installed programs, lower case. "=x": the whole name, otherwise its beginning.
    pub reg: &'static str,
    pub site: String,
    /// Its installer needs administrator rights, see "Scope" in the winget manifests.
    pub admin: bool,
}

impl Item {
    pub fn from(&self) -> String {
        match &self.source {
            Source::Winget(id) => format!("winget · {id}"),
            Source::App { repo, .. } => format!("GitHub · {repo}"),
            Source::Repo(repo) => format!("GitHub · {repo}"),
            Source::Yml { .. } | Source::Setup { .. } => format!("Официальный сайт · {}", self.site.trim_start_matches("https://")),
            Source::File(url) => url.clone(),
        }
    }
}

/// Installed for the whole computer. The rest goes to the user's own folders and must not be run as administrator.
const ADMIN: [&str; 10] = [
    "7zip.7zip", "Bambulab.Bambustudio", "Google.Chrome.EXE", "Guru3D.Afterburner", "NZXT.CAM", "Valve.Steam", "VideoLAN.VLC", "capacities", "qBittorrent.qBittorrent", "telemost",
];

pub fn builtin() -> Vec<Item> {
    use Group::*;
    let item = |key: &str, name: &str, note: &str, group, source, reg, site: &str| Item { key: key.into(), name: name.into(), note: note.into(), group, source, reg, site: site.into(), admin: ADMIN.contains(&key) };
    let hlrn = |repo: &'static str, exe, dir, setup, note: &str| {
        let name = repo.rsplit('/').next().unwrap();
        item(name, name, note, Hlrn, Source::App { repo, exe, dir, setup }, if setup { "=hlrn_autostart" } else { "" }, &format!("https://github.com/{repo}"))
    };
    let winget = |id: &str, name: &str, note: &str, group, reg, site: &str| item(id, name, note, group, Source::Winget(id.into()), reg, site);
    vec![
        hlrn("hellrunner/hlrn_autostart", "hlrn_autostart.exe", r"HLRN\autostart", true, "Что запускается вместе с Windows"),
        hlrn("hellrunner/hlrn_bluetooth", "hlrn_bluetooth.exe", r"HLRN\bluetooth", false, "Bluetooth-устройства и их заряд"),
        hlrn("hellrunner/hlrn_disk", "hlrn_disk.exe", r"HLRN\disk", false, "Здоровье и скорость дисков"),
        hlrn("hellrunner/hlrn_ps5_gamepad", "hlrn_ps5_gamepad.exe", r"HLRN\ps5_gamepad", false, "Геймпад PS5 по Bluetooth как по кабелю"),
        winget("Anthropic.Claude", "Claude", "ИИ-помощник", Work, "=claude", "https://claude.ai/download"),
        item("capacities", "Capacities", "Заметки и база знаний", Work, Source::Yml { base: "https://2vks4.upcloudobjects.com/capacities-desktop-app/", args: "/S", signer: "Capacities" }, "=capacities", "https://capacities.io/download-app"),
        winget("Termius.Termius", "Termius", "SSH-клиент для серверов", Work, "termius", "https://termius.com/download/windows"),
        winget("7zip.7zip", "7-Zip", "Архивы", Work, "7-zip", "https://www.7-zip.org"),
        winget("Bambulab.Bambustudio", "Bambu Studio", "Подготовка моделей к 3D-печати", Work, "=bambu studio", "https://bambulab.com/download/studio"),
        winget("Google.Chrome.EXE", "Google Chrome", "Браузер", Net, "=google chrome", "https://www.google.com/chrome/"),
        winget("qBittorrent.qBittorrent", "qBittorrent", "Торренты", Net, "qbittorrent", "https://www.qbittorrent.org/download"),
        winget("Valve.Steam", "Steam", "Игры", Net, "=steam", "https://store.steampowered.com/about/"),
        winget("Telegram.TelegramDesktop", "Telegram", "Мессенджер", Talk, "=telegram desktop", "https://desktop.telegram.org"),
        winget("Discord.Discord", "Discord", "Голос и чаты", Talk, "=discord", "https://discord.com/download"),
        item("telemost", "Яндекс Телемост", "Видеовстречи", Talk, Source::Setup { url: "https://telemost.yandex.ru/download-desktop", args: "", signer: "YANDEX LLC" }, "=яндекс телемост", "https://telemost.yandex.ru"),
        winget("mpv.net", "mpv.net", "Видеоплеер, проще и легче VLC", Media, "mpv.net", "https://github.com/mpvnet-player/mpv.net"),
        winget("VideoLAN.VLC", "VLC", "Видеоплеер, открывает почти всё", Media, "=vlc media player", "https://www.videolan.org/vlc/"),
        winget("Spotify.Spotify", "Spotify", "Музыка", Media, "=spotify", "https://www.spotify.com/download/windows/"),
        winget("Yandex.Music", "Яндекс Музыка", "Музыка", Media, "яндекс музыка", "https://music.yandex.ru/download/"),
        winget("NZXT.CAM", "NZXT CAM", "Охлаждение и подсветка NZXT", Pc, "nzxt cam", "https://nzxt.com/software/cam"),
        winget("Guru3D.Afterburner", "MSI Afterburner", "Разгон и датчики видеокарты", Pc, "msi afterburner", "https://www.msi.com/Landing/afterburner/graphics-cards"),
        item("stuttometer", "Stuttometer", "Ищет, почему дёргаются игры", Pc, Source::App { repo: "xdr0p/stuttometer", exe: "stuttometer_gui.exe", dir: "Stuttometer", setup: false }, "", "https://github.com/xdr0p/stuttometer"),
    ]
}

/// What the user has added: a name and a link, a repository or a winget id.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Own {
    pub name: String,
    pub link: String,
}

fn word(s: &str) -> bool {
    !s.is_empty() && !s.starts_with(['-', '.']) && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.+".contains(c))
}

/// Tells what a link is. The text goes into addresses and command lines, so everything odd is refused.
pub fn parse(link: &str) -> Result<Source, &'static str> {
    let link = link.trim();
    if link.chars().any(|c| c.is_whitespace() || c.is_control() || c == '"') {
        return Err("В ссылке не должно быть пробелов и кавычек");
    }
    let lower = link.to_ascii_lowercase();
    if let Some(path) = ["https://github.com/", "http://github.com/", "github.com/"].iter().find_map(|p| lower.starts_with(p).then(|| &link[p.len()..])) {
        let parts: Vec<&str> = path.split(['?', '#']).next().unwrap_or("").trim_end_matches('/').split('/').collect();
        if let [owner, repo, rest @ ..] = &parts[..]
            && word(owner)
            && word(repo)
            && matches!(rest, [] | ["releases"] | ["releases", "latest"] | ["releases", "tag", _])
        {
            return Ok(Source::Repo(format!("{owner}/{}", repo.trim_end_matches(".git"))));
        }
        if !lower.starts_with("http") {
            return Err("Добавь https:// в начало ссылки");
        }
    }
    if lower.starts_with("https://") || lower.starts_with("http://") {
        let host = lower.split('/').nth(2).unwrap_or("");
        return if host.contains('.') && !host.contains('@') { Ok(Source::File(link.into())) } else { Err("Не похоже на ссылку") };
    }
    if word(link) && link.contains('.') && !link.contains("..") { Ok(Source::Winget(link.into())) } else { Err("Нужна ссылка на файл, репозиторий GitHub или id из winget") }
}

impl Own {
    pub fn item(&self) -> Option<Item> {
        let source = parse(&self.link).ok()?;
        let (note, site) = match &source {
            Source::Repo(r) => ("Последняя версия с GitHub", format!("https://github.com/{r}")),
            Source::File(u) => ("Файл из интернета", u.clone()),
            _ => ("Добавлено тобой", String::new()),
        };
        Some(Item { key: format!("own:{}", self.link), name: self.name.clone(), note: note.into(), group: Group::Own, source, reg: "", site, admin: false })
    }
}

/// Is `new` a later version than `old`? Unknown shapes are never "later".
/// `strict`: with equal numbers any other text counts, so that 1.0-beta gives way to 1.0.
pub fn newer(new: &str, old: &str, strict: bool) -> bool {
    let numbers = |s: &str| -> Vec<u64> {
        let mut v = vec![];
        for part in s.trim().trim_start_matches(['v', 'V']).split('.') {
            let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
            let Ok(n) = digits.parse() else { break };
            v.push(n);
            if digits.len() < part.len() {
                break;
            }
        }
        while v.last() == Some(&0) {
            v.pop();
        }
        v
    };
    let (a, b) = (numbers(new), numbers(old));
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let clean = |s: &str| s.trim().trim_start_matches(['v', 'V']).to_string();
    a > b || strict && a == b && old.contains('-') && clean(new) != clean(old)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(newer("26.06", "26.04", false) && newer("5.3.2", "4.6.6", false) && newer("v1.3.0", "1.2.1", true) && newer("1.10", "1.9", false));
        assert!(!newer("4.76.9", "4.76.9-b", false) && !newer("19.39161.7", "20.3155.1.0", false) && !newer("0.16.2", "0.16.2.0", true));
        assert!(newer("v0.9.0", "v0.9.0-beta", true) && !newer("v0.8.0-beta", "0.8.0-beta", true) && !newer("v0.8.0-beta", "v0.8.0", true));
        assert!(!newer("latest", "1.0", true) && !newer("2.0", "Unknown", true));
    }

    #[test]
    fn links() {
        assert_eq!(parse("https://github.com/a/b.git"), Ok(Source::Repo("a/b".into())));
        assert_eq!(parse(" github.com/a/b/releases/latest "), Ok(Source::Repo("a/b".into())));
        for file in ["https://github.com/a/b/releases/download/v1/x.zip", "https://github.com/a/b/archive/main.zip", "http://site.ru/x.7z?a=1"] {
            assert_eq!(parse(file), Ok(Source::File(file.into())));
        }
        assert_eq!(parse("Mozilla.Firefox"), Ok(Source::Winget("Mozilla.Firefox".into())));
        for bad in ["", "firefox", "--override.x", "a b.c", "ftp://a.b/c", "https://a", "https://u@site.ru/x", "https://a.b/\"x", r"..\a.b", "file:///c:/x.exe"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn list_is_sound() {
        let all = builtin();
        assert!(ADMIN.iter().all(|k| all.iter().any(|i| i.key == *k)));
        assert!(crate::carry::PLACES.iter().all(|p| all.iter().any(|i| i.key == p.key)));
        for (i, a) in all.iter().enumerate() {
            assert!(all[..i].iter().all(|b| b.key != a.key), "{}", a.key);
            assert!(a.reg == a.reg.to_lowercase() && a.site.starts_with("https://"));
            if let Source::Winget(id) = &a.source {
                assert_eq!(parse(id), Ok(a.source.clone()));
            }
        }
    }
}
