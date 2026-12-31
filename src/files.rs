// Where settings and history are kept: %LOCALAPPDATA%\Ping Island. Until 1.0.0 they were
// next to the exe; those are moved over the first time a newer version starts.

use super::*;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const FOLDER: &str = "Ping Island";
const SETTINGS: &str = "pingisland.ini";
/// All others 1.0.0 may have left next to the exe.
const OTHERS: [&str; 9] = [
    "pingisland-block.txt",
    "pingisland-crash.txt",
    "pingisland-day.txt",
    "pingisland-known-vpn.txt",
    "pingisland-leaks.txt",
    "pingisland-outages.txt",
    "pingisland-speed.txt",
    "pingisland-usage.ini",
    "pingisland-vpn.txt",
];

fn exe_folder() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| Some(p.parent()?.to_path_buf())).unwrap_or_default()
}

/// The folder, made if it isn't there yet.
fn folder() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        // As administrator it can be another Windows account's program: the copy that
        // started it says which folder to use (see arg()).
        let told = std::env::args().find_map(|a| Some(PathBuf::from(a.strip_prefix("--data=")?)));
        let own = std::env::var_os("LOCALAPPDATA").map(|d| Path::new(&d).join(FOLDER));
        told.or(own)
            .filter(|d| d.is_absolute() && std::fs::create_dir_all(d).is_ok())
            .unwrap_or_else(exe_folder)
    })
}

/// One of the app's files, by name.
pub fn path(name: &str) -> PathBuf {
    folder().join(name)
}

/// Writes a file so that it's always whole: a power cut halfway leaves the old one.
pub fn write(path: &Path, text: impl AsRef<[u8]>) -> std::io::Result<()> {
    use std::io::Write;
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap();
    let new = path.with_extension("new");
    let whole = std::fs::File::create(&new)
        .and_then(|mut f| f.write_all(text.as_ref()).and_then(|_| f.sync_all()))
        .and_then(|_| std::fs::rename(&new, path));
    // (Something may hold the old file open: then write into it, as before.)
    whole.or_else(|_| {
        let _ = std::fs::remove_file(&new);
        std::fs::write(path, text.as_ref())
    })
}

/// Reads a text file, also one that an editor saved in an older encoding.
pub fn read(path: &Path) -> std::io::Result<String> {
    std::fs::read(path).map(decode)
}

fn decode(bytes: Vec<u8>) -> String {
    use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_ACP};
    if let Some(text) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let wide: Vec<u16> = text.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
        return String::from_utf16_lossy(&wide);
    }
    match String::from_utf8(bytes) {
        Ok(text) => text.strip_prefix('\u{FEFF}').map(str::to_string).unwrap_or(text),
        Err(e) => {
            // Windows' own encoding for this PC's language: never more characters than bytes.
            let bytes = e.into_bytes();
            let mut wide = vec![0u16; bytes.len()];
            let n = unsafe { MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), bytes.len() as i32, wide.as_mut_ptr(), wide.len() as i32) };
            String::from_utf16_lossy(&wide[..n.max(0) as usize])
        }
    }
}

/// Shows the folder in File Explorer.
pub fn open_folder() {
    let _ = std::process::Command::new("explorer.exe").arg(folder()).spawn();
}

/// For a copy started as administrator: use this same folder.
pub fn arg() -> String {
    format!("--data=\"{}\"", folder().display())
}

/// First start of a newer version: brings over what 1.0.0 kept next to its exe. That's
/// this folder if the exe was replaced, or else the one that starts with Windows.
pub fn bring_over() {
    let started = autostart_entry().and_then(|e| Some(Path::new(e.trim_matches('"')).parent()?.to_path_buf()));
    for from in [Some(exe_folder()), started].into_iter().flatten() {
        if move_all(&from, folder()) {
            return;
        }
    }
}

/// Moves the files, unless there are settings in `to` already or none in `from`.
/// The settings go last: if it's cut short, the next start carries on.
fn move_all(from: &Path, to: &Path) -> bool {
    if from == to || to.join(SETTINGS).exists() || !from.join(SETTINGS).exists() {
        return false;
    }
    for name in OTHERS.into_iter().chain([SETTINGS]) {
        let (old, new) = (from.join(name), to.join(name));
        if !old.exists() || new.exists() {
            continue;
        }
        // Another drive: copy (it keeps the time of the file, which outage.rs uses).
        if std::fs::rename(&old, &new).is_err() && std::fs::copy(&old, &new).is_ok() {
            let _ = std::fs::remove_file(&old);
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folders(test: &str) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("pingisland-test-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dirs = (root.join("old"), root.join("new"));
        std::fs::create_dir_all(&dirs.0).unwrap();
        std::fs::create_dir_all(&dirs.1).unwrap();
        dirs
    }
    fn read(dir: &Path, name: &str) -> String {
        std::fs::read_to_string(dir.join(name)).unwrap_or_default()
    }

    #[test]
    fn reads_older_encodings() {
        assert_eq!(decode(b"host=1.1.1.1".to_vec()), "host=1.1.1.1");
        assert_eq!(decode(b"\xEF\xBB\xBFhost=a".to_vec()), "host=a");
        assert_eq!(decode(b"\xFF\xFEh\0i\0".to_vec()), "hi");
        let old = decode(b"vpn_match=B\xFCro\nwarn=90\n".to_vec()); // what the one letter becomes depends on the PC
        assert!(old.starts_with("vpn_match=B") && old.contains("\nwarn=90\n"), "{old}");
        assert_eq!(decode(Vec::new()), "");
    }

    #[test]
    fn writes_whole_files() {
        let (dir, _) = folders("whole");
        let file = dir.join(SETTINGS);
        write(&file, "one").unwrap();
        write(&file, "two").unwrap();
        assert_eq!(read(&dir, SETTINGS), "two");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1); // nothing left behind
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn moves_everything_once() {
        let (old, new) = folders("moves");
        for name in OTHERS.into_iter().chain([SETTINGS]) {
            std::fs::write(old.join(name), name).unwrap();
        }
        std::fs::write(old.join("pingisland.exe"), "exe").unwrap();
        assert!(move_all(&old, &new));
        for name in OTHERS.into_iter().chain([SETTINGS]) {
            assert_eq!(read(&new, name), name);
            assert!(!old.join(name).exists());
        }
        assert!(old.join("pingisland.exe").exists() && !new.join("pingisland.exe").exists());
        assert!(!move_all(&old, &new));
        let _ = std::fs::remove_dir_all(old.parent().unwrap());
    }

    #[test]
    fn never_replaces_newer_settings() {
        let (old, new) = folders("keeps");
        std::fs::write(old.join(SETTINGS), "old").unwrap();
        std::fs::write(new.join(SETTINGS), "new").unwrap();
        assert!(!move_all(&old, &new));
        assert_eq!((read(&old, SETTINGS).as_str(), read(&new, SETTINGS).as_str()), ("old", "new"));
        let _ = std::fs::remove_dir_all(old.parent().unwrap());
    }

    #[test]
    fn carries_on_when_cut_short() {
        let (old, new) = folders("resumes");
        std::fs::write(new.join(OTHERS[2]), "moved already").unwrap();
        std::fs::write(old.join(OTHERS[4]), "leaks").unwrap();
        std::fs::write(old.join(SETTINGS), "settings").unwrap();
        assert!(move_all(&old, &new));
        assert_eq!(read(&new, OTHERS[2]), "moved already");
        assert_eq!(read(&new, OTHERS[4]), "leaks");
        assert_eq!(read(&new, SETTINGS), "settings");
        let _ = std::fs::remove_dir_all(old.parent().unwrap());
    }
}
