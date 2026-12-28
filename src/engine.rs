//! Finds out what is installed, what is newer, and installs it.
use crate::carry::{self, Kept};
use crate::catalog::{Group, Item, Own, Source, builtin, newer};
use crate::look::{self, Copy, default_home, shortcut};
use crate::store::{self, Record, Records, Set};
use crate::win::{self, Installed, Res, STOPPED, Said, err};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const ME: &str = "hellrunner/hlrn_center";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Job {
    Waiting,
    /// Share of the file, when its size is known.
    Loading(Option<f32>),
    Installing,
    Done(String),
    Failed(String),
}

impl Job {
    pub fn busy(&self) -> bool {
        matches!(self, Self::Waiting | Self::Loading(_) | Self::Installing)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Winget {
    #[default]
    Unknown,
    Ready,
    Missing,
    Fixing,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    /// Empty: installed, but the version is not known.
    pub installed: Option<String>,
    pub latest: Option<String>,
    pub exe: Option<PathBuf>,
    /// Put here by this program, so it may remove it too.
    pub mine: bool,
    /// A portable copy the user keeps in a place of their own.
    pub found: bool,
    /// A portable program without a place in the Start menu.
    pub no_link: bool,
    /// There is something newer and the user wants it.
    pub update: bool,
    /// The user has asked to leave this version alone.
    pub held: bool,
}

/// What Windows, winget and the sites have said.
#[derive(Default)]
pub struct Facts {
    pub apps: Vec<Installed>,
    /// Winget id to the installed version and a newer one.
    pub winget: HashMap<String, (String, Option<String>)>,
    /// `Item::key` to the latest version.
    pub latest: HashMap<String, String>,
    pub records: Records,
    pub held: BTreeSet<String>,
    /// `Item::key` to what its author says about the latest version.
    pub notes: HashMap<String, String>,
    /// Portable programs by `Item::key`.
    pub copies: HashMap<String, Copy>,
    /// The folder for portable programs; empty: the usual one.
    pub home: PathBuf,
    /// Everything winget sees on this computer, without parts of Windows and games of Steam.
    pub here: Vec<Here>,
}

impl Facts {
    fn home(&self) -> PathBuf {
        if self.home.as_os_str().is_empty() { default_home() } else { self.home.clone() }
    }
}

/// A program installed on this computer.
#[derive(Clone, Debug, PartialEq)]
pub struct Here {
    pub name: String,
    pub version: String,
    pub latest: Option<String>,
    /// None: winget cannot install it.
    pub id: Option<String>,
}

/// One answer of a winget search.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub name: String,
    pub id: String,
    pub version: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Search {
    #[default]
    None,
    Busy,
    Ready(Vec<Found>),
    Failed(String),
}

#[derive(Default)]
pub struct State {
    pub items: Vec<Item>,
    pub own: Vec<Own>,
    pub facts: Facts,
    pub status: HashMap<String, Status>,
    pub jobs: HashMap<String, Job>,
    pub checking: bool,
    pub working: bool,
    pub winget: Winget,
    /// A newer version of this very program.
    pub me: Option<String>,
    pub trouble: Option<String>,
    /// Good news to show once.
    pub news: Option<String>,
    pub search: Search,
    /// Settings out of a saved list that are not back in their places yet.
    pub pending: Vec<Kept>,
    /// A list from the internet.
    pub incoming: Option<Res<Set>>,
}

impl State {
    pub fn judge(&mut self) {
        self.status = self.items.iter().map(|i| (i.key.clone(), judge(i, &self.facts))).collect();
    }

    pub fn set_own(&mut self, own: Vec<Own>) {
        self.items = builtin();
        for i in own.iter().filter_map(Own::item) {
            if self.items.iter().all(|x| x.key != i.key) {
                self.items.push(i);
            }
        }
        self.own = own;
        self.judge();
    }
}

#[derive(Default)]
pub struct Shared {
    state: Mutex<State>,
    pub stop: AtomicBool,
}

impl Shared {
    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn registered<'a>(apps: &'a [Installed], reg: &str) -> Option<&'a Installed> {
    if reg.is_empty() {
        return None;
    }
    apps.iter().find(|a| {
        let name = a.name.to_lowercase();
        reg.strip_prefix('=').map_or_else(|| name.starts_with(reg), |whole| name == whole)
    })
}

fn judge(i: &Item, f: &Facts) -> Status {
    let mut s = Status { latest: f.latest.get(&i.key).cloned(), ..Default::default() };
    if let Some(a) = registered(&f.apps, i.reg) {
        (s.installed, s.exe) = (Some(a.version.clone()), a.exe.clone());
    }
    let portable = matches!(i.source, Source::App { setup: false, .. });
    if let Some(r) = f.records.get(&i.key).filter(|r| !portable && r.path.exists()) {
        s.mine = true;
        s.exe = Some(r.path.clone());
        s.installed.get_or_insert(r.version.clone());
    }
    match &i.source {
        Source::Winget(id) => {
            if let Some((now, next)) = f.winget.get(&id.to_lowercase()) {
                s.installed = Some(now.clone());
                s.latest = next.clone().or(s.latest);
            }
        }
        Source::App { exe, dir, setup: true, .. } if s.installed.is_none() => {
            let file = default_home().join(dir).join(exe);
            if file.exists() {
                (s.installed, s.exe) = (Some(win::file_version(&file).unwrap_or_default()), Some(file));
            }
        }
        Source::App { exe, dir, setup: false, .. } => {
            if let Some(c) = f.copies.get(&i.key) {
                // After a new Windows there are no records, but the place tells who has put it there.
                let ours = dir.starts_with("HLRN") && [f.home(), default_home()].iter().any(|h| h.join(dir).join(exe) == c.path);
                s.mine = ours || f.records.get(&i.key).is_some_and(|r| r.path == c.path && !r.found);
                (s.found, s.no_link) = (!s.mine, !c.link);
                (s.installed, s.exe) = (Some(c.version.clone()), Some(c.path.clone()));
            }
        }
        _ => {}
    }
    let strict = matches!(i.source, Source::App { .. } | Source::Repo(_));
    s.held = f.held.contains(&i.key);
    s.update = !s.held && s.installed.as_deref().zip(s.latest.as_deref()).is_some_and(|(old, new)| newer(new, old, strict));
    s
}

// ---- winget

/// One call at a time: two of them get in each other's way and fail with an internal error.
fn winget(args: &[&str]) -> Res<(u32, String)> {
    const INTERNAL: u32 = 0x8A15_0001;
    static TURN: Mutex<()> = Mutex::new(());
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let near = winget_path()?;
    let call = || win::run(&near, args, &[]).or_else(|_| win::run(Path::new("winget.exe"), args, &[]));
    match call() {
        // Another program may be using winget too. An installation is never repeated by itself.
        Ok((INTERNAL, _)) if args[0] != "install" => {
            std::thread::sleep(Duration::from_secs(1));
            call()
        }
        r => r,
    }
}

fn winget_path() -> Res<PathBuf> {
    Ok(win::env_dir("LOCALAPPDATA")?.join(r"Microsoft\WindowsApps\winget.exe"))
}

/// Only in checks: the helper is used by an administrator too and gets no additional rights without administrator rights.
fn plain_helper() -> bool {
    std::env::var_os("HLRN_PLAIN_HELPER").is_some()
}

/// Lines of a winget table that hold one of `ids`: the id and the words after it.
/// The headers are translated and the columns move, the ids do not.
fn rows<'a>(text: &'a str, ids: &[String]) -> Vec<(String, Vec<&'a str>)> {
    let mut v = vec![];
    for line in text.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        // Not the first word: that one is the name.
        if let Some(n) = words.iter().skip(1).position(|w| ids.contains(&w.to_lowercase())) {
            v.push((words[n + 1].to_lowercase(), words[n + 2..].to_vec()));
        }
    }
    v
}

fn listed(text: &str, ids: &[String]) -> HashMap<String, (String, Option<String>)> {
    let mut found = HashMap::new();
    for (id, mut rest) in rows(text, ids) {
        if rest.last().is_some_and(|w| w.eq_ignore_ascii_case("winget")) {
            rest.pop();
        }
        rest.retain(|w| !matches!(*w, "<" | ">"));
        let now = rest.first().map(|s| s.to_string()).unwrap_or_default();
        found.insert(id, (now, if rest.len() == 2 { Some(rest[1].to_string()) } else { None }));
    }
    found
}

/// The answers of `winget search`.
fn found(text: &str) -> Vec<Found> {
    let row = |r: Vec<String>| Some(Found { name: r[0].clone(), id: r[1].clone(), version: r.get(2)?.clone() });
    table(text, 3).into_iter().filter_map(row).filter(|f| !f.name.is_empty() && is_id(&f.id)).collect()
}

fn is_id(id: &str) -> bool {
    crate::catalog::parse(id) == Ok(Source::Winget(id.into()))
}

/// What `winget list` shows, without parts of Windows, shared libraries and games of Steam.
fn here(text: &str) -> Vec<Here> {
    const PARTS: [&str; 9] = ["microsoft.appinstaller", "microsoft.dotnet", "microsoft.edge", "microsoft.ui.xaml", "microsoft.vclibs", "microsoft.vcredist", "microsoft.windowsappruntime", "microsoft.onedrive", "python.launcher"];
    let mut v: Vec<Here> = vec![];
    for r in table(text, 4) {
        let (name, id, source) = (&r[0], &r[1], r.last().unwrap());
        let low = id.to_lowercase();
        if name.is_empty() || r[2].is_empty() || PARTS.iter().any(|p| low.starts_with(p)) || low.starts_with(r"msix\") || low.contains(r"\steam app ") || low.ends_with(".sdb") || low.ends_with(".driver") {
            continue;
        }
        let version = r[2].trim_start_matches(['<', '>', ' ']).to_string();
        let latest = (r.len() > 4 && !r[3].is_empty()).then(|| r[3].clone());
        let h = Here { name: name.clone(), version, latest, id: (source == "winget" && is_id(id)).then(|| id.clone()) };
        if v.iter().all(|x| x.name != h.name && (h.id.is_none() || x.id != h.id)) {
            v.push(h);
        }
    }
    v.sort_by_cached_key(|h| h.name.to_lowercase());
    v
}

/// What is on this computer and not in the list of programs yet.
pub fn others(s: &State) -> Vec<Here> {
    let known: BTreeSet<String> = s.items.iter().filter_map(|i| if let Source::Winget(id) = &i.source { Some(id.to_lowercase()) } else { None }).collect();
    let listed = |h: &Here| {
        let as_app = [Installed { name: h.name.clone(), version: String::new(), exe: None }];
        h.id.as_ref().is_some_and(|id| known.contains(&id.to_lowercase())) || h.name == "hlrn_center" || s.items.iter().any(|i| registered(&as_app, i.reg).is_some() || i.group == Group::Own && i.name == h.name)
    };
    s.facts.here.iter().filter(|h| !listed(h)).cloned().collect()
}

/// Rows of a winget table, cut by the places where the words of its header begin.
fn table(text: &str, least: usize) -> Vec<Vec<String>> {
    let lines: Vec<Vec<char>> = text.lines().map(|l| widen(l.rsplit('\r').find(|p| !p.trim().is_empty()).unwrap_or(""))).collect();
    let Some(n) = lines.iter().position(|l| l.len() > 10 && l.iter().all(|c| *c == '-')) else { return vec![] };
    let Some(head) = n.checked_sub(1).map(|n| &lines[n]) else { return vec![] };
    let starts: Vec<usize> = (0..head.len()).filter(|i| head[*i] != ' ' && (*i == 0 || head[i - 1] == ' ')).chain([usize::MAX]).collect();
    if starts.len() < least + 1 {
        return vec![];
    }
    let cell = |l: &[char], i: usize| -> String { l[starts[i].min(l.len())..starts[i + 1].min(l.len())].iter().filter(|c| **c != '\0').collect::<String>().trim().to_string() };
    lines[n + 1..]
        .iter()
        .map(|l| (0..starts.len() - 1).map(|i| cell(l, i)).collect())
        .collect()
}

/// Chinese and Japanese letters take two places in a console table.
fn widen(l: &str) -> Vec<char> {
    let wide = |c: char| matches!(c as u32, 0x1100..=0x115F | 0x2E80..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE30..=0xFE6F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x1F300..=0x1FAFF | 0x20000..=0x3FFFD);
    l.chars().flat_map(|c| if wide(c) { vec![c, '\0'] } else { vec![c] }).collect()
}

/// The meaning of winget's exit codes, see `winget error <code>`.
fn winget_result(code: u32) -> Res<String> {
    let bad = |s: &str| Err(s.to_string());
    match code {
        0 => Ok("Готово".into()),
        0x8A15_002B | 0x8A15_0061 | 0x8A15_010D | 0x8A15_010E => Ok("Уже стоит последняя версия".into()),
        0x8A15_0109 | 0x8A15_010B => Ok("Готово, но нужна перезагрузка".into()),
        0x8A15_010A => bad("Сначала перезагрузи компьютер"),
        0x8A15_010C | 0x8007_04C7 => bad("Установка отменена"),
        0x8A15_0101 | 0x8A15_0103 => bad("Программа открыта. Закрой её и повтори"),
        0x8A15_0102 => bad("Windows сейчас ставит что-то другое. Повтори позже"),
        0x8A15_0105 => bad("Не хватает места на диске"),
        0x8A15_0011 => bad("Файл на сайте новее, чем знает winget. Повтори через день или скачай с сайта"),
        0x8A15_0014 => bad("winget не нашёл такой программы"),
        0x8A15_0010 => bad("Нет версии для этого компьютера"),
        0x8A15_0056 => bad("Эту программу нельзя ставить с правами администратора. Повторить с обычными правами не вышло"),
        c => Err(format!("winget ответил ошибкой 0x{c:08X}")),
    }
}

/// On a fresh Windows winget may be not registered yet or too old to work.
fn fix_winget(shared: &Shared) -> Res<()> {
    let works = || winget(&["--version"]).is_ok_and(|(c, _)| c == 0);
    let _ = win::powershell("Add-AppxPackage -RegisterByFamilyName -MainPackage Microsoft.DesktopAppInstaller_8wekyb3d8bbwe", &[]);
    if works() {
        return Ok(());
    }
    let r = release("microsoft/winget-cli")?;
    let dir = Temp::new()?;
    let get = |name: &str| -> Res<PathBuf> {
        let a = r.asset(name)?;
        let to = dir.0.join(name);
        fetch(&a.url, &to, &a.check(), &mut |_, _| !shared.stop.load(Relaxed))?;
        Ok(to)
    };
    let (main, more) = (get("Microsoft.DesktopAppInstaller_8wekyb3d8bbwe.msixbundle")?, get("DesktopAppInstaller_Dependencies.zip")?);
    let parts = dir.0.join("parts");
    unpack(&more, &parts)?;
    let script = "$d = Get-ChildItem -LiteralPath (Join-Path $env:HLRN_PARTS 'x64') -File | ForEach-Object FullName; try { Add-AppxPackage -Path $env:HLRN_MAIN -DependencyPath $d -ErrorAction Stop } catch { $_.Exception.Message; exit 1 }";
    let (code, out) = win::powershell(script, &[("HLRN_MAIN", &main), ("HLRN_PARTS", &parts)])?;
    if works() { Ok(()) } else { Err(format!("Не удалось поставить winget (код {code}). {}", out.trim())) }
}

// ---- GitHub and files

#[derive(Clone, Serialize, Deserialize)]
struct Asset {
    name: String,
    url: String,
    sha256: Option<String>,
}

impl Asset {
    fn check(&self) -> Check {
        self.sha256.clone().map_or(Check::None, Check::Sha256)
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Release {
    tag: String,
    notes: String,
    assets: Vec<Asset>,
    /// Files of all recent releases: checksum to tag. Tells the version of a file that does not say it.
    #[serde(default)]
    known: HashMap<String, String>,
}

impl Release {
    fn asset(&self, name: &str) -> Res<&Asset> {
        self.assets.iter().find(|a| a.name == name).ok_or(format!("В релизе {} нет файла {name}", self.tag))
    }
}

/// The newest stable release, or the newest beta when there are only betas.
fn pick_release(json: &str) -> Res<Release> {
    let all: Vec<serde_json::Value> = serde_json::from_str(json).map_err(|_| "Непонятный ответ GitHub")?;
    let is = |r: &serde_json::Value, k: &str| r[k].as_bool() == Some(true);
    let ready = || all.iter().filter(|r| !is(r, "draft"));
    let r = ready().find(|r| !is(r, "prerelease")).or(ready().next()).ok_or("Релизов пока нет")?;
    let text = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_string();
    let assets = r["assets"].as_array().into_iter().flatten();
    let sum = |a: &serde_json::Value| a["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).map(str::to_lowercase);
    // Backwards: the same file in two releases gets the newer tag.
    let known = all.iter().rev().flat_map(|r| r["assets"].as_array().into_iter().flatten().filter_map(|a| Some((sum(a)?, text(&r["tag_name"]))))).collect();
    Ok(Release {
        known,
        tag: text(&r["tag_name"]),
        notes: plain(&text(&r["body"])),
        assets: assets.map(|a| Asset { name: text(&a["name"]), url: text(&a["browser_download_url"]), sha256: a["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).map(str::to_string) }).collect(),
    })
}

/// Release notes without most of their markup.
fn plain(md: &str) -> String {
    let mut out: Vec<String> = vec![];
    for l in md.lines() {
        let l = l.trim_end().trim_start_matches('#').replace("**", "").replace('`', "");
        let blank = l.trim().is_empty();
        if l.trim_start().starts_with(['<', '!']) || blank && out.last().is_none_or(|p| p.is_empty()) {
            continue;
        }
        out.push(if blank { String::new() } else { l.trim_start_matches(' ').to_string() });
    }
    let text = out.join("\n").trim().to_string();
    if text.chars().count() > 1200 { text.chars().take(1200).chain("...".chars()).collect() } else { text }
}

/// GitHub answers 60 questions an hour without a sign-in, so its answers are kept.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Cache(HashMap<String, (u64, Release)>);
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(|| Mutex::new(store::data_dir().map(|d| store::load(&d, "github.json")).unwrap_or_default()));

fn release(repo: &str) -> Res<Release> {
    const FRESH: u64 = 10 * 60;
    const OLD: u64 = 3 * 24 * 3600;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let kept = |age: u64| CACHE.lock().unwrap_or_else(|e| e.into_inner()).0.get(repo).filter(|(at, _)| now.abs_diff(*at) < age).map(|(_, r)| r.clone());
    // An older version of this program has kept its answers without checksums.
    if let Some(r) = kept(FRESH).filter(|r| !r.known.is_empty() || r.assets.iter().all(|a| a.sha256.is_none())) {
        return Ok(r);
    }
    match win::text(&format!("https://api.github.com/repos/{repo}/releases?per_page=30")) {
        Ok(json) => {
            let r = pick_release(&json)?;
            let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            c.0.insert(repo.into(), (now, r.clone()));
            if let Some(d) = store::data_dir() {
                let _ = store::save(&d, "github.json", &*c);
            }
            Ok(r)
        }
        Err(e) if e.starts_with("404") => Err("Репозиторий закрыт или удалён".into()),
        Err(e) => kept(OLD).ok_or(e),
    }
}

/// The version of a file by its checksum, out of the answers GitHub has already given.
fn known_tag(repo: &str, sha256: &str) -> Option<String> {
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).0.get(repo)?.1.known.get(sha256).cloned()
}

/// The file of a release that suits 64-bit Windows best.
fn for_windows(assets: &[Asset]) -> Option<&Asset> {
    let score = |a: &Asset| -> i32 {
        let n = a.name.to_lowercase();
        let has = |l: &[&str]| l.iter().any(|w| n.contains(w));
        let kind = match n.rsplit('.').next() {
            Some("exe") => 4,
            Some("msi") => 3,
            Some("zip") => 2,
            Some("7z") => 1,
            _ => return 0,
        };
        if has(&["arm", "aarch", "linux", "mac", "darwin", "osx", "android", "symbols", "pdb", "source"]) {
            return 0;
        }
        let bits = if has(&["x64", "x86_64", "amd64", "win64"]) { 20 } else if has(&["x86", "win32", "i686", "32bit"]) { -1 } else { 10 };
        kind + bits
    };
    assets.iter().filter(|a| score(a) > 0).max_by_key(|a| score(a))
}

enum Check {
    None,
    Sha256(String),
    Sha512(String),
}

/// Downloads into `to` through a `.part` file and compares the checksum.
fn fetch(url: &str, to: &Path, check: &Check, step: &mut dyn FnMut(u64, Option<u64>) -> bool) -> Res<win::Loaded> {
    let mut part = to.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let result = (|| {
        std::fs::create_dir_all(to.parent().unwrap()).map_err(err)?;
        let mut f = std::fs::File::create(&part).map_err(|e| format!("Не записать файл: {e}"))?;
        let got = win::download(url, &mut f, step)?;
        let good = match check {
            Check::None => true,
            Check::Sha256(s) => s.eq_ignore_ascii_case(&got.sha256),
            Check::Sha512(s) => *s == got.sha512,
        };
        if !good {
            return Err("Файл повреждён или подменён: контрольная сумма не сошлась".to_string());
        }
        drop(f);
        std::fs::rename(&part, to).map_err(err)?;
        Ok(got)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

/// A new empty folder, deleted in the end.
struct Temp(PathBuf);

impl Temp {
    fn new() -> Res<Self> {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        // Other programs of the user must not be able to swap a file that is about to run as administrator.
        let root = if win::is_admin() { win::env_dir("SystemRoot")?.join("Temp") } else { std::env::temp_dir() };
        let d = root.join(format!("hlrn_center-{}-{}", std::process::id(), N.fetch_add(1, Relaxed)));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).map_err(err)?;
        Ok(Self(d))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn is_archive(name: &str) -> bool {
    let n = name.to_lowercase();
    [".zip", ".7z", ".rar", ".tar", ".tgz", ".tar.gz", ".tar.xz", ".tar.bz2"].iter().any(|e| n.ends_with(e))
}

/// Unpacks into `to`, which must not exist yet. The tar of Windows reads zip, 7z and rar and keeps every file
/// inside the folder, but it loses letters foreign to the system language. So it only sees a plain name
/// in its current folder, and a zip with such letters inside goes to .NET.
fn unpack(file: &Path, to: &Path) -> Res<()> {
    const PLAIN: &str = "hlrn_center.archive";
    std::fs::create_dir(to).map_err(err)?;
    let here = to.join(PLAIN);
    std::fs::rename(file, &here).map_err(err)?;
    let o = std::process::Command::new(win::system("tar.exe")).args(["-xf", PLAIN]).current_dir(to).creation_flags(win::NO_WINDOW).stdin(std::process::Stdio::null()).output();
    std::fs::rename(&here, file).map_err(err)?;
    if o.map_err(err)?.status.success() {
        return Ok(());
    }
    let mut head = [0u8; 8];
    let _ = std::fs::File::open(file).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut head));
    if head.starts_with(b"PK\x03\x04") {
        if head[6] & 1 == 1 {
            return Err("Архив с паролем, распакуй его сам".into());
        }
        std::fs::remove_dir_all(to).and_then(|_| std::fs::create_dir(to)).map_err(err)?;
        // Old archives keep names in the DOS encoding of the system.
        let script = "Add-Type -AssemblyName System.IO.Compression.FileSystem; try { [IO.Compression.ZipFile]::ExtractToDirectory($env:HLRN_ZIP, $env:HLRN_TO, [Text.Encoding]::GetEncoding([Globalization.CultureInfo]::InstalledUICulture.TextInfo.OEMCodePage)) } catch { exit 1 }";
        if win::powershell(script, &[("HLRN_ZIP", file), ("HLRN_TO", to)])?.0 == 0 {
            return Ok(());
        }
    }
    Err("Архив не распаковался: он повреждён, с паролем или с именами файлов на чужом языке".into())
}

/// `dir\name`, or `dir\name (2)` when that is taken: nothing of the user's is ever overwritten.
fn vacant(dir: &Path, name: &str) -> PathBuf {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && e.len() <= 5 && !e.contains(' ') => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    let first = dir.join(name);
    if !first.exists() { first } else { (2..).map(|n| dir.join(format!("{stem} ({n}){ext}"))).find(|p| !p.exists()).unwrap() }
}

/// Puts a downloaded exe in its place. A running copy is moved aside and lives until it is closed.
fn place(new: &Path, target: &Path) -> Res<bool> {
    let mut running = false;
    if target.exists() && std::fs::remove_file(target).is_err() {
        running = true;
        let aside = vacant(target.parent().unwrap(), &format!("{}.old", target.file_name().unwrap().to_string_lossy()));
        std::fs::rename(target, aside).map_err(|e| format!("Не заменить старую версию, закрой её и повтори: {e}"))?;
    }
    std::fs::rename(new, target).map_err(err)?;
    Ok(running)
}

/// Removes copies of `exe` moved aside by `place`.
fn sweep(dir: &Path, exe: &str) {
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let n = f.file_name().to_string_lossy().to_lowercase();
        if n.starts_with(exe) && n.ends_with(".old") {
            let _ = std::fs::remove_file(f.path());
        }
    }
}

struct Yml {
    version: String,
    file: String,
    sha512: String,
}

fn yml(text: &str) -> Res<Yml> {
    let get = |k: &str| text.lines().find_map(|l| l.strip_prefix(k)).map(|v| v.trim().trim_matches(['\'', '"']).to_string()).filter(|v| !v.is_empty()).ok_or("Непонятный ответ сайта".to_string());
    let y = Yml { version: get("version:")?, file: get("path:")?, sha512: get("sha512:")? };
    if y.file.contains(['/', '\\', ':']) { Err("Непонятный ответ сайта".into()) } else { Ok(y) }
}

/// The latest version and what is said about it.
fn latest(i: &Item) -> Res<Option<(String, String)>> {
    Ok(match &i.source {
        Source::App { repo, exe, .. } => {
            let r = release(repo)?;
            r.asset(exe)?;
            Some((r.tag, r.notes))
        }
        Source::Repo(repo) => Some(release(repo)?).map(|r| (r.tag, r.notes)),
        Source::Yml { base, .. } => Some(yml(&win::text(&format!("{base}latest.yml"))?)?.version).map(|v| (v, String::new())),
        _ => None,
    })
}

type Tell<'a> = dyn FnMut(Job) -> bool + 'a;

fn loading(tell: &mut Tell, done: u64, total: Option<u64>) -> bool {
    tell(Job::Loading(total.filter(|t| *t > 0).map(|t| done as f32 / t as f32)))
}

/// Gets an official installer and makes sure of its author.
fn official(url: &str, to: &Path, check: &Check, signer: &str, tell: &mut Tell) -> Res<()> {
    fetch(url, to, check, &mut |d, t| loading(tell, d, t))?;
    match win::signer(to) {
        Some(s) if s.to_lowercase().contains(&signer.to_lowercase()) => Ok(()),
        Some(s) => Err(format!("Файл подписан не тем автором, не запускаю: {s}")),
        None => Err("У файла нет верной подписи, не запускаю".into()),
    }
}

/// Where files go.
#[derive(Default)]
struct Spot {
    /// For files from own links.
    folder: PathBuf,
    /// For portable programs.
    home: PathBuf,
    /// The portable copy that is here already, and whether this program has put it there.
    copy: Option<(PathBuf, bool)>,
}

fn install(i: &Item, spot: &Spot, tell: &mut Tell) -> Res<(String, Option<Record>)> {
    let done = |s: &str| Ok((s.to_string(), None));
    match &i.source {
        Source::Winget(id) => {
            tell(Job::Installing);
            let args = ["install", "--id", id, "--exact", "--source", "winget", "--silent", "--accept-package-agreements", "--accept-source-agreements", "--disable-interactivity"];
            let (mut code, _) = winget(&args).map_err(|_| "winget не запускается".to_string())?;
            // Some installers, Spotify for one, refuse to work for an administrator.
            if code == 0x8A15_0056 && win::is_admin() {
                code = win::run_limited(&winget_path()?, &args).unwrap_or(code);
            }
            winget_result(code).map(|s| (s, None))
        }
        Source::App { repo, exe, dir, setup } => {
            let r = release(repo)?;
            let a = r.asset(exe)?;
            // A copy is updated where it lies, so that there is never a second one.
            let (target, found) = match &spot.copy {
                Some((path, mine)) if !setup => (path.clone(), !mine),
                _ if *setup => (default_home().join(dir).join(exe), false),
                _ => (spot.home.join(dir).join(exe), false),
            };
            let mut step = |d, t| loading(tell, d, t);
            if *setup {
                let temp = Temp::new()?;
                let file = temp.0.join(exe);
                fetch(&a.url, &file, &a.check(), &mut step)?;
                tell(Job::Installing);
                let (code, out) = win::run(&file, &["--install"], &[])?;
                let record = Record { version: r.tag, path: target, ..Default::default() };
                return if code == 0 { Ok(("Готово".into(), Some(record))) } else { Err(out.trim().trim_start_matches("error: ").to_string()) };
            }
            let new = target.with_extension("new");
            let sha256 = fetch(&a.url, &new, &a.check(), &mut step)?.sha256;
            tell(Job::Installing);
            let running = place(&new, &target)?;
            if !found {
                win::make_shortcut(&shortcut(&i.name)?, &target)?;
            }
            let record = Some(Record { version: r.tag, path: target, sha256, found });
            Ok((if running { "Готово. Перезапусти программу, чтобы открылась новая версия".into() } else { "Готово".into() }, record))
        }
        Source::Yml { base, args, signer } => {
            let y = yml(&win::text(&format!("{base}latest.yml"))?)?;
            let temp = Temp::new()?;
            let file = temp.0.join(win::file_name(&y.file));
            official(&format!("{base}{}", y.file), &file, &Check::Sha512(y.sha512), signer, tell)?;
            run_official(i, &file, args, tell)?;
            done("Готово")
        }
        Source::Setup { url, args, signer } => {
            let temp = Temp::new()?;
            let file = temp.0.join("setup.exe");
            official(url, &file, &Check::None, signer, tell)?;
            run_official(i, &file, args, tell)?;
            done("Готово")
        }
        Source::Repo(repo) => {
            let r = release(repo)?;
            let a = for_windows(&r.assets).ok_or("В последнем релизе нет файла для Windows")?;
            keep(i, &a.url, &a.check(), &r.tag, &spot.folder, tell)
        }
        Source::File(url) => keep(i, url, &Check::None, "", &spot.folder, tell),
    }
}

fn run_official(i: &Item, file: &Path, args: &str, tell: &mut Tell) -> Res<()> {
    tell(Job::Installing);
    let code = win::run_setup(file, args)?;
    // Some installers hand the work over to another process and close at once.
    for _ in 0..20 {
        if registered(&win::installed(), i.reg).is_some() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    Err(format!("Установщик закрылся (код {code}), а программа не появилась"))
}

/// A file from the user's own link: archives are unpacked, signed installers are started, the rest is just saved.
fn keep(i: &Item, url: &str, check: &Check, version: &str, folder: &Path, tell: &mut Tell) -> Res<(String, Option<Record>)> {
    std::fs::create_dir_all(folder).map_err(|e| format!("Не создать папку для загрузок: {e}"))?;
    // Next to its final place, so that moving it there is instant.
    let first = vacant(folder, &format!("{}.download", win::file_name(&i.name)));
    let got = fetch(url, &first, check, &mut |d, t| loading(tell, d, t))?;
    tell(Job::Installing);
    let name = got.name.map_or_else(|| win::url_name(url), |n| win::file_name(&n));
    let record = |path: PathBuf| Some(Record { version: version.into(), path, ..Default::default() });
    let file = vacant(folder, &name);
    std::fs::rename(&first, &file).map_err(err)?;
    if is_archive(&name) {
        let to = vacant(folder, &win::file_name(&i.name));
        if let Err(e) = unpack(&file, &to) {
            // Only what this very call has created.
            let _ = std::fs::remove_dir_all(&to);
            return Err(format!("{e}. Сам файл сохранён: {}", file.display()));
        }
        let _ = std::fs::remove_file(&file);
        return Ok((format!("Распаковано в {}", to.display()), record(to)));
    }
    let program = file.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("msi"));
    if !program {
        return Ok((format!("Сохранено: {}", file.display()), record(file)));
    }
    if win::signer(&file).is_none() {
        return Ok((format!("Сохранено, но не запущено: у файла нет подписи. {}", file.display()), record(file)));
    }
    win::run_setup(&file, "")?;
    Ok(("Готово, установщик закончил работу".into(), record(file)))
}

/// For checks: downloads without installing.
pub fn get_only(key: &str, dir: &Path) -> Res<String> {
    let i = builtin().into_iter().find(|i| i.key == key).ok_or("нет такой программы")?;
    let mut tell = |_: Job| true;
    match &i.source {
        Source::App { repo, exe, .. } => {
            let r = release(repo)?;
            let a = r.asset(exe)?;
            let l = fetch(&a.url, &dir.join(exe), &a.check(), &mut |_, _| true)?;
            Ok(format!("{} {} digest checked: {}", r.tag, l.sha256, a.sha256.is_some()))
        }
        Source::Yml { base, signer, .. } => {
            let y = yml(&win::text(&format!("{base}latest.yml"))?)?;
            let f = dir.join(win::file_name(&y.file));
            let r = official(&format!("{base}{}", y.file), &f, &Check::Sha512(y.sha512), signer, &mut tell);
            Ok(format!("{} {r:?}, signer {:?}", y.version, win::signer(&f)))
        }
        Source::Setup { url, signer, .. } => official(url, &dir.join("setup.exe"), &Check::None, signer, &mut tell).map(|_| "ok".into()),
        _ => Err("только для прямых загрузок".into()),
    }
}

// ---- background work

#[derive(Clone)]
pub struct Engine {
    pub shared: Arc<Shared>,
    pub dir: Option<PathBuf>,
    /// Asks the window to draw itself again.
    pub wake: Arc<dyn Fn() + Send + Sync>,
}

impl Engine {
    fn publish(&self, f: impl FnOnce(&mut State)) {
        {
            let mut s = self.shared.state();
            f(&mut s);
            s.judge();
        }
        (self.wake)();
    }

    /// Looks for installed programs and new versions, in the background.
    pub fn check(&self) {
        if std::mem::replace(&mut self.shared.state().checking, true) {
            return;
        }
        let me = self.clone();
        std::thread::spawn(move || {
            me.check_now();
            me.publish(|s| s.checking = false);
        });
    }

    /// Finds what is installed, without winget and sites.
    pub fn look(&self) {
        let records: Records = self.dir.as_deref().map(|d| store::load(d, "installed.json")).unwrap_or_default();
        let apps = win::installed();
        self.publish(|s| (s.facts.apps, s.facts.records) = (apps, records.clone()));
        let (items, home) = {
            let s = self.shared.state();
            (s.items.clone(), s.facts.home())
        };
        let copies = look::copies(&items, &records, &home);
        self.publish(|s| s.facts.copies = copies);
    }

    pub fn check_now(&self) {
        self.look();
        let items = self.shared.state().items.clone();
        std::thread::scope(|t| {
            t.spawn(|| self.ask_winget(&items));
            t.spawn(|| {
                let mut trouble: BTreeMap<String, Vec<String>> = BTreeMap::new();
                for i in &items {
                    match latest(i) {
                        Ok(Some((v, notes))) => self.publish(|s| {
                            s.facts.latest.insert(i.key.clone(), v);
                            s.facts.notes.insert(i.key.clone(), notes);
                            if let Source::App { repo, .. } = i.source
                                && let Some(c) = s.facts.copies.get_mut(&i.key)
                                && let Some(tag) = known_tag(repo, &c.sha256)
                            {
                                c.version = tag;
                            }
                        }),
                        Ok(None) => {}
                        Err(e) => trouble.entry(e).or_default().push(i.name.clone()),
                    }
                }
                let text: Vec<String> = trouble.into_iter().map(|(e, who)| format!("{}: {e}", who.join(", "))).collect();
                let new = release(ME).ok().map(|r| r.tag).filter(|t| newer(t, env!("CARGO_PKG_VERSION"), true));
                self.publish(|s| (s.trouble, s.me) = ((!text.is_empty()).then(|| text.join("\n")), new));
            });
        });
    }

    fn ask_winget(&self, items: &[Item]) {
        let ids: Vec<(String, String)> = items.iter().filter_map(|i| if let Source::Winget(id) = &i.source { Some((id.clone(), i.key.clone())) } else { None }).collect();
        let all: Vec<String> = ids.iter().map(|i| i.0.to_lowercase()).collect();
        let Ok((_, text)) = winget(&["list", "--accept-source-agreements", "--disable-interactivity"]) else {
            self.publish(|s| s.winget = Winget::Missing);
            return;
        };
        let (found, here) = (listed(&text, &all), here(&text));
        self.publish(|s| (s.winget, s.facts.winget, s.facts.here) = (Winget::Ready, found, here));
        // Installed in another way, so winget does not compare the versions itself.
        let lost: Vec<_> = {
            let s = self.shared.state();
            ids.into_iter().filter(|(id, key)| !s.facts.winget.contains_key(&id.to_lowercase()) && s.status.get(key).is_some_and(|x| x.installed.is_some())).collect()
        };
        for (id, key) in lost {
            // `--exact` minds the case of the id.
            if let Ok((_, text)) = winget(&["search", "--id", &id, "--exact", "--source", "winget", "--accept-source-agreements", "--disable-interactivity"])
                && let Some((_, rest)) = rows(&text, &[id.to_lowercase()]).into_iter().next()
                && let Some(v) = rest.first()
            {
                self.publish(|s| _ = s.facts.latest.insert(key, v.to_string()));
            }
        }
    }

    pub fn repair_winget(&self) {
        self.shared.stop.store(false, Relaxed);
        self.publish(|s| s.winget = Winget::Fixing);
        let me = self.clone();
        std::thread::spawn(move || match fix_winget(&me.shared) {
            Ok(()) => {
                me.publish(|s| s.winget = Winget::Unknown);
                me.check();
            }
            Err(e) => me.publish(|s| (s.winget, s.trouble) = (Winget::Missing, Some(e))),
        });
    }

    /// Installs one after another: Windows does not run two installers at once.
    pub fn work(&self, keys: Vec<String>, folder: PathBuf) {
        if self.shared.state().working || keys.is_empty() {
            return;
        }
        let list = self.queue(&keys);
        let me = self.clone();
        std::thread::spawn(move || {
            me.work_now(list, &folder);
            me.publish(|s| s.working = false);
            me.check();
        });
    }

    pub fn queue(&self, keys: &[String]) -> Vec<Item> {
        self.shared.stop.store(false, Relaxed);
        let mut s = self.shared.state();
        s.working = true;
        s.jobs = keys.iter().map(|k| (k.clone(), Job::Waiting)).collect();
        s.items.iter().filter(|i| keys.contains(&i.key)).cloned().collect()
    }

    pub fn work_now(&self, list: Vec<Item>, folder: &Path) {
        // First what needs rights: the question comes while the user is still here.
        let (admin, rest): (Vec<Item>, Vec<Item>) = list.into_iter().partition(|i| i.admin && (!win::is_admin() || plain_helper()));
        if !admin.is_empty() {
            self.with_rights(&admin.iter().map(|i| i.key.clone()).collect::<Vec<_>>(), None);
        }
        for i in rest {
            if self.shared.stop.load(Relaxed) {
                self.publish(|s| _ = s.jobs.remove(&i.key));
                continue;
            }
            let mut tell = steps(|j| {
                self.shared.state().jobs.insert(i.key.clone(), j);
                (self.wake)();
                !self.shared.stop.load(Relaxed)
            });
            let spot = {
                let s = self.shared.state();
                let copy = s.status.get(&i.key).and_then(|x| Some((x.exe.clone()?, x.mine)));
                Spot { folder: folder.into(), home: s.facts.home(), copy }
            };
            // A crash inside must not leave the window waiting forever.
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| install(&i, &spot, &mut tell))).unwrap_or(Err("Внутренняя ошибка программы".into()));
            self.finish(&i, r);
        }
    }

    /// Does the part that needs administrator rights in a helper. Returns what it says about restored settings.
    fn with_rights(&self, keys: &[String], restore: Option<&Path>) -> Vec<(String, Job)> {
        let args = format!("{} {}", restore.map_or("-".into(), |p| format!("\"{}\"", p.display())), keys.join(" "));
        let end = |why: &str| self.publish(|s| s.jobs.iter_mut().filter(|(k, j)| keys.contains(k) && j.busy()).for_each(|(_, j)| *j = Job::Failed(why.into())));
        let mut helper = match win::Helper::start(&args, !plain_helper()) {
            Ok(h) => h,
            Err(e) => {
                end(&e);
                return restore.map(|_| (String::new(), Job::Failed(e))).into_iter().collect();
            }
        };
        let mut restored = vec![];
        loop {
            match helper.next() {
                Said::Line(l) => {
                    let Ok((key, job)) = serde_json::from_str::<(String, Job)>(&l) else { continue };
                    if keys.contains(&key) {
                        self.publish(|s| _ = s.jobs.insert(key, job));
                    } else {
                        restored.push((key, job));
                    }
                }
                Said::Nothing if self.shared.stop.load(Relaxed) => {
                    self.publish(|s| s.jobs.retain(|k, j| !keys.contains(k) || *j != Job::Waiting));
                    helper.hang_up();
                    self.publish(|s| s.jobs.retain(|k, j| !keys.contains(k) || !j.busy()));
                    return restored;
                }
                Said::Nothing => std::thread::sleep(Duration::from_millis(100)),
                Said::End => break,
            }
        }
        end("Установка прервалась");
        restored
    }

    /// Looks for programs in winget, in the background.
    pub fn search(&self, what: &str) {
        let what = what.trim().trim_start_matches('-').to_string();
        if what.is_empty() || std::mem::replace(&mut self.shared.state().search, Search::Busy) == Search::Busy {
            return;
        }
        let me = self.clone();
        std::thread::spawn(move || {
            let r = winget(&["search", "--query", &what, "--source", "winget", "--count", "30", "--accept-source-agreements", "--disable-interactivity"]);
            me.publish(|s| {
                s.search = match r {
                    Err(_) => Search::Failed("winget не запускается".into()),
                    Ok((0 | 0x8A15_0014, t)) => Search::Ready(found(&t)),
                    Ok((c, _)) => Search::Failed(winget_result(c).err().unwrap_or("winget не ответил".into())),
                }
            });
        });
    }

    /// Gets a list of programs by a link. Settings are taken only from the user's own file.
    pub fn fetch_set(&self, url: String) {
        let me = self.clone();
        std::thread::spawn(move || {
            let r = win::text(&set_url(&url)).and_then(|t| store::parse_set(t.as_bytes())).map(|s| Set { settings: vec![], home: None, ..s });
            me.publish(|s| s.incoming = Some(r));
        });
    }

    pub fn set_pending(&self, list: Vec<Kept>) {
        if let Some(d) = &self.dir {
            let _ = store::save(d, "restore.json", &list);
        }
        self.publish(|s| s.pending = list);
    }

    /// Puts saved settings back, in the background. Programs that are not installed yet wait for their turn.
    pub fn restore(&self) {
        let Some(dir) = self.dir.clone() else { return };
        {
            let mut s = self.shared.state();
            if s.working {
                return;
            }
            s.working = true;
            (s.trouble, s.news) = (None, None);
        }
        let me = self.clone();
        std::thread::spawn(move || {
            let r = me.restore_now(&dir);
            me.publish(|s| {
                s.working = false;
                match r {
                    Ok(t) => s.news = Some(t),
                    Err(t) => s.trouble = Some(t),
                }
            });
        });
    }

    pub fn restore_now(&self, dir: &Path) -> Res<String> {
        self.shared.stop.store(false, Relaxed);
        let (now, later): (Vec<Kept>, Vec<Kept>) = {
            let s = self.shared.state();
            s.pending.iter().cloned().partition(|k| s.status.get(&k.key).is_some_and(|x| x.installed.is_some()))
        };
        let names = |l: &[Kept]| l.iter().filter_map(|k| carry::place(&k.key)).map(|p| p.name).collect::<Vec<_>>().join(", ");
        if now.is_empty() {
            return Err(format!("Сначала установи: {}", names(&later)));
        }
        let open = carry::running(&now);
        if !open.is_empty() && !plain_helper() {
            return Err(format!("Закрой и повтори: {}. Смотри и в трее", open.join(", ")));
        }
        let old = dir.join("backup").join(win::stamp());
        for k in &now {
            carry::backup(k, &old)?;
        }
        let (admin, plain): (Vec<Kept>, Vec<Kept>) = now.into_iter().partition(|k| carry::place(&k.key).is_some_and(|p| p.admin) && (!win::is_admin() || plain_helper()));
        let mut bad: Vec<(Kept, String)> = plain.iter().filter_map(|k| carry::restore(k).err().map(|e| (k.clone(), e))).collect();
        let mut good: Vec<Kept> = plain.into_iter().filter(|k| bad.iter().all(|b| b.0.key != k.key)).collect();
        if !admin.is_empty() {
            let file = dir.join("restore-admin.json");
            store::save(dir, "restore-admin.json", &admin)?;
            let said = self.with_rights(&[], Some(&file));
            let _ = std::fs::remove_file(file);
            for k in admin {
                match said.iter().find(|(key, _)| *key == k.key || key.is_empty()) {
                    Some((_, Job::Done(_))) => good.push(k),
                    Some((_, Job::Failed(e))) => bad.push((k, e.clone())),
                    _ => bad.push((k, "не получилось".into())),
                }
            }
        }
        let left: Vec<Kept> = later.iter().cloned().chain(bad.iter().map(|b| b.0.clone())).collect();
        self.set_pending(left);
        let mut text = if good.is_empty() { String::new() } else { format!("Настройки вернулись: {}. Прежние лежат в {}. ", names(&good), old.display()) };
        for (k, e) in &bad {
            text += &format!("{}: {e}. ", names(std::slice::from_ref(k)));
        }
        if !later.is_empty() {
            text += &format!("Ждут установки: {}.", names(&later));
        }
        if bad.is_empty() { Ok(text) } else { Err(text) }
    }

    fn finish(&self, i: &Item, r: Res<(String, Option<Record>)>) {
        self.publish(|s| {
            let job = match r {
                Ok((text, record)) => {
                    if let Some(r) = record {
                        if matches!(i.source, Source::App { setup: false, .. }) {
                            let link = shortcut(&i.name).is_ok_and(|l| l.exists());
                            s.facts.copies.insert(i.key.clone(), Copy { path: r.path.clone(), version: r.version.clone(), sha256: r.sha256.clone(), link });
                        }
                        s.facts.records.insert(i.key.clone(), r);
                    }
                    Some(Job::Done(text))
                }
                Err(e) if e == STOPPED => None,
                Err(e) => Some(Job::Failed(e)),
            };
            match job {
                Some(j) => _ = s.jobs.insert(i.key.clone(), j),
                None => _ = s.jobs.remove(&i.key),
            }
            self.save_records(&s.facts.records);
        });
    }

    fn save_records(&self, r: &Records) {
        if let Some(d) = &self.dir {
            let _ = store::save(d, "installed.json", r);
        }
    }

    /// Removes a single-exe program this one has installed. Its own settings stay.
    pub fn remove(&self, i: &Item) -> Res<()> {
        let Source::App { exe, dir, setup, .. } = &i.source else { return Ok(()) };
        if *setup {
            win::open_with(default_home().join(dir).join(exe), "--uninstall");
            return Ok(());
        }
        let Some(file) = self.shared.state().status.get(&i.key).filter(|x| x.mine).and_then(|x| x.exe.clone()) else { return Ok(()) };
        std::fs::remove_file(&file).map_err(|_| "Не удалить: программа открыта. Закрой её и повтори".to_string())?;
        let _ = std::fs::remove_file(shortcut(&i.name)?);
        sweep(file.parent().unwrap(), exe);
        // `remove_dir` only removes empty folders, so nothing foreign can be lost.
        let _ = std::fs::remove_dir(file.parent().unwrap());
        self.publish(|s| {
            s.facts.records.remove(&i.key);
            s.facts.copies.remove(&i.key);
            s.jobs.remove(&i.key);
            self.save_records(&s.facts.records);
        });
        Ok(())
    }

    /// Adds a portable program to the Start menu.
    pub fn link(&self, i: &Item) -> Res<()> {
        let Some(exe) = self.shared.state().status.get(&i.key).and_then(|x| x.exe.clone()) else { return Ok(()) };
        win::make_shortcut(&shortcut(&i.name)?, &exe)?;
        self.publish(|s| s.facts.copies.get_mut(&i.key).into_iter().for_each(|c| c.link = true));
        Ok(())
    }

    /// Replaces this program with its latest release and starts it.
    pub fn update_me(&self, then: impl FnOnce() + Send + 'static) {
        let me = self.clone();
        std::thread::spawn(move || {
            match update_now() {
                Ok((_, exe)) => {
                    win::open(exe);
                    then();
                }
                Err(e) => me.publish(|s| s.trouble = Some(format!("Не обновиться: {e}"))),
            }
        });
    }
}

/// Puts the latest release in the place of this very file. Returns its version and path.
pub fn update_now() -> Res<(String, PathBuf)> {
    let r = release(ME)?;
    let a = r.asset("hlrn_center.exe")?;
    let exe = std::env::current_exe().map_err(err)?;
    let new = exe.with_extension("new");
    fetch(&a.url, &new, &a.check(), &mut |_, _| true)?;
    place(&new, &exe)?;
    Ok((r.tag, exe))
}

/// Passes a step on only when it is worth drawing: a file has thousands of them.
fn steps(mut f: impl FnMut(Job) -> bool) -> impl FnMut(Job) -> bool {
    let mut last = (-1, true);
    move |j: Job| {
        let step = if let Job::Loading(p) = &j { p.map_or(0, |p| (p * 100.0) as i32) } else { 1000 };
        if step != last.0 {
            last = (step, f(j));
        }
        last.1
    }
}

/// A link to a page with a file on GitHub becomes a link to the file.
pub fn set_url(url: &str) -> String {
    let url = url.trim();
    if let Some((repo, file)) = url.strip_prefix("https://github.com/").and_then(|p| p.split_once("/blob/")) {
        return format!("https://raw.githubusercontent.com/{repo}/{file}");
    }
    if url.starts_with("https://gist.github.com/") && !url.contains("/raw") {
        return format!("{}/raw", url.trim_end_matches('/'));
    }
    url.into()
}

/// The life of the helper with administrator rights. It installs only programs of the built-in list that
/// need these rights, and writes only settings of known programs, whatever it is told.
pub fn helper(pipe: &str, restore: &str, keys: &[&str]) -> Res<()> {
    let mut out = win::call_back(pipe)?;
    let mut say = |key: &str, j: Job| serde_json::to_string(&(key, j)).is_ok_and(|l| out.write_all(format!("{l}\n").as_bytes()).is_ok());
    for i in builtin().iter().filter(|i| i.admin && keys.contains(&i.key.as_str())) {
        let r = install(i, &Spot::default(), &mut steps(|j| say(&i.key, j)));
        // Nobody listens any more: the user has pressed "stop" or closed the window.
        if !say(&i.key, r.map_or_else(Job::Failed, |r| Job::Done(r.0))) {
            return Ok(());
        }
    }
    if restore != "-" {
        let list: Vec<Kept> = std::fs::read(restore).ok().and_then(|b| serde_json::from_slice(&b).ok()).ok_or("нет файла")?;
        for k in list.iter().filter(|k| carry::place(&k.key).is_some_and(|p| p.admin)) {
            say(&k.key, carry::restore(k).map_or_else(Job::Failed, |_| Job::Done(String::new())));
        }
    }
    Ok(())
}

/// Copies this program to a permanent place and adds it to the Start menu.
pub fn settle(home: &Path) -> Res<()> {
    let target = home.join(r"HLRN\center").join("hlrn_center.exe");
    let now = std::env::current_exe().map_err(err)?;
    if !now.to_string_lossy().eq_ignore_ascii_case(&target.to_string_lossy()) {
        std::fs::create_dir_all(target.parent().unwrap()).map_err(err)?;
        let new = target.with_extension("new");
        std::fs::copy(&now, &new).map_err(err)?;
        place(&new, &target)?;
    }
    win::make_shortcut(&shortcut("hlrn_center")?, &target)
}

/// Folders where old copies may be left.
pub fn sweep_all(home: &Path, records: &Records) {
    for i in builtin() {
        if let Source::App { dir, exe, .. } = i.source {
            sweep(&home.join(dir), exe);
            sweep(&default_home().join(dir), exe);
            if let Some(d) = records.get(&i.key).and_then(|r| r.path.parent()) {
                sweep(d, exe);
            }
        }
    }
    sweep(&home.join(r"HLRN\center"), "hlrn_center.exe");
    if let Some(d) = std::env::current_exe().ok().as_deref().and_then(Path::parent) {
        sweep(d, "hlrn_center.exe");
    }
}

pub fn in_group(items: &[Item], g: Option<Group>) -> impl Iterator<Item = &Item> {
    items.iter().filter(move |i| g.is_none_or(|g| i.group == g))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hlrn-center-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn winget_tables() {
        let ids = ["7zip.7zip".to_string(), "yandex.music".into(), "google.picasa".into(), "valve.steam".into()];
        let t = "Имя   ИД   Версия  Доступно  Источник\n-----\n7-Zip 26.04 (x64)  7zip.7zip  26.04  26.06  winget\nЯндекс Музыка 5.1  Yandex.Music 5.130.1 5.133.2 winget\nPicasa 3  Google.Picasa  > 3.9.136.200  winget\nSteam Valve.Steam 2.10 winget\nX ARP\\Machine\\X64\\Y 1.0\n";
        let m = listed(t, &ids);
        assert_eq!(m["7zip.7zip"], ("26.04".into(), Some("26.06".into())));
        assert_eq!(m["yandex.music"].1.as_deref(), Some("5.133.2"));
        assert_eq!((m["google.picasa"].clone(), m["valve.steam"].clone()), (("3.9.136.200".into(), None), ("2.10".into(), None)));
        assert_eq!(rows("Имя ИД Версия\nmpv.net mpv.net 7.1.2.0", &["mpv.net".into()])[0].1, ["7.1.2.0"]);
    }

    #[test]
    fn releases() {
        let asset = r#"{"name":"a.exe","browser_download_url":"https://x/a.exe","digest":"sha256:AB"}"#;
        let r = pick_release(&format!(r#"[{{"tag_name":"v3","draft":true,"assets":[]}},{{"tag_name":"v2-beta","draft":false,"prerelease":true,"assets":[]}},{{"tag_name":"v1","draft":false,"prerelease":false,"assets":[{asset}]}}]"#)).unwrap();
        assert_eq!((r.tag.as_str(), r.asset("a.exe").unwrap().sha256.as_deref()), ("v1", Some("AB")));
        assert_eq!(pick_release(r#"[{"tag_name":"v2-beta","prerelease":true,"assets":[]}]"#).unwrap().tag, "v2-beta");
        let two = format!(r#"[{{"tag_name":"v2","assets":[]}},{{"tag_name":"v1","assets":[{asset}]}}]"#);
        assert_eq!(pick_release(&two).unwrap().known["ab"], "v1");
        assert!(pick_release("[]").is_err() && pick_release(r#"{"message":"x"}"#).is_err());
        let list = |n: &[&str]| n.iter().map(|n| Asset { name: n.to_string(), url: String::new(), sha256: None }).collect::<Vec<_>>();
        let best = |n: &[&str]| for_windows(&list(n)).map(|a| a.name.clone());
        assert_eq!(best(&["a-linux-x64.zip", "a-arm64.exe", "a-win32.zip", "a-x64.zip", "a.sha256"]).as_deref(), Some("a-x64.zip"));
        assert_eq!(best(&["a.exe", "a.zip"]).as_deref(), Some("a.exe"));
        assert_eq!(best(&["a.dmg", "a-macos.zip"]), None);
    }

    #[test]
    fn search_tables() {
        let t = "\r   - \rName          Id           Version  Match\n---------------------------------\nЯндекс Музыка Yandex.Music 5.133.2\n微信 A        Tencent.X    4.0      Tag: a b\nLong One 2    Bad…         1.0\n<extra lines>\n";
        let f = found(t);
        assert_eq!(f.iter().map(|f| (f.name.as_str(), f.id.as_str(), f.version.as_str())).collect::<Vec<_>>(), [("Яндекс Музыка", "Yandex.Music", "5.133.2"), ("微信 A", "Tencent.X", "4.0")]);
        assert!(found("No package found matching input criteria.").is_empty() && found("").is_empty());
    }

    #[test]
    fn computer_is_listed() {
        let t = "Name            Id                              Version  Available Source\n--------------------------------------------------------------------------\n7-Zip 26.04     7zip.7zip                       26.04    26.06     winget\nGit             Git.Git                         2.56     2.57      winget\nBrotato         ARP\\Machine\\X64\\Steam App 194   Unknown\nINCY            ARP\\Machine\\X64\\{b5e3}_is1      3.9.0\nVC Runtime      Microsoft.VCLibs.14             14.0               winget\nPicasa 3        Google.Picasa                   > 3.9              winget\nqBittorrent     ARP\\Machine\\X86\\qBittorrent     4.6.6\nAims            MSIX\\aimgr_0.20                  0.20\n2 upgrades available.\n";
        let h = here(t);
        assert_eq!(h.iter().map(|h| h.name.as_str()).collect::<Vec<_>>(), ["7-Zip 26.04", "Git", "INCY", "Picasa 3", "qBittorrent"]);
        assert_eq!((h[1].latest.as_deref(), h[1].id.as_deref(), h[2].id.as_deref(), h[3].version.as_str()), (Some("2.57"), Some("Git.Git"), None, "3.9"));
        let mut s = State { facts: Facts { here: h, ..Default::default() }, ..Default::default() };
        s.set_own(vec![]);
        assert_eq!(others(&s).iter().map(|h| h.name.as_str()).collect::<Vec<_>>(), ["Git", "INCY", "Picasa 3"]);
        s.set_own(vec![Own { name: "Git".into(), link: "Git.Git".into() }, Own { name: "INCY".into(), link: "https://a.b/c.exe".into() }]);
        assert_eq!(others(&s).len(), 1);
        // Nothing to update: winget leaves the column out.
        let t = "Имя   ИД        Версия  Источник\n--------------------------------\nGit   Git.Git   2.56    winget\n";
        assert_eq!(here(t), [Here { name: "Git".into(), version: "2.56".into(), latest: None, id: Some("Git.Git".into()) }]);
    }

    #[test]
    fn portable_verdicts() {
        let all = builtin();
        let i = all.iter().find(|i| i.key == "hlrn_disk").unwrap();
        let mut f = Facts { home: r"D:\P".into(), ..Default::default() };
        f.latest.insert(i.key.clone(), "v0.2.0".into());
        let copy = |path: &str, version: &str| Copy { path: path.into(), version: version.into(), ..Default::default() };
        f.copies.insert(i.key.clone(), copy(r"E:\x\hlrn_disk.exe", ""));
        let s = judge(i, &f);
        // Its version is not known: it may be newer, so it is not touched without a request.
        assert!(s.found && !s.mine && !s.update && s.no_link && s.installed.as_deref() == Some(""));
        f.copies.insert(i.key.clone(), copy(r"D:\P\HLRN\disk\hlrn_disk.exe", "v0.1.0"));
        let s = judge(i, &f);
        assert!(s.mine && !s.found && s.update);
        f.copies.insert(i.key.clone(), copy(r"E:\x\hlrn_disk.exe", "v0.2.0"));
        f.records.insert(i.key.clone(), Record { path: r"E:\x\hlrn_disk.exe".into(), found: true, ..Default::default() });
        let s = judge(i, &f);
        assert!(!s.mine && !s.update);
    }

    #[test]
    fn small_things() {
        assert_eq!(set_url(" https://github.com/a/b/blob/main/s.json "), "https://raw.githubusercontent.com/a/b/main/s.json");
        assert_eq!(set_url("https://gist.github.com/a/1f/"), "https://gist.github.com/a/1f/raw");
        assert_eq!(plain("## Новое\r\n\r\n\r\n- **а** `b`\n<img>\n"), "Новое\n\n- а b");
        let mut n = 0;
        let mut f = steps(|_| { n += 1; true });
        for i in 0..1000 {
            f(Job::Loading(Some(i as f32 / 1000.0)));
        }
        drop(f);
        assert_eq!(n, 100);
    }

    #[test]
    fn yml_is_read() {
        let y = yml("version: 1.75.3\nfiles:\n  - url: X.exe\n    sha512: no\npath: C-1.75.3.exe\nsha512: bJ==\nreleaseDate: 'x'\n").unwrap();
        assert_eq!((y.version.as_str(), y.file.as_str(), y.sha512.as_str()), ("1.75.3", "C-1.75.3.exe", "bJ=="));
        assert!(yml("version: 1\npath: ../x.exe\nsha512: a").is_err() && yml("<html>").is_err());
    }

    #[test]
    fn verdicts() {
        let app = |name: &str, v: &str| Installed { name: name.into(), version: v.into(), exe: None };
        let mut f = Facts { apps: vec![app("Steam App 1", "1"), app("qBittorrent", "4.6.6"), app("NZXT CAM Beta 4.76.9-b", "4.76.9-b")], ..Default::default() };
        f.latest = [("qBittorrent.qBittorrent", "5.3.2"), ("NZXT.CAM", "4.76.9")].map(|(a, b)| (a.to_string(), b.to_string())).into();
        f.winget.insert("7zip.7zip".into(), ("26.04".into(), Some("26.06".into())));
        let all = builtin();
        let s = |k: &str| judge(all.iter().find(|i| i.key == k).unwrap(), &f);
        assert!(s("Valve.Steam").installed.is_none() && s("qBittorrent.qBittorrent").update && s("7zip.7zip").update);
        assert!(s("NZXT.CAM").installed.is_some() && !s("NZXT.CAM").update);
        f.held.insert("7zip.7zip".into());
        let held = judge(all.iter().find(|i| i.key == "7zip.7zip").unwrap(), &f);
        assert!(held.held && !held.update && held.latest.is_some());
    }

    #[test]
    fn nothing_is_overwritten() {
        let d = dir("vacant");
        std::fs::write(d.join("a.zip"), "").unwrap();
        std::fs::write(d.join("a (2).zip"), "").unwrap();
        std::fs::create_dir(d.join("Мой набор")).unwrap();
        assert_eq!((vacant(&d, "a.zip"), vacant(&d, "Мой набор"), vacant(&d, "b")), (d.join("a (3).zip"), d.join("Мой набор (2)"), d.join("b")));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn running_exe_is_moved_aside() {
        let d = dir("place");
        let (new, target) = (d.join("hlrn_x.new"), d.join("hlrn_x.exe"));
        std::fs::copy(win::system("ping.exe"), &target).unwrap();
        std::fs::write(&new, "new").unwrap();
        let mut p = std::process::Command::new(&target).args(["-n", "30", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        assert!(place(&new, &target).unwrap());
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        p.kill().unwrap();
        p.wait().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        sweep(&d, "hlrn_x.exe");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
        std::fs::write(&new, "newer").unwrap();
        assert!(!place(&new, &target).unwrap());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn archives() {
        // Some of these letters are foreign to any system language.
        let d = dir("zip папка 日本");
        std::fs::write(d.join("внутри 日本.txt"), "x").unwrap();
        let zip = d.join("архив.zip");
        let (code, out) = win::powershell("Compress-Archive -Path (Join-Path $env:HLRN_DIR '*.txt') -DestinationPath $env:HLRN_ZIP", &[("HLRN_DIR", &d), ("HLRN_ZIP", &zip)]).unwrap();
        assert!(code == 0 && zip.exists(), "{out}");
        unpack(&zip, &d.join("вышло")).unwrap();
        let names: Vec<_> = std::fs::read_dir(d.join("вышло")).unwrap().map(|f| f.unwrap().file_name()).collect();
        assert_eq!(names, ["внутри 日本.txt"]);
        let bad = d.join("bad.zip");
        std::fs::write(&bad, "junk").unwrap();
        assert!(unpack(&bad, &d.join("bad")).is_err() && bad.exists());
        // An existing folder is never touched.
        assert!(unpack(&zip, &d.join("вышло")).is_err() && zip.exists());
        assert!(is_archive("A.7Z") && is_archive("x.tar.gz") && !is_archive("x.exe"));
        std::fs::remove_dir_all(d).unwrap();
    }
}
