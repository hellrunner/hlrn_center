//! Carries settings of programs to a fresh Windows: small files inside the saved list.
use crate::win::{self, Res, err};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

/// Where a program keeps its settings.
pub struct Place {
    /// `Item::key`.
    pub key: &'static str,
    pub name: &'static str,
    /// Environment variable with the folder that `dir` is in.
    root: &'static str,
    dir: &'static str,
    /// Exact names, or endings when they begin with a star.
    files: &'static [&'static str],
    /// Look into the folders inside too.
    deep: bool,
    /// While it runs it keeps its settings in memory and would write over ours.
    process: &'static str,
    /// Only an administrator may write there.
    pub admin: bool,
}

const X86: &str = "ProgramFiles(x86)";

pub const PLACES: [Place; 9] = [
    Place { key: "Guru3D.Afterburner", name: "MSI Afterburner", root: X86, dir: r"MSI Afterburner\Profiles", files: &["*.cfg"], deep: false, process: "MSIAfterburner.exe", admin: true },
    Place { key: "qBittorrent.qBittorrent", name: "qBittorrent", root: "APPDATA", dir: "qBittorrent", files: &["qBittorrent.ini", "categories.json"], deep: false, process: "qbittorrent.exe", admin: false },
    Place { key: "VideoLAN.VLC", name: "VLC", root: "APPDATA", dir: "vlc", files: &["vlcrc", "vlc-qt-interface.ini"], deep: false, process: "vlc.exe", admin: false },
    Place { key: "mpv.net", name: "mpv.net", root: "APPDATA", dir: "mpv.net", files: &["*.conf"], deep: false, process: "mpvnet.exe", admin: false },
    Place { key: "Bambulab.Bambustudio", name: "Bambu Studio", root: "APPDATA", dir: r"BambuStudio\user", files: &["*.json", "*.info"], deep: true, process: "bambu-studio.exe", admin: false },
    Place { key: "hlrn_autostart", name: "hlrn_autostart", root: "LOCALAPPDATA", dir: r"HLRN\autostart", files: &["settings.json"], deep: false, process: "hlrn_autostart.exe", admin: false },
    Place { key: "hlrn_bluetooth", name: "hlrn_bluetooth", root: "LOCALAPPDATA", dir: r"HLRN\bluetooth", files: &["settings.json"], deep: false, process: "hlrn_bluetooth.exe", admin: false },
    Place { key: "hlrn_disk", name: "hlrn_disk", root: "LOCALAPPDATA", dir: r"HLRN\disk", files: &["settings.json"], deep: false, process: "hlrn_disk.exe", admin: false },
    Place { key: "hlrn_ps5_gamepad", name: "hlrn_ps5_gamepad", root: "APPDATA", dir: "DS5Bridge", files: &["settings.json"], deep: false, process: "hlrn_ps5_gamepad.exe", admin: false },
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Kept {
    pub key: String,
    /// Path inside the program's folder and the contents in base64.
    pub files: Vec<(String, String)>,
}

/// Files bigger than this are not settings.
const BIG: u64 = 2 << 20;
const MANY: usize = 300;

pub fn place(key: &str) -> Option<&'static Place> {
    PLACES.iter().find(|p| p.key == key)
}

fn secret(key: &str) -> bool {
    let k = key.to_lowercase().replace(['_', '-', ' '], "");
    ["password", "passwd", "cookie", "token", "secret", "apikey"].iter().any(|w| k.contains(w))
}

/// The same file without passwords and sign-ins.
fn clean(name: &str, data: Vec<u8>) -> Option<Vec<u8>> {
    if name.to_lowercase().ends_with(".json") {
        fn walk(v: &mut serde_json::Value) {
            match v {
                serde_json::Value::Object(m) => {
                    m.retain(|k, _| !secret(k));
                    m.values_mut().for_each(walk);
                }
                serde_json::Value::Array(a) => a.iter_mut().for_each(walk),
                _ => {}
            }
        }
        let mut v: serde_json::Value = serde_json::from_slice(&data).ok()?;
        walk(&mut v);
        return serde_json::to_vec_pretty(&v).ok();
    }
    let lines = data.split_inclusive(|b| *b == b'\n').filter(|l| {
        let key = l.split(|b| *b == b'=').next().unwrap_or(l);
        key.len() == l.len() || !secret(&String::from_utf8_lossy(key))
    });
    Some(lines.collect::<Vec<_>>().concat())
}

impl Place {
    fn folder(&self) -> Option<PathBuf> {
        Some(PathBuf::from(std::env::var_os(self.root)?).join(self.dir))
    }

    /// Is this a path the program itself could have saved? Anything else in a list is refused.
    fn allows(&self, path: &str) -> bool {
        let p = Path::new(path);
        let parts: Vec<_> = p.components().collect();
        let plain = !path.contains([':', '/']) && !parts.is_empty() && parts.iter().all(|c| matches!(c, Component::Normal(_)));
        let name = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        plain && (self.deep && parts.len() <= 6 || parts.len() == 1) && self.files.iter().any(|f| f.strip_prefix('*').map_or_else(|| name == f.to_lowercase(), |end| name.ends_with(end) && name.len() > end.len()))
    }

    fn list(&self, root: &Path) -> Vec<String> {
        let (mut found, mut dirs) = (vec![], vec![root.to_path_buf()]);
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
                let Ok(kind) = e.file_type() else { continue };
                if kind.is_dir() && self.deep {
                    dirs.push(e.path());
                } else if kind.is_file() && e.metadata().is_ok_and(|m| m.len() <= BIG) {
                    let path = e.path().strip_prefix(root).unwrap().to_string_lossy().into_owned();
                    if self.allows(&path) {
                        found.push(path);
                    }
                }
            }
        }
        found.sort();
        found.truncate(MANY);
        found
    }

    fn read(&self, root: &Path) -> Option<Kept> {
        let file = |f: String| Some((f.clone(), win::base64(&clean(&f, std::fs::read(root.join(&f)).ok()?)?)));
        let files: Vec<_> = self.list(root).into_iter().filter_map(file).collect();
        (!files.is_empty()).then(|| Kept { key: self.key.into(), files })
    }

    /// Writes the files. What was there before goes to `backup`.
    fn write(&self, root: &Path, kept: &Kept, backup: Option<&Path>) -> Res<()> {
        // Everything is checked before anything is written.
        let mut ready = vec![];
        for (path, data) in kept.files.iter().take(MANY) {
            if !self.allows(path) {
                return Err(format!("{}: в файле набора чужой путь, не трогаю", self.name));
            }
            ready.push((path, win::unbase64(data).ok_or(format!("{}: файл набора повреждён", self.name))?));
        }
        if let Some(b) = backup {
            for (path, _) in ready.iter().filter(|(p, _)| root.join(p).exists()) {
                let to = b.join(self.name).join(path);
                std::fs::create_dir_all(to.parent().unwrap()).map_err(err)?;
                std::fs::copy(root.join(path), to).map_err(err)?;
            }
        }
        for (path, data) in ready {
            let to = root.join(path);
            std::fs::create_dir_all(to.parent().unwrap()).and_then(|_| std::fs::write(&to, data)).map_err(|e| format!("{}: не записать настройки: {e}", self.name))?;
        }
        Ok(())
    }
}

/// Programs that have something to save right now.
pub fn present() -> Vec<&'static Place> {
    PLACES.iter().filter(|p| p.folder().is_some_and(|f| !p.list(&f).is_empty())).collect()
}

pub fn collect() -> Vec<Kept> {
    PLACES.iter().filter_map(|p| p.read(&p.folder()?)).collect()
}

/// Which of these programs are open now.
pub fn running(list: &[Kept]) -> Vec<&'static str> {
    let Ok((_, out)) = win::run(&win::system("tasklist.exe"), &["/FO", "CSV", "/NH"], &[]) else { return vec![] };
    let out = out.to_lowercase();
    list.iter().filter_map(|k| place(&k.key)).filter(|p| out.contains(&format!("\"{}\"", p.process.to_lowercase()))).map(|p| p.name).collect()
}

/// Saves a copy of the present settings. Separate from `restore`: that one may run as administrator.
pub fn backup(k: &Kept, to: &Path) -> Res<()> {
    let p = place(&k.key).ok_or("Неизвестная программа")?;
    let root = p.folder().ok_or("Папка не найдена")?;
    for f in p.list(&root) {
        let to = to.join(p.name).join(&f);
        std::fs::create_dir_all(to.parent().unwrap()).and_then(|_| std::fs::copy(root.join(&f), to)).map_err(|e| format!("{}: не сделать копию настроек: {e}", p.name))?;
    }
    Ok(())
}

pub fn restore(k: &Kept) -> Res<()> {
    let p = place(&k.key).ok_or("Неизвестная программа")?;
    p.write(&p.folder().ok_or("Папка не найдена")?, k, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreign_paths_are_refused() {
        let (cfg, bambu) = (place("Guru3D.Afterburner").unwrap(), place("Bambulab.Bambustudio").unwrap());
        assert!(cfg.allows("VEN_10DE&DEV_2206&BUS_1.cfg") && bambu.allows(r"1\filament\a.json") && place("VideoLAN.VLC").unwrap().allows("vlcrc"));
        for bad in [r"..\x.cfg", r"C:\x.cfg", r"a\x.cfg", "x.exe", ".cfg", r"\x.cfg", "a:b.cfg", "../x.cfg", ""] {
            assert!(!cfg.allows(bad), "{bad}");
        }
        assert!(!bambu.allows(r"..\..\a.json") && !bambu.allows(r"\\srv\s\a.json"));
    }

    #[test]
    fn secrets_stay_home() {
        let ini = b"[A]\r\nWebUI\\Password_PBKDF2=x\r\nCookies=1\r\nPort=5\r\n#http-password=\r\nlast".to_vec();
        assert_eq!(clean("a.ini", ini).unwrap(), b"[A]\r\nPort=5\r\nlast");
        let json = clean("a.json", br#"{"a":1,"in":[{"printhost_apikey":"x","b":2}]}"#.to_vec()).unwrap();
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&json).unwrap(), serde_json::json!({"a":1,"in":[{"b":2}]}));
        // Not text in any known encoding: goes through byte by byte.
        assert_eq!(clean("a.cfg", vec![0xFF, 0, b'\n', 0xFE]).unwrap(), [0xFF, 0, b'\n', 0xFE]);
    }

    #[test]
    fn there_and_back() {
        let d = std::env::temp_dir().join(format!("hlrn-center-carry-{}", std::process::id()));
        let (from, to, old) = (d.join("from"), d.join("to"), d.join("old"));
        let p = place("Bambulab.Bambustudio").unwrap();
        std::fs::create_dir_all(from.join(r"1\filament")).unwrap();
        std::fs::create_dir_all(to.join(r"1\filament")).unwrap();
        std::fs::write(from.join(r"1\filament\Мой.json"), "{\"a\": 1}").unwrap();
        std::fs::write(from.join("skip.bin"), "x").unwrap();
        std::fs::write(to.join(r"1\filament\Мой.json"), "before").unwrap();
        let k = p.read(&from).unwrap();
        assert_eq!(k.files.len(), 1);
        p.write(&to, &k, Some(&old)).unwrap();
        assert!(std::fs::read_to_string(to.join(r"1\filament\Мой.json")).unwrap().contains("\"a\": 1"));
        assert_eq!(std::fs::read_to_string(old.join(r"Bambu Studio\1\filament\Мой.json")).unwrap(), "before");
        let bad = Kept { key: k.key.clone(), files: vec![k.files[0].clone(), (r"..\x.json".into(), String::new())] };
        std::fs::write(to.join(r"1\filament\Мой.json"), "kept").unwrap();
        assert!(p.write(&to, &bad, None).is_err());
        assert_eq!(std::fs::read_to_string(to.join(r"1\filament\Мой.json")).unwrap(), "kept");
        std::fs::remove_dir_all(d).unwrap();
    }
}
