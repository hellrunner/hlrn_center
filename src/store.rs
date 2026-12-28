//! Settings, the user's own links and what was installed: three small files.
use crate::carry::Kept;
use crate::catalog::{Own, parse};
use crate::look::default_home;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Percent, 30..=100.
    pub opacity: u8,
    pub texture: bool,
    /// Where files from own links go.
    pub folder: PathBuf,
    /// Where portable programs go and where they are looked for.
    pub home: PathBuf,
    /// Programs that "update all" leaves alone, by `Item::key`.
    pub held: BTreeSet<String>,
    /// Put settings of programs into the saved list.
    pub carry: bool,
}

impl Default for Settings {
    fn default() -> Self {
        let home = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default();
        Self { opacity: 85, texture: true, folder: home.join(r"Downloads\hlrn_center"), home: default_home(), held: BTreeSet::new(), carry: true }
    }
}

/// What this program has put on the computer, by `Item::key`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub version: String,
    pub path: PathBuf,
    /// Of the exe, to notice that somebody has replaced it. Only for programs of one exe.
    #[serde(default)]
    pub sha256: String,
    /// The user had it before and put it there, so it is updated but never removed.
    #[serde(default)]
    pub found: bool,
}
pub type Records = BTreeMap<String, Record>;

/// A list of programs to carry to another computer.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Set {
    pub chosen: Vec<String>,
    pub own: Vec<Own>,
    pub held: BTreeSet<String>,
    pub settings: Vec<Kept>,
    /// The folder for portable programs, when it is not the usual one.
    pub home: Option<PathBuf>,
}

/// A `data` folder next to the exe makes the program portable.
pub fn data_dir() -> Option<PathBuf> {
    let near = std::env::current_exe().ok()?.parent()?.join("data");
    if near.is_dir() { Some(near) } else { Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(r"HLRN\center")) }
}

pub fn load<T: DeserializeOwned + Default>(dir: &Path, name: &str) -> T {
    std::fs::read(dir.join(name)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn save(dir: &Path, name: &str, what: &impl Serialize) -> Result<(), String> {
    let err = |e: std::io::Error| format!("Не удалось сохранить: {e}");
    let b = serde_json::to_vec_pretty(what).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(dir).map_err(err)?;
    // Through a second file, so that a crash does not leave half of it.
    let next = dir.join(format!("{name}.new"));
    std::fs::write(&next, b).map_err(err)?;
    std::fs::rename(next, dir.join(name)).map_err(err)
}

impl Settings {
    pub fn load(dir: &Path) -> Self {
        let s: Self = load(dir, "settings.json");
        let folder = if s.folder.is_absolute() { s.folder } else { Self::default().folder };
        let home = if s.home.is_absolute() { s.home } else { default_home() };
        Self { opacity: s.opacity.clamp(30, 100), folder, home, ..s }
    }
}

/// Reads a saved list. Links this program would not accept by hand are not accepted from a file either.
pub fn read_set(file: &Path) -> Result<Set, String> {
    parse_set(&std::fs::read(file).map_err(|e| format!("Файл не читается: {e}"))?)
}

pub fn parse_set(b: &[u8]) -> Result<Set, String> {
    let mut s: Set = serde_json::from_slice(b).map_err(|_| "Это не список программ hlrn_center".to_string())?;
    s.home = s.home.filter(|h| h.is_absolute());
    s.own.retain(|o| !o.name.trim().is_empty() && parse(&o.link).is_ok());
    if s.own.is_empty() && s.chosen.is_empty() && s.settings.is_empty() { Err("В файле нет программ".into()) } else { Ok(s) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files() {
        let dir = std::env::temp_dir().join(format!("hlrn-center-store-{}", std::process::id()));
        assert_eq!(Settings::load(&dir), Settings::default());
        let s = Settings { opacity: 50, texture: false, folder: r"D:\x".into(), home: r"D:\y".into(), held: ["a".to_string()].into(), carry: false };
        save(&dir, "settings.json", &s).unwrap();
        assert_eq!(Settings::load(&dir), s);
        std::fs::write(dir.join("settings.json"), r#"{"opacity": 1, "folder": "x"}"#).unwrap();
        assert_eq!(Settings::load(&dir), Settings { opacity: 30, ..Default::default() });
        let file = dir.join("set.json");
        std::fs::write(&file, r#"{"chosen":["7zip.7zip"],"own":[{"name":"a","link":"https://a.b/c.zip"},{"name":"b","link":"--force"}]}"#).unwrap();
        let set = read_set(&file).unwrap();
        assert_eq!((set.chosen.len(), set.own.len()), (1, 1));
        for bad in ["junk", "{}"] {
            std::fs::write(&file, bad).unwrap();
            assert!(read_set(&file).is_err());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
