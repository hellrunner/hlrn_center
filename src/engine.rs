//! Finds out what is installed, what is newer, and installs it.
use crate::catalog::{Group, Item, Own, Source, builtin, newer};
use crate::store::{self, Record, Records};
use crate::win::{self, Installed, Res, STOPPED, err};
use std::collections::{BTreeMap, HashMap};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};

pub const ME: &str = "hellrunner/hlrn_center";

#[derive(Clone, Debug, PartialEq)]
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
    pub update: bool,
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

fn programs(dir: &str) -> PathBuf {
    win::env_dir("LOCALAPPDATA").unwrap_or_default().join("Programs").join(dir)
}

fn shortcut(name: &str) -> Res<PathBuf> {
    Ok(win::env_dir("APPDATA")?.join(r"Microsoft\Windows\Start Menu\Programs").join(format!("{name}.lnk")))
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
    if let Some(r) = f.records.get(&i.key).filter(|r| r.path.exists()) {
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
        Source::App { exe, dir, .. } if s.installed.is_none() => {
            let file = programs(dir).join(exe);
            if file.exists() {
                (s.installed, s.exe) = (Some(win::file_version(&file).unwrap_or_default()), Some(file));
            }
        }
        _ => {}
    }
    let strict = matches!(i.source, Source::App { .. } | Source::Repo(_));
    s.update = s.installed.as_deref().zip(s.latest.as_deref()).is_some_and(|(old, new)| newer(new, old, strict));
    s
}

// ---- winget

fn winget(args: &[&str]) -> Res<(u32, String)> {
    let near = win::env_dir("LOCALAPPDATA")?.join(r"Microsoft\WindowsApps\winget.exe");
    win::run(&near, args, &[]).or_else(|_| win::run(Path::new("winget.exe"), args, &[]))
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
        0x8A15_0056 => bad("Эту программу нельзя ставить с правами администратора. Запусти hlrn_center обычным способом"),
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

struct Release {
    tag: String,
    assets: Vec<Asset>,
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
    Ok(Release {
        tag: text(&r["tag_name"]),
        assets: assets.map(|a| Asset { name: text(&a["name"]), url: text(&a["browser_download_url"]), sha256: a["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).map(str::to_string) }).collect(),
    })
}

fn release(repo: &str) -> Res<Release> {
    let json = win::text(&format!("https://api.github.com/repos/{repo}/releases?per_page=10"));
    pick_release(&json.map_err(|e| if e.starts_with("404") { "Репозиторий закрыт или удалён".into() } else { e })?)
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
        let d = std::env::temp_dir().join(format!("hlrn_center-{}-{}", std::process::id(), N.fetch_add(1, Relaxed)));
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

fn latest(i: &Item) -> Res<Option<String>> {
    Ok(match &i.source {
        Source::App { repo, exe, .. } => {
            let r = release(repo)?;
            r.asset(exe)?;
            Some(r.tag)
        }
        Source::Repo(repo) => Some(release(repo)?.tag),
        Source::Yml { base, .. } => Some(yml(&win::text(&format!("{base}latest.yml"))?)?.version),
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

fn install(i: &Item, folder: &Path, tell: &mut Tell) -> Res<(String, Option<Record>)> {
    let done = |s: &str| Ok((s.to_string(), None));
    match &i.source {
        Source::Winget(id) => {
            tell(Job::Installing);
            let (code, _) = winget(&["install", "--id", id, "--exact", "--source", "winget", "--silent", "--accept-package-agreements", "--accept-source-agreements", "--disable-interactivity"])
                .map_err(|_| "winget не запускается".to_string())?;
            winget_result(code).map(|s| (s, None))
        }
        Source::App { repo, exe, dir, setup } => {
            let r = release(repo)?;
            let a = r.asset(exe)?;
            let target = programs(dir).join(exe);
            let record = Some(Record { version: r.tag.clone(), path: target.clone() });
            let mut step = |d, t| loading(tell, d, t);
            if *setup {
                let temp = Temp::new()?;
                let file = temp.0.join(exe);
                fetch(&a.url, &file, &a.check(), &mut step)?;
                tell(Job::Installing);
                let (code, out) = win::run(&file, &["--install"], &[])?;
                return if code == 0 { Ok(("Готово".into(), record)) } else { Err(out.trim().trim_start_matches("error: ").to_string()) };
            }
            let new = target.with_extension("new");
            fetch(&a.url, &new, &a.check(), &mut step)?;
            tell(Job::Installing);
            let running = place(&new, &target)?;
            win::make_shortcut(&shortcut(&i.name)?, &target)?;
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
            keep(i, &a.url, &a.check(), &r.tag, folder, tell)
        }
        Source::File(url) => keep(i, url, &Check::None, "", folder, tell),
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
    let record = |path: PathBuf| Some(Record { version: version.into(), path });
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

    pub fn check_now(&self) {
        let records: Records = self.dir.as_deref().map(|d| store::load(d, "installed.json")).unwrap_or_default();
        let apps = win::installed();
        self.publish(|s| (s.facts.apps, s.facts.records) = (apps, records));
        let items = self.shared.state().items.clone();
        std::thread::scope(|t| {
            t.spawn(|| self.ask_winget(&items));
            t.spawn(|| {
                let mut trouble: BTreeMap<String, Vec<String>> = BTreeMap::new();
                for i in &items {
                    match latest(i) {
                        Ok(Some(v)) => self.publish(|s| _ = s.facts.latest.insert(i.key.clone(), v)),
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
        let found = listed(&text, &all);
        self.publish(|s| (s.winget, s.facts.winget) = (Winget::Ready, found));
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
        let list: Vec<Item> = {
            let mut s = self.shared.state();
            if s.working || keys.is_empty() {
                return;
            }
            s.working = true;
            s.jobs = keys.iter().map(|k| (k.clone(), Job::Waiting)).collect();
            s.items.iter().filter(|i| keys.contains(&i.key)).cloned().collect()
        };
        self.shared.stop.store(false, Relaxed);
        let me = self.clone();
        std::thread::spawn(move || {
            for i in list {
                if me.shared.stop.load(Relaxed) {
                    me.publish(|s| _ = s.jobs.remove(&i.key));
                    continue;
                }
                let mut last = -1;
                let mut tell = |j: Job| {
                    // The window does not need more than a hundred steps.
                    let step = if let Job::Loading(p) = &j { p.map_or(0, |p| (p * 100.0) as i32) } else { 1000 };
                    if step != last {
                        last = step;
                        me.shared.state().jobs.insert(i.key.clone(), j);
                        (me.wake)();
                    }
                    !me.shared.stop.load(Relaxed)
                };
                // A crash inside must not leave the window waiting forever.
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| install(&i, &folder, &mut tell))).unwrap_or(Err("Внутренняя ошибка программы".into()));
                me.finish(&i, r);
            }
            me.publish(|s| s.working = false);
            me.check();
        });
    }

    /// The same without a window. The answers come in the order of the list.
    pub fn install_now(&self, keys: &[&str], folder: &Path) -> Vec<(String, Res<String>)> {
        let (items, records) = (self.shared.state().items.clone(), self.dir.as_deref().map(|d| store::load(d, "installed.json")).unwrap_or_default());
        self.shared.state().facts.records = records;
        let unknown = keys.iter().filter(|k| items.iter().all(|i| i.key != **k)).map(|k| (k.to_string(), Err("нет такой программы".to_string())));
        let mut all: Vec<_> = unknown.collect();
        for i in items.iter().filter(|i| keys.contains(&i.key.as_str())) {
            let r = install(i, folder, &mut |_| true);
            all.push((i.key.clone(), r.as_ref().map(|r| r.0.clone()).map_err(Clone::clone)));
            self.finish(i, r);
        }
        all
    }

    fn finish(&self, i: &Item, r: Res<(String, Option<Record>)>) {
        self.publish(|s| {
            let job = match r {
                Ok((text, record)) => {
                    if let Some(r) = record {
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
        let file = programs(dir).join(exe);
        if *setup {
            win::open_with(&file, "--uninstall");
            return Ok(());
        }
        std::fs::remove_file(&file).map_err(|_| "Не удалить: программа открыта. Закрой её и повтори".to_string())?;
        let _ = std::fs::remove_file(shortcut(&i.name)?);
        sweep(file.parent().unwrap(), exe);
        // `remove_dir` only removes empty folders, so nothing foreign can be lost.
        let _ = std::fs::remove_dir(file.parent().unwrap());
        self.publish(|s| {
            s.facts.records.remove(&i.key);
            s.jobs.remove(&i.key);
            self.save_records(&s.facts.records);
        });
        Ok(())
    }

    /// Replaces this program with its latest release and starts it.
    pub fn update_me(&self, then: impl FnOnce() + Send + 'static) {
        let me = self.clone();
        std::thread::spawn(move || {
            let r = (|| -> Res<()> {
                let r = release(ME)?;
                let a = r.asset("hlrn_center.exe")?;
                let exe = std::env::current_exe().map_err(err)?;
                let new = exe.with_extension("new");
                fetch(&a.url, &new, &a.check(), &mut |_, _| true)?;
                place(&new, &exe)?;
                win::open(&exe);
                Ok(())
            })();
            match r {
                Ok(()) => then(),
                Err(e) => me.publish(|s| s.trouble = Some(format!("Не обновиться: {e}"))),
            }
        });
    }
}

/// Copies this program to a permanent place and adds it to the Start menu.
pub fn settle() -> Res<()> {
    let target = programs(r"HLRN\center").join("hlrn_center.exe");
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
pub fn sweep_all() {
    for i in builtin() {
        if let Source::App { dir, exe, .. } = i.source {
            sweep(&programs(dir), exe);
        }
    }
    sweep(&programs(r"HLRN\center"), "hlrn_center.exe");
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
        assert!(pick_release("[]").is_err() && pick_release(r#"{"message":"x"}"#).is_err());
        let list = |n: &[&str]| n.iter().map(|n| Asset { name: n.to_string(), url: String::new(), sha256: None }).collect::<Vec<_>>();
        let best = |n: &[&str]| for_windows(&list(n)).map(|a| a.name.clone());
        assert_eq!(best(&["a-linux-x64.zip", "a-arm64.exe", "a-win32.zip", "a-x64.zip", "a.sha256"]).as_deref(), Some("a-x64.zip"));
        assert_eq!(best(&["a.exe", "a.zip"]).as_deref(), Some("a.exe"));
        assert_eq!(best(&["a.dmg", "a-macos.zip"]), None);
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
