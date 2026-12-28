//! Thin wrappers over Windows: downloads, starting programs, shortcuts, dialogs.
use sha2::{Digest, Sha256, Sha512};
use std::ffi::c_void;
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::Security::AppLocker::*;
use windows::Win32::Security::SAFER_LEVEL_HANDLE;
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, GetFileVersionInfoSizeW, GetFileVersionInfoW, PIPE_ACCESS_INBOUND, ReadFile, VS_FIXEDFILEINFO, VerQueryValueW};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, IPersistFile, STGM_READ};
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::System::Pipes::*;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{CreateProcessAsUserW, GetExitCodeProcess, INFINITE, OpenProcess, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW, STARTUPINFOW, WaitForSingleObject};
use windows::Win32::UI::Controls::Dialogs::*;
use windows::Win32::UI::Shell::{FOLDERID_Desktop, IShellLinkW, KF_FLAG_DEFAULT, SHGetKnownFolderPath, IsUserAnAdmin, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW, ShellExecuteW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW, SW_SHOWNORMAL};
use windows::core::{HSTRING, Interface, PCWSTR, PWSTR, w};
use winreg::RegKey;
use winreg::enums::*;

pub type Res<T> = Result<T, String>;
pub const NO_WINDOW: u32 = 0x0800_0000;

pub fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub fn env_dir(name: &str) -> Res<PathBuf> {
    std::env::var_os(name).map(PathBuf::from).ok_or(format!("Не найдена папка {name}"))
}

// ---- downloads

struct Net(*mut c_void);

impl Net {
    fn new(h: *mut c_void) -> Res<Self> {
        if h.is_null() { Err(net_error(&windows::core::Error::from_thread())) } else { Ok(Self(h)) }
    }
}

impl Drop for Net {
    fn drop(&mut self) {
        unsafe { _ = WinHttpCloseHandle(self.0) };
    }
}

fn net_error(e: &windows::core::Error) -> String {
    match e.code().0 as u32 & 0xFFFF {
        12002 => "Сервер долго не отвечает".into(),
        12007 => "Сайт не найден. Проверь интернет".into(),
        12029 | 12030 | 12152 => "Нет связи с сайтом. Проверь интернет или VPN".into(),
        12175 | 12045 | 12037 | 12038 => "Защищённое соединение не установилось. Проверь дату и время в Windows".into(),
        n => format!("Ошибка сети {n}"),
    }
}

/// Scheme, host, port and the rest of an address, with letters outside ASCII escaped.
fn split(url: &str) -> Res<(bool, String, u16, String)> {
    let (scheme, rest) = url.split_once("://").ok_or("Не похоже на ссылку")?;
    let tls = match scheme.to_ascii_lowercase().as_str() {
        "https" => true,
        "http" => false,
        _ => return Err("Такие ссылки не поддерживаются".into()),
    };
    let rest = rest.split('#').next().unwrap_or("");
    let at = rest.find(['/', '?']).unwrap_or(rest.len());
    let (host, path) = rest.split_at(at);
    let (host, port) = match host.split_once(':') {
        Some((h, p)) => (h, p.parse().map_err(|_| "Не похоже на ссылку")?),
        None => (host, if tls { 443 } else { 80 }),
    };
    if host.is_empty() || !host.is_ascii() {
        return Err("Не похоже на ссылку".into());
    }
    let mut out = String::from(if path.starts_with('/') { "" } else { "/" });
    for b in path.bytes() {
        if b.is_ascii_graphic() { out.push(b as char) } else { out.push_str(&format!("%{b:02X}")) }
    }
    Ok((tls, host.into(), port, out))
}

#[derive(Default, Debug)]
pub struct Loaded {
    /// The name the server gives to the file.
    pub name: Option<String>,
    pub sha256: String,
    pub sha512: String,
}

/// Downloads into `out`. `step` gets done and total bytes and returns false to stop.
/// Goes through the system proxy; redirects from https to http are refused by Windows.
pub fn download(url: &str, out: &mut dyn Write, step: &mut dyn FnMut(u64, Option<u64>) -> bool) -> Res<Loaded> {
    let (tls, host, port, path) = split(url)?;
    unsafe {
        let session = Net::new(WinHttpOpen(w!("hlrn_center"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0))?;
        WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 30_000).map_err(|e| net_error(&e))?;
        let host = Net::new(WinHttpConnect(session.0, &HSTRING::from(host), port, 0))?;
        let flags = if tls { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let r = Net::new(WinHttpOpenRequest(host.0, w!("GET"), &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), flags))?;
        WinHttpSendRequest(r.0, None, None, 0, 0, 0).map_err(|e| net_error(&e))?;
        WinHttpReceiveResponse(r.0, std::ptr::null_mut()).map_err(|e| net_error(&e))?;
        let header = |what: u32| -> Option<String> {
            let mut b = [0u16; 2048];
            let mut n = size_of_val(&b) as u32;
            WinHttpQueryHeaders(r.0, what, PCWSTR::null(), Some(b.as_mut_ptr().cast()), &mut n, std::ptr::null_mut()).ok()?;
            Some(String::from_utf16_lossy(&b[..(n / 2) as usize]))
        };
        match header(WINHTTP_QUERY_STATUS_CODE).as_deref() {
            Some("200") => {}
            Some("404") => return Err("404: по ссылке ничего нет".into()),
            Some("403" | "429") => return Err("Сайт отказал. Возможно, слишком много запросов, попробуй позже".into()),
            s => return Err(format!("Сайт ответил ошибкой {}", s.unwrap_or("?"))),
        }
        let total: Option<u64> = header(WINHTTP_QUERY_CONTENT_LENGTH).and_then(|s| s.parse().ok());
        let page = header(WINHTTP_QUERY_CONTENT_TYPE).is_some_and(|t| t.starts_with("text/html"));
        let name = header(WINHTTP_QUERY_CONTENT_DISPOSITION).and_then(|h| disposition(&h));
        if page && name.is_none() {
            return Err("По ссылке открывается страница, а не файл. Нужна прямая ссылка на скачивание".into());
        }
        let (mut a, mut b, mut done) = (Sha256::new(), Sha512::new(), 0u64);
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            if !step(done, total) {
                return Err(STOPPED.into());
            }
            let mut n = 0;
            WinHttpReadData(r.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut n).map_err(|e| net_error(&e))?;
            if n == 0 {
                break;
            }
            let part = &buf[..n as usize];
            out.write_all(part).map_err(|e| format!("Не записать файл: {e}"))?;
            a.update(part);
            b.update(part);
            done += n as u64;
        }
        if total.is_some_and(|t| t != done) {
            return Err("Файл скачался не целиком".into());
        }
        Ok(Loaded { name, sha256: format!("{:x}", a.finalize()), sha512: base64(&b.finalize()) })
    }
}

pub const STOPPED: &str = "Остановлено";

pub fn text(url: &str) -> Res<String> {
    let mut out = vec![];
    download(url, &mut out, &mut |done, _| done < 8 << 20)?;
    String::from_utf8(out).map_err(|_| "Непонятный ответ сайта".into())
}

pub fn unbase64(s: &str) -> Option<Vec<u8>> {
    let mut out = vec![];
    for c in s.as_bytes().chunks(4) {
        let end = c.iter().position(|b| *b == b'=').unwrap_or(c.len());
        if c.len() != 4 || end < 2 {
            return None;
        }
        let mut n = 0u32;
        for b in &c[..end] {
            n = n << 6 | match b {
                b'A'..=b'Z' => b - b'A',
                b'a'..=b'z' => b - b'a' + 26,
                b'0'..=b'9' => b - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => return None,
            } as u32;
        }
        n <<= 6 * (4 - end);
        out.extend(&n.to_be_bytes()[1..end]);
    }
    Some(out)
}

pub fn base64(b: &[u8]) -> String {
    const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            s.push(if i <= c.len() { ABC[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    s
}

fn unescape(s: &str) -> String {
    let (b, mut out, mut i) = (s.as_bytes(), vec![], 0);
    while i < b.len() {
        let code = (b[i] == b'%').then(|| s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
        out.push(code.unwrap_or(b[i]));
        i += if code.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn disposition(h: &str) -> Option<String> {
    let find = |key: &str| h.split(';').map(str::trim).find_map(|p| p.get(..key.len()).filter(|k| k.eq_ignore_ascii_case(key)).map(|_| p[key.len()..].trim_matches('"').to_string()));
    find("filename*=UTF-8''").map(|n| unescape(&n)).or(find("filename=")).filter(|n| !n.is_empty())
}

/// A safe file name out of anything a server or an address may say.
pub fn file_name(s: &str) -> String {
    let last = s.rsplit(['/', '\\']).next().unwrap_or("");
    let clean: String = last.chars().map(|c| if c.is_control() || r#"<>:"|?*"#.contains(c) { '_' } else { c }).take(120).collect();
    let clean = clean.trim_matches([' ', '.']).to_string();
    let stem = clean.split('.').next().unwrap_or("").to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT"));
    if clean.is_empty() { "file".into() } else if device { format!("_{clean}") } else { clean }
}

pub fn url_name(url: &str) -> String {
    file_name(&unescape(url.split(['?', '#']).next().unwrap_or("").splitn(4, '/').nth(3).unwrap_or("")))
}

// ---- programs

/// Runs a console tool without a window. Returns its exit code and output.
pub fn run(exe: &Path, args: &[&str], env: &[(&str, &Path)]) -> Res<(u32, String)> {
    let mut c = Command::new(exe);
    c.args(args).envs(env.iter().copied()).env_remove("PSModulePath").creation_flags(NO_WINDOW).stdin(Stdio::null());
    let o = c.output().map_err(err)?;
    Ok((o.status.code().unwrap_or(-1) as u32, String::from_utf8_lossy(&o.stdout).into_owned()))
}

/// Runs a console tool as an ordinary user even when this program is an administrator, which is always so
/// with UAC switched off. Returns its exit code.
pub fn run_limited(exe: &Path, args: &[&str]) -> Res<u32> {
    // The arguments are our own words and winget ids, there is nothing to escape in them.
    let mut line: Vec<u16> = format!("\"{}\" {}", exe.display(), args.join(" ")).encode_utf16().chain([0]).collect();
    unsafe {
        let mut level = SAFER_LEVEL_HANDLE::default();
        SaferCreateLevel(SAFER_SCOPEID_USER, SAFER_LEVELID_NORMALUSER, SAFER_LEVEL_OPEN, &mut level, None).map_err(err)?;
        let mut token = HANDLE::default();
        let made = SaferComputeTokenFromLevel(level, None, &mut token, SAFER_COMPUTE_TOKEN_FROM_LEVEL_FLAGS(0), None);
        _ = SaferCloseLevel(level);
        made.map_err(err)?;
        let start = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, ..Default::default() };
        let mut p = PROCESS_INFORMATION::default();
        let started = CreateProcessAsUserW(Some(token), PCWSTR::null(), Some(PWSTR(line.as_mut_ptr())), None, None, false, PROCESS_CREATION_FLAGS(NO_WINDOW), None, PCWSTR::null(), &start, &mut p);
        _ = CloseHandle(token);
        started.map_err(err)?;
        WaitForSingleObject(p.hProcess, INFINITE);
        let mut code = 0;
        let got = GetExitCodeProcess(p.hProcess, &mut code);
        _ = CloseHandle(p.hThread);
        _ = CloseHandle(p.hProcess);
        got.map_err(err)?;
        Ok(code)
    }
}

pub fn system(name: &str) -> PathBuf {
    env_dir("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()).join("System32").join(name)
}

pub fn powershell(script: &str, env: &[(&str, &Path)]) -> Res<(u32, String)> {
    let script = format!("[Console]::OutputEncoding=[Text.Encoding]::UTF8; $ProgressPreference='SilentlyContinue'; {script}");
    run(&system(r"WindowsPowerShell\v1.0\powershell.exe"), &["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &script], env)
}

/// Who signed the file; None: no valid signature.
pub fn signer(file: &Path) -> Option<String> {
    let (_, out) = powershell("$s = Get-AuthenticodeSignature -LiteralPath $env:HLRN_FILE; if ($s.Status -eq 'Valid') { $s.SignerCertificate.Subject }", &[("HLRN_FILE", file)]).ok()?;
    Some(out.trim().to_string()).filter(|s| !s.is_empty())
}

pub fn is_admin() -> bool {
    unsafe { IsUserAnAdmin().as_bool() }
}

/// "2026-12-28 13-05-09", fit for a folder name.
pub fn stamp() -> String {
    let t = unsafe { GetLocalTime() };
    format!("{}-{:02}-{:02} {:02}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// A second copy of this program with administrator rights, so that Windows asks only once.
/// It gets its whole task in the command line, which the user agrees to, and only talks back:
/// nothing can be sent to it later.
pub struct Helper {
    pipe: HANDLE,
    process: isize,
    rest: Vec<u8>,
}

pub enum Said {
    Line(String),
    Nothing,
    End,
}

pub const PIPE: &str = r"\\.\pipe\hlrn_center-";

impl Helper {
    /// `admin`: false only in checks.
    pub fn start(args: &str, admin: bool) -> Res<Self> {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = format!("{PIPE}{}-{n}", std::process::id());
        let exe = HSTRING::from(std::env::current_exe().map_err(err)?.as_os_str());
        let args = HSTRING::from(format!("--helper {name} {args}"));
        unsafe {
            let pipe = CreateNamedPipeW(&HSTRING::from(&name), PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS, 1, 0, 65536, 0, None);
            if pipe.is_invalid() {
                return Err(err(windows::core::Error::from_thread()));
            }
            let mut me = Self { pipe, process: 0, rest: vec![] };
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let mut i = SHELLEXECUTEINFOW {
                cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
                lpVerb: if admin { w!("runas") } else { w!("open") },
                lpFile: PCWSTR(exe.as_ptr()),
                lpParameters: PCWSTR(args.as_ptr()),
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            ShellExecuteExW(&mut i).map_err(|e| if e.code().0 as u32 == 0x8007_04C7 { "Ты не дал разрешение".to_string() } else { e.message() })?;
            me.process = i.hProcess.0 as isize;
            // If it dies before it connects, this takes its place: the wait below must end.
            let process = me.process;
            std::thread::spawn(move || {
                WaitForSingleObject(HANDLE(process as *mut c_void), INFINITE);
                let _ = std::fs::OpenOptions::new().write(true).open(name);
            });
            // An error here means that it has connected already.
            let _ = ConnectNamedPipe(me.pipe, None);
            Ok(me)
        }
    }

    pub fn next(&mut self) -> Said {
        loop {
            if let Some(n) = self.rest.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.rest.drain(..=n).collect();
                return Said::Line(String::from_utf8_lossy(&line).trim().into());
            }
            let (mut ready, mut b) = (0, [0u8; 4096]);
            unsafe {
                if PeekNamedPipe(self.pipe, None, 0, None, Some(&mut ready), None).is_err() {
                    return Said::End;
                }
                if ready == 0 {
                    return Said::Nothing;
                }
                let mut n = 0;
                if ReadFile(self.pipe, Some(&mut b), Some(&mut n), None).is_err() || n == 0 {
                    return Said::End;
                }
                self.rest.extend(&b[..n as usize]);
            }
        }
    }

    /// Hangs up. The helper finishes the program it is busy with and stops.
    pub fn hang_up(mut self) {
        unsafe {
            _ = CloseHandle(std::mem::take(&mut self.pipe));
            WaitForSingleObject(HANDLE(self.process as *mut c_void), INFINITE);
        }
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        if !self.pipe.is_invalid() {
            unsafe { _ = CloseHandle(self.pipe) };
        }
        // The process handle stays with the watching thread.
    }
}

/// The helper's end of the pipe. The other side may learn who we are, but not act in our name.
pub fn call_back(pipe: &str) -> Res<std::fs::File> {
    const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;
    if !pipe.starts_with(PIPE) {
        return Err("чужой канал".into());
    }
    std::fs::OpenOptions::new().write(true).security_qos_flags(SECURITY_IDENTIFICATION).open(pipe).map_err(err)
}

/// Starts an installer the way Explorer does, so that Windows may ask for rights, and waits for its end.
pub fn run_setup(file: &Path, args: &str) -> Res<u32> {
    let msi = file.extension().is_some_and(|e| e.eq_ignore_ascii_case("msi"));
    let (exe, args) = if msi { (HSTRING::from(system("msiexec.exe").as_os_str()), HSTRING::from(format!("/i \"{}\" {args}", file.display()))) } else { (HSTRING::from(file.as_os_str()), HSTRING::from(args)) };
    let mut i = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        ShellExecuteExW(&mut i).map_err(|e| if e.code().0 as u32 == 0x8007_04C7 { "Ты отменил установку".to_string() } else { e.message() })?;
        let mut code = 0;
        if !i.hProcess.is_invalid() {
            WaitForSingleObject(i.hProcess, INFINITE);
            _ = GetExitCodeProcess(i.hProcess, &mut code);
            _ = CloseHandle(i.hProcess);
        }
        Ok(code)
    }
}

pub fn open(target: impl AsRef<std::ffi::OsStr>) {
    open_with(target, "");
}

pub fn open_with(target: impl AsRef<std::ffi::OsStr>, args: &str) {
    let target = target.as_ref();
    let dir = Path::new(target).parent().map(|p| HSTRING::from(p.as_os_str())).unwrap_or_default();
    unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(target), &HSTRING::from(args), &dir, SW_SHOWNORMAL) };
}

pub fn show_error(text: &str) {
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("hlrn_center"), MB_ICONERROR) };
}

pub fn make_shortcut(at: &Path, exe: &Path) -> Res<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(err)?;
        link.SetPath(&HSTRING::from(exe.as_os_str())).map_err(err)?;
        if let Some(dir) = exe.parent() {
            link.SetWorkingDirectory(&HSTRING::from(dir.as_os_str())).map_err(err)?;
        }
        link.cast::<IPersistFile>().and_then(|f| f.Save(&HSTRING::from(at.as_os_str()), true)).map_err(err)
    }
}

/// Where the shortcuts of the Start menu, the desktop and the taskbar lead.
pub fn shortcut_targets() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = [("APPDATA", r"Microsoft\Windows\Start Menu"), ("ProgramData", r"Microsoft\Windows\Start Menu"), ("APPDATA", r"Microsoft\Internet Explorer\Quick Launch\User Pinned"), ("PUBLIC", "Desktop")].iter().filter_map(|(v, d)| Some(env_dir(v).ok()?.join(d))).collect();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        // The desktop may live in OneDrive.
        if let Ok(p) = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None) {
            dirs.extend(p.to_string().ok().map(PathBuf::from));
            CoTaskMemFree(Some(p.0.cast()));
        }
    }
    let mut out = vec![];
    while let Some(d) = dirs.pop() {
        for f in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let p = f.path();
            if f.file_type().is_ok_and(|t| t.is_dir()) {
                // Programs lie on the desktop itself, not deep in its folders.
                if p.to_string_lossy().contains("Microsoft") {
                    dirs.push(p);
                }
            } else if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")) {
                out.extend(shortcut_target(&p));
            }
        }
    }
    out
}

fn shortcut_target(at: &Path) -> Option<PathBuf> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistFile>().ok()?.Load(&HSTRING::from(at.as_os_str()), STGM_READ).ok()?;
        let mut b = [0u16; 1024];
        link.GetPath(&mut b, std::ptr::null_mut(), 0).ok()?;
        let n = b.iter().position(|c| *c == 0)?;
        (n > 0).then(|| PathBuf::from(String::from_utf16_lossy(&b[..n])))
    }
}

/// Programs that are running now.
pub fn running() -> Vec<PathBuf> {
    let (mut ids, mut size) = (vec![0u32; 8192], 0);
    unsafe {
        if EnumProcesses(ids.as_mut_ptr(), (ids.len() * 4) as u32, &mut size).is_err() {
            return vec![];
        }
        ids.truncate(size as usize / 4);
        ids.into_iter()
            .filter_map(|id| {
                let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id).ok()?;
                let (mut b, mut n) = ([0u16; 1024], 1024);
                let got = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(b.as_mut_ptr()), &mut n);
                _ = CloseHandle(h);
                got.ok()?;
                Some(PathBuf::from(String::from_utf16_lossy(&b[..n as usize])))
            })
            .collect()
    }
}

/// Command lines that start together with Windows.
pub fn autostart() -> Vec<String> {
    [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
        .into_iter()
        .filter_map(|r| RegKey::predef(r).open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run").ok())
        .flat_map(|k| k.enum_values().flatten().filter_map(|(n, _)| k.get_value::<String, _>(n).ok()).collect::<Vec<_>>())
        .collect()
}

pub fn sha256(file: &Path) -> Option<String> {
    let mut h = Sha256::new();
    std::io::copy(&mut std::fs::File::open(file).ok()?, &mut h).ok()?;
    Some(format!("{:x}", h.finalize()))
}

/// "1.2.3.0" out of the file's properties.
pub fn file_version(file: &Path) -> Option<String> {
    let name = HSTRING::from(file.as_os_str());
    unsafe {
        let n = GetFileVersionInfoSizeW(&name, None);
        let mut b = vec![0u8; n as usize];
        GetFileVersionInfoW(&name, None, n, b.as_mut_ptr().cast()).ok()?;
        let (mut p, mut len) = (std::ptr::null_mut(), 0);
        if !VerQueryValueW(b.as_ptr().cast(), w!("\\"), &mut p, &mut len).as_bool() || (len as usize) < size_of::<VS_FIXEDFILEINFO>() {
            return None;
        }
        let v = p.cast::<VS_FIXEDFILEINFO>().read_unaligned();
        Some(format!("{}.{}.{}.{}", v.dwFileVersionMS >> 16, v.dwFileVersionMS & 0xFFFF, v.dwFileVersionLS >> 16, v.dwFileVersionLS & 0xFFFF))
    }
}

/// One line of "Installed apps".
#[derive(Clone, Debug)]
pub struct Installed {
    pub name: String,
    pub version: String,
    pub exe: Option<PathBuf>,
}

pub fn installed() -> Vec<Installed> {
    const PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
    let mut v = vec![];
    for (root, view) in [(HKEY_CURRENT_USER, 0), (HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY), (HKEY_LOCAL_MACHINE, KEY_WOW64_32KEY)] {
        let Ok(k) = RegKey::predef(root).open_subkey_with_flags(PATH, KEY_READ | view) else { continue };
        for e in k.enum_keys().flatten().filter_map(|n| k.open_subkey_with_flags(n, KEY_READ | view).ok()) {
            let get = |n: &str| e.get_value::<String, _>(n).unwrap_or_default();
            let icon = get("DisplayIcon");
            let icon = icon.trim_start_matches('"').split(['"', ',']).next().unwrap_or("").to_string();
            let low = icon.to_lowercase();
            let exe = (low.ends_with(".exe") && !low.contains("unins")).then(|| PathBuf::from(icon));
            v.push(Installed { name: get("DisplayName"), version: get("DisplayVersion"), exe });
        }
    }
    v.retain(|i| !i.name.is_empty());
    v
}

/// Asks for a .json file. None: the user has changed their mind.
pub fn ask_file(save: bool) -> Option<PathBuf> {
    let mut name = [0u16; 1024];
    if save {
        let start: Vec<u16> = "hlrn_center.json".encode_utf16().collect();
        name[..start.len()].copy_from_slice(&start);
    }
    let mut o = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: HWND::default(),
        lpstrFilter: w!("Список программ (*.json)\0*.json\0"),
        lpstrFile: PWSTR(name.as_mut_ptr()),
        nMaxFile: name.len() as u32,
        lpstrDefExt: w!("json"),
        Flags: OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | if save { OFN_OVERWRITEPROMPT } else { OFN_FILEMUSTEXIST },
        ..Default::default()
    };
    let ok = unsafe { if save { GetSaveFileNameW(&mut o) } else { GetOpenFileNameW(&mut o) } };
    let end = name.iter().position(|c| *c == 0)?;
    ok.as_bool().then(|| PathBuf::from(String::from_utf16_lossy(&name[..end])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(split("https://a.b/x y?q=1#z").unwrap(), (true, "a.b".into(), 443, "/x%20y?q=1".into()));
        assert_eq!(split("http://a.b:81").unwrap(), (false, "a.b".into(), 81, "/".into()));
        assert_eq!(split("https://a.b/ф").unwrap().3, "/%D1%84");
        assert!(split("ftp://a.b/").is_err() && split("https:///x").is_err() && split("x").is_err());
    }

    #[test]
    fn names() {
        assert_eq!(url_name("https://a.b/c/%D1%84.zip?x=/y"), "ф.zip");
        assert_eq!(url_name("https://a.b/%2e%2e%5c%2e%2e%5cx.exe"), "x.exe");
        assert_eq!(url_name("https://a.b"), "file");
        assert_eq!((file_name(r"..\..\a:b.zip"), file_name(".."), file_name("nul.txt")), ("a_b.zip".into(), "file".into(), "_nul.txt".into()));
        assert_eq!(disposition(r#"attachment; filename="a b.zip""#).unwrap(), "a b.zip");
        assert_eq!(disposition("attachment; filename=x; filename*=UTF-8''%D1%84.7z").unwrap(), "ф.7z");
        assert_eq!(disposition("inline"), None);
    }

    #[test]
    fn base64_works() {
        for n in 0..20u8 {
            let b: Vec<u8> = (0..n).map(|i| i.wrapping_mul(97)).collect();
            assert_eq!(unbase64(&base64(&b)), Some(b));
        }
        assert!(unbase64("abc").is_none() && unbase64("a===").is_none() && unbase64("ab!d").is_none());
        assert_eq!((base64(b"a"), base64(b"ab"), base64(b"abc")), ("YQ==".into(), "YWI=".into(), "YWJj".into()));
    }

    #[test]
    fn rights_are_dropped() {
        // Only an administrator gets an answer to this question.
        let (fsutil, ask) = (system("fsutil.exe"), ["dirty", "query", "C:"]);
        let full = run(&fsutil, &ask, &[]).unwrap().0;
        assert_eq!(full == 0, is_admin());
        assert_ne!(run_limited(&fsutil, &ask).unwrap(), 0);
        assert_eq!(run_limited(&system("cmd.exe"), &["/c", "exit", "7"]).unwrap(), 7);
    }

    #[test]
    fn signatures() {
        assert!(signer(&system(r"WindowsPowerShell\v1.0\powershell.exe")).is_some_and(|s| s.contains("Microsoft")));
        assert_eq!(signer(&std::env::current_exe().unwrap()), None);
    }
}
