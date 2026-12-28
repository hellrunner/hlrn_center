//! Looks for programs that Windows does not know about: single exe files the user keeps wherever they like.
use crate::catalog::{Item, Source};
use crate::store::Records;
use crate::win;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// A portable program found on this computer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Copy {
    pub path: PathBuf,
    /// Empty: not known.
    pub version: String,
    pub sha256: String,
    /// It has a place in the Start menu.
    pub link: bool,
}

/// Where portable programs go unless the user has chosen another folder.
pub fn default_home() -> PathBuf {
    win::env_dir("LOCALAPPDATA").unwrap_or_default().join("Programs")
}

pub fn shortcut(name: &str) -> win::Res<PathBuf> {
    Ok(win::env_dir("APPDATA")?.join(r"Microsoft\Windows\Start Menu\Programs").join(format!("{name}.lnk")))
}

/// The program out of a command line: `"C:\a b\c.exe" --x` or `C:\a b\c.exe --x`.
fn exe_of(line: &str) -> Option<PathBuf> {
    let line = line.trim();
    let exe = match line.strip_prefix('"') {
        Some(l) => l.split('"').next()?,
        // ASCII only, so that the places of the letters stay the same.
        None => &line[..line.to_ascii_lowercase().find(".exe")? + 4],
    };
    Some(PathBuf::from(exe))
}

/// Files with one of `names` (lower case) in the folder and three levels below, the nearest first.
fn scan(root: &Path, names: &[String]) -> Vec<PathBuf> {
    const MOST: usize = 30_000;
    let (mut found, mut seen, mut level) = (vec![], 0, vec![root.to_path_buf()]);
    for _ in 0..4 {
        let mut next = vec![];
        for f in level.iter().filter_map(|d| std::fs::read_dir(d).ok()).flatten().flatten() {
            seen += 1;
            if seen > MOST {
                return found;
            }
            // Links to folders are not folders here, so there are no endless circles.
            let Ok(t) = f.file_type() else { continue };
            if t.is_dir() {
                next.push(f.path());
            } else if names.contains(&f.file_name().to_string_lossy().to_lowercase()) {
                found.push(f.path());
            }
        }
        level = next;
    }
    found
}

/// Results of a build and unpacked archives are not what the user runs every day.
fn passing(p: &Path) -> bool {
    let p = p.to_string_lossy().to_lowercase();
    [r"\target\", r"\temp\", r"\$recycle.bin\"].iter().any(|x| p.contains(x))
}

/// The exe files to choose from, the most probable first.
fn candidates(home: &Path, names: &[String]) -> Vec<PathBuf> {
    let mut v = win::running();
    v.extend(win::autostart().iter().filter_map(|l| exe_of(l)));
    v.extend(win::shortcut_targets());
    if home != default_home() {
        v.extend(scan(home, names));
    }
    v.retain(|p| p.file_name().is_some_and(|n| names.contains(&n.to_string_lossy().to_lowercase())) && !passing(p) && p.is_file());
    v
}

/// Copies of portable programs from the list, by `Item::key`.
pub fn copies(items: &[Item], records: &Records, home: &Path) -> HashMap<String, Copy> {
    let apps: Vec<(&Item, &str, &str)> = items.iter().filter_map(|i| if let Source::App { exe, dir, setup: false, .. } = &i.source { Some((i, *exe, *dir)) } else { None }).collect();
    let names: Vec<String> = apps.iter().map(|a| a.1.to_lowercase()).collect();
    let all = candidates(home, &names);
    let mut out = HashMap::new();
    for (i, exe, dir) in apps {
        let ours = records.get(&i.key);
        let own = [home.to_path_buf(), default_home()].map(|h| h.join(dir).join(exe));
        let near = all.iter().filter(|p| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(exe))).cloned();
        let Some(path) = ours.map(|r| r.path.clone()).into_iter().chain(near).chain(own).find(|p| p.is_file()) else { continue };
        let sha256 = win::sha256(&path).unwrap_or_default();
        let kept = ours.filter(|r| r.path == path && (r.sha256.is_empty() || r.sha256 == sha256)).map(|r| r.version.clone());
        let version = kept.or_else(|| win::file_version(&path)).unwrap_or_default();
        out.insert(i.key.clone(), Copy { path, version, sha256, link: shortcut(&i.name).is_ok_and(|l| l.exists()) });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::builtin;
    use crate::store::Record;

    #[test]
    fn commands() {
        let is = |l: &str, p: &str| assert_eq!(exe_of(l), Some(PathBuf::from(p)), "{l}");
        is(r#""D:\Мои программы\a.exe" --hidden"#, r"D:\Мои программы\a.exe");
        is(r"C:\Program Files\A\a.EXE --x", r"C:\Program Files\A\a.EXE");
        assert!(exe_of("").is_none() && exe_of("rundll32 x").is_none());
    }

    #[test]
    fn portable_copies_are_found() {
        let home = std::env::temp_dir().join(format!("hlrn-center-look-{}", std::process::id()));
        let (deep, too_deep) = (home.join(r"a\b"), home.join(r"a\b\c\d"));
        std::fs::create_dir_all(&too_deep).unwrap();
        std::fs::write(deep.join("HLRN_Disk.exe"), "abc").unwrap();
        std::fs::write(too_deep.join("hlrn_bluetooth.exe"), "x").unwrap();
        let names = ["hlrn_disk.exe".to_string(), "hlrn_bluetooth.exe".into()];
        assert_eq!(scan(&home, &names), [deep.join("HLRN_Disk.exe")]);
        // This folder is a temporary one, so only what this program has put there itself counts.
        assert!(passing(&deep) && passing(Path::new(r"D:\x\target\release\hlrn_disk.exe")) && !passing(Path::new(r"D:\targets\hlrn_disk.exe")));
        let own = home.join(r"HLRN\disk\hlrn_disk.exe");
        std::fs::create_dir_all(own.parent().unwrap()).unwrap();
        std::fs::write(&own, "abc").unwrap();
        let sha256 = win::sha256(&own).unwrap();
        assert_eq!(sha256, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let mut records: Records = [("hlrn_disk".to_string(), Record { version: "v9".into(), path: own.clone(), sha256, found: false })].into();
        let see = |r: &Records| copies(&builtin(), r, &home)["hlrn_disk"].clone();
        assert_eq!((see(&records).path, see(&records).version), (own.clone(), "v9".into()));
        // Replaced by hand since then: the old version says nothing about it.
        records.get_mut("hlrn_disk").unwrap().sha256 = "00".into();
        assert_eq!(see(&records).version, "");
        std::fs::remove_dir_all(home).unwrap();
    }
}
