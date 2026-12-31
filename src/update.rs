// Update check: is there a newer release on GitHub? Off by default, as it contacts github.com.
// It only tells; "Update now" then downloads that release, swaps the exe and restarts.
//
// The address of the latest release forwards to ".../releases/tag/v1.2.3", so reading where it
// points is enough. (GitHub's API has a limit per IP address, which a shared VPN address
// uses up quickly.)

use super::*;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use windows_sys::Win32::Networking::WinHttp::{
    WinHttpQueryHeaders, WinHttpSetOption, WINHTTP_DISABLE_REDIRECTS, WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE,
};
use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW, VS_FIXEDFILEINFO};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
use windows_sys::Win32::UI::Shell::ShellExecuteW;

const HOST: &str = "github.com";
const REPO: &str = "/afragerami/ping-island";
const LATEST: &str = "/afragerami/ping-island/releases/latest";
const MAX_BYTES: usize = 20 * 1024 * 1024; // a release is under 1 MB
const MINE: &str = env!("CARGO_PKG_VERSION");
const FIRST_AFTER_S: u64 = 60; // not in the rush of starting up
const EVERY_S: u64 = 24 * 3600;
const RETRY_S: u64 = 3600;

#[derive(Clone, PartialEq)]
enum State {
    Unknown,
    Checking,
    Failed,
    Newest,
    Newer(String), // "1.0.3"
}
static STATE: Mutex<State> = Mutex::new(State::Unknown);
static INSTALLING: AtomicBool = AtomicBool::new(false);

/// Checks once a day while it's switched on; right away when it gets switched on.
pub fn update_loop() {
    if std::env::args().any(|a| a == UPDATED) {
        alert("Ping Island is updated".into(), format!("This is version {MINE} now."), GOOD);
    }
    std::thread::sleep(Duration::from_secs(FIRST_AFTER_S));
    clean_up(); // this version runs, so the one before it can go
    let mut next = Instant::now();
    loop {
        if !CONFIG.lock().unwrap().check_updates {
            next = Instant::now();
        } else if Instant::now() >= next && !VPN_DROPPED.load(Relaxed) {
            let ok = check();
            next = Instant::now() + Duration::from_secs(if ok { EVERY_S } else { RETRY_S });
            if ok {
                tell();
            }
        }
        std::thread::sleep(Duration::from_secs(3));
    }
}

/// The "Check updates" button.
pub fn check_now() {
    if *STATE.lock().unwrap() != State::Checking {
        std::thread::spawn(check);
    }
}

/// Asks GitHub and keeps the answer; false if there was none.
fn check() -> bool {
    let before = std::mem::replace(&mut *STATE.lock().unwrap(), State::Checking);
    redraw();
    let found = latest();
    *STATE.lock().unwrap() = match &found {
        Some(v) if parts(v) > parts(MINE) => State::Newer(v.clone()),
        Some(_) => State::Newest,
        None if matches!(before, State::Newer(_)) => before, // still true
        None => State::Failed,
    };
    redraw();
    found.is_some()
}

fn redraw() {
    unsafe { PostMessageW(MAIN_HWND.load(Relaxed) as HWND, WM_APP_UPDATE, 0, 0) };
}

/// A card about a new version, once per version. It stays until clicked, as it won't come back.
fn tell() {
    let Some(v) = newer() else { return };
    {
        let mut cfg = CONFIG.lock().unwrap();
        if cfg.update_told == v {
            return;
        }
        cfg.update_told = v.clone();
        save_config(&cfg);
    }
    push_alert(Alert {
        title: format!("Ping Island {v} is out"),
        text: format!("You have {MINE}."),
        color: GOOD,
        button: Some("Update now"),
        sticky: true, lasting: false,
        step: 0,
        app: None,
    });
}

/// The newer version, if there is one.
pub fn newer() -> Option<String> {
    match &*STATE.lock().unwrap() {
        State::Newer(v) => Some(v.clone()),
        _ => None,
    }
}

/// The text on the settings card.
pub fn status() -> String {
    if INSTALLING.load(Relaxed) {
        return "Downloading the update...".into();
    }
    match &*STATE.lock().unwrap() {
        State::Unknown => "Not checked yet".into(),
        State::Checking => "Checking...".into(),
        State::Failed => "Couldn't reach GitHub".into(),
        State::Newest => "This is the newest version".into(),
        State::Newer(_) => format!("You have {MINE}"),
    }
}

/// Opens a page of the project: "" is the project itself. Through Explorer, so that the
/// browser doesn't start as administrator when Ping Island runs as one.
pub fn open_page(page: &str) {
    let url = format!("https://{HOST}{REPO}{page}");
    unsafe { ShellExecuteW(null_mut(), wide("open").as_ptr(), wide("explorer.exe").as_ptr(), wide(&url).as_ptr(), null(), SW_SHOWNORMAL) };
}

/// "https://github.com/.../releases/tag/v1.0.3" -> "1.0.3"
fn version_in(url: &str) -> Option<String> {
    let v = url.rsplit_once("/releases/tag/v")?.1;
    parts(v).map(|p| format!("{}.{}.{}", p[0], p[1], p[2]))
}

/// "1.0.10" as numbers, so that it's newer than 1.0.9. None if it isn't a version.
fn parts(v: &str) -> Option<[u32; 3]> {
    let mut it = v.split('.').map(|n| n.parse::<u32>().ok());
    let all = [it.next()??, it.next()??, it.next()??];
    it.next().is_none().then_some(all)
}

/// The version of the latest release: asks for its address, without following it.
fn latest() -> Option<String> {
    unsafe {
        let session = WinHttpOpen(wide("PingIsland").as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0);
        if session.is_null() {
            return None;
        }
        WinHttpSetTimeouts(session, 5000, 5000, 5000, 5000);
        let conn = WinHttpConnect(session, wide(HOST).as_ptr(), 443, 0);
        let req = if conn.is_null() {
            null_mut()
        } else {
            WinHttpOpenRequest(conn, wide("HEAD").as_ptr(), wide(LATEST).as_ptr(), null(), null(), null(), WINHTTP_FLAG_SECURE)
        };
        let mut url = None;
        if !req.is_null() {
            let off = WINHTTP_DISABLE_REDIRECTS;
            WinHttpSetOption(req, WINHTTP_OPTION_DISABLE_FEATURE, &off as *const u32 as *const c_void, 4);
            let mut text = [0u16; 512];
            let mut len = std::mem::size_of_val(&text) as u32; // in bytes
            if WinHttpSendRequest(req, null(), 0, null(), 0, 0, 0) != 0
                && WinHttpReceiveResponse(req, null_mut()) != 0
                && WinHttpQueryHeaders(req, WINHTTP_QUERY_LOCATION, null(), text.as_mut_ptr() as *mut c_void, &mut len, null_mut()) != 0
            {
                url = Some(String::from_utf16_lossy(&text[..len as usize / 2]));
            }
        }
        for h in [req, conn, session] {
            if !h.is_null() {
                WinHttpCloseHandle(h);
            }
        }
        version_in(&url?)
    }
}

// ---- Installing ----
const UPDATED: &str = "--updated"; // tells the new version why it was started
const FOLDER: &str = "pingisland-update"; // next to the exe, only while updating
const OLD: &str = "pingisland-old.exe"; // the version before, until the new one runs

/// "Update now": downloads the new version, puts it in place of this exe and starts it.
/// Called on the window's thread; the work is done on its own.
pub fn install() {
    let Some(v) = newer() else { return };
    // Restarting lifts the kill switch for a few seconds, unless it's set to stay.
    if killswitch::active() && !killswitch::stays_on_exit() {
        card("Kill switch is on", "First turn on \"Keep blocking if it closes\", or turn it off.", None);
        return;
    }
    if INSTALLING.swap(true, Relaxed) {
        return;
    }
    let page = settings::open_page().map(|p| format!("--page={p} ")).unwrap_or_default();
    let args = format!("--restarted {UPDATED} {page}{}", files::arg());
    redraw();
    std::thread::spawn(move || {
        let done = std::env::current_exe().map_err(|_| "Can't find the app's file.").and_then(|exe| replace(&exe, &v, &args));
        match done {
            Ok(()) => unsafe {
                PostMessageW(MAIN_HWND.load(Relaxed) as HWND, WM_APP_QUIT, 0, 0); // the new one waits for this
            },
            Err(why) => {
                INSTALLING.store(false, Relaxed);
                redraw();
                card("The update didn't work", why, Some("Open page"));
            }
        }
    });
}

fn card(title: &str, text: &str, button: Option<&'static str>) {
    push_alert(Alert { title: title.into(), text: text.into(), color: SLOW, button, sticky: true, lasting: false, step: 0, app: None });
}

/// All steps; if one fails, this version is still in place.
fn replace(exe: &Path, v: &str, args: &str) -> Result<(), &'static str> {
    let folder = exe.parent().ok_or("Can't find the app's folder.")?;
    let work = folder.join(FOLDER);
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir(&work).map_err(|_| "Can't write to the app's folder.")?;
    let done = fetch(&work, v).and_then(|new| {
        let old = folder.join(OLD);
        swap(exe, &new, &old)?;
        if Command::new(exe).raw_arg(args).spawn().is_err() {
            let _ = std::fs::rename(exe, &new);
            let _ = std::fs::rename(&old, exe);
            return Err("Windows didn't let the new version start.");
        }
        Ok(())
    });
    let _ = std::fs::remove_dir_all(&work);
    done
}

/// Downloads and unpacks the release: the new exe, checked to be that version.
fn fetch(work: &Path, v: &str) -> Result<std::path::PathBuf, &'static str> {
    let zip = download(&format!("{REPO}/releases/download/v{v}/ping-island-{v}.zip")).ok_or("Couldn't download it.")?;
    std::fs::write(work.join("new.zip"), zip).map_err(|_| "Can't write to the app's folder.")?;
    // Windows' own tar unpacks zip files too, and checks their contents against the checksums.
    let tar = Path::new(&std::env::var_os("SystemRoot").unwrap_or("C:\\Windows".into())).join("System32\\tar.exe");
    let unpacked = Command::new(tar)
        .args(["-xf", "new.zip", "pingisland.exe"])
        .current_dir(work)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .is_ok_and(|s| s.success());
    let new = work.join("pingisland.exe");
    if !unpacked || exe_version(&new) != parts(v) {
        return Err("The download is damaged.");
    }
    Ok(new)
}

/// Windows lets a running exe be renamed, not replaced: move it aside, then the new one in.
fn swap(exe: &Path, new: &Path, old: &Path) -> Result<(), &'static str> {
    const WHY: &str = "Can't replace the app's file.";
    let _ = std::fs::remove_file(old);
    std::fs::rename(exe, old).map_err(|_| WHY)?;
    if std::fs::rename(new, exe).is_err() {
        let _ = std::fs::rename(old, exe);
        return Err(WHY);
    }
    Ok(())
}

fn clean_up() {
    if let Some(folder) = std::env::current_exe().ok().as_deref().and_then(Path::parent) {
        let _ = std::fs::remove_file(folder.join(OLD));
    }
}

/// The version Windows shows for an exe.
fn exe_version(exe: &Path) -> Option<[u32; 3]> {
    let file = wide(&exe.to_string_lossy());
    unsafe {
        let size = GetFileVersionInfoSizeW(file.as_ptr(), null_mut());
        let mut data = vec![0u8; size as usize];
        let (mut info, mut len) = (null_mut(), 0u32);
        if size == 0
            || GetFileVersionInfoW(file.as_ptr(), 0, size, data.as_mut_ptr() as *mut c_void) == 0
            || VerQueryValueW(data.as_ptr() as *const c_void, wide("\\").as_ptr(), &mut info, &mut len) == 0
            || (len as usize) < std::mem::size_of::<VS_FIXEDFILEINFO>()
        {
            return None;
        }
        let i = std::ptr::read_unaligned(info as *const VS_FIXEDFILEINFO);
        Some([i.dwFileVersionMS >> 16, i.dwFileVersionMS & 0xFFFF, i.dwFileVersionLS >> 16])
    }
}

/// A file from GitHub (which forwards to its download server; only ever over https).
fn download(path: &str) -> Option<Vec<u8>> {
    unsafe {
        let session = WinHttpOpen(wide("PingIsland").as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0);
        if session.is_null() {
            return None;
        }
        WinHttpSetTimeouts(session, 10000, 10000, 10000, 20000);
        let conn = WinHttpConnect(session, wide(HOST).as_ptr(), 443, 0);
        let req = if conn.is_null() {
            null_mut()
        } else {
            WinHttpOpenRequest(conn, wide("GET").as_ptr(), wide(path).as_ptr(), null(), null(), null(), WINHTTP_FLAG_SECURE)
        };
        let (mut status, mut size) = (0u32, 4u32);
        let mut ok = !req.is_null()
            && WinHttpSendRequest(req, null(), 0, null(), 0, 0, 0) != 0
            && WinHttpReceiveResponse(req, null_mut()) != 0
            && WinHttpQueryHeaders(
                req,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                &mut status as *mut u32 as *mut c_void,
                &mut size,
                null_mut(),
            ) != 0
            && status == 200;
        let mut body = Vec::new();
        let mut buf = [0u8; 16384];
        while ok {
            let mut n = 0u32;
            ok = WinHttpReadData(req, buf.as_mut_ptr() as *mut c_void, buf.len() as u32, &mut n) != 0 && body.len() < MAX_BYTES;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&buf[..n as usize]);
        }
        for h in [req, conn, session] {
            if !h.is_null() {
                WinHttpCloseHandle(h);
            }
        }
        (ok && !body.is_empty()).then_some(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_version() {
        let at = |end: &str| version_in(&format!("https://github.com/a/b/releases{end}"));
        assert_eq!(at("/tag/v1.0.10").as_deref(), Some("1.0.10"));
        for odd in ["", "/tag/1.0.1", "/tag/v1.0", "/tag/v1.0.1-beta", "/tag/v1.0.1.2", "/tag/v"] {
            assert_eq!(at(odd), None, "{odd}");
        }
    }

    #[test]
    fn swaps_or_leaves_it() {
        let dir = std::env::temp_dir().join(format!("pingisland-swap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (exe, new, old) = (dir.join("a.exe"), dir.join("new.exe"), dir.join(OLD));
        let read = |p: &Path| std::fs::read_to_string(p).unwrap_or_default();
        std::fs::write(&exe, "one").unwrap();
        // Nothing to put in its place: stays as it was.
        assert!(swap(&exe, &new, &old).is_err());
        assert_eq!((read(&exe).as_str(), old.exists()), ("one", false));
        std::fs::write(&old, "left over").unwrap();
        std::fs::write(&new, "two").unwrap();
        assert!(swap(&exe, &new, &old).is_ok());
        assert_eq!((read(&exe).as_str(), read(&old).as_str(), new.exists()), ("two", "one", false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compares_as_numbers() {
        assert!(parts("1.0.10") > parts("1.0.9"));
        assert!(parts("1.1.0") > parts("1.0.99"));
        assert!(parts("2.0.0") > parts("1.9.9"));
        assert!(parts(MINE).is_some() && parts("1.0.2") <= parts("1.0.2"));
    }
}
