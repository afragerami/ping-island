// Which apps use the internet.
//
// As administrator (after "Exact app usage" in settings restarts the widget that way):
// each app's download / upload speed right now and its total today,
// from Windows' per-connection byte counters (TCP extended statistics, IPv4 and IPv6).
// Windows only lets an administrator switch those counters on, so otherwise this
// falls back to counting each app's open internet connections.
//
// Exact mode watches all the time (totals need it): every second while someone is
// looking, every few seconds otherwise. Connection counts are only looked up while
// someone is looking.

use super::*;
use std::collections::HashMap;
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, GetPerTcp6ConnectionEStats, GetPerTcpConnectionEStats, SetPerTcp6ConnectionEStats, SetPerTcpConnectionEStats,
    TcpConnectionEstatsData, MIB_TCP6ROW, MIB_TCPROW_LH, TCP_ESTATS_DATA_ROD_v0, TCP_ESTATS_DATA_RW_v0, TCP_TABLE_OWNER_PID_CONNECTIONS,
};
use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION};
use windows_sys::Win32::UI::Shell::{IsUserAnAdmin, ShellExecuteW};

const KEEP: usize = 30; // apps kept in the list (the island scrolls through them, 3 at a time)
const SUMMARY: usize = 3; // apps named on the settings card
const ESTABLISHED: u32 = 5;
const SYSTEM: &str = "Windows services"; // processes Windows won't name for us
const LOOK_MS: u64 = 1000; // exact mode: how often while someone is looking ...
const WATCH_MS: u64 = 3000; // ... and otherwise (totals keep counting)

#[derive(Clone)]
pub struct App {
    pub name: String,
    pub conns: usize,    // open internet connections
    pub down_bps: u64,   // exact mode: bytes per second right now
    pub up_bps: u64,
    pub total_down: u64, // exact mode: bytes today
    pub total_up: u64,
}

/// The apps to show; None until the first look.
pub static TOP: Mutex<Option<Vec<App>>> = Mutex::new(None);

/// Running as administrator: exact per-app bytes.
pub fn exact() -> bool {
    static ADMIN: OnceLock<bool> = OnceLock::new();
    *ADMIN.get_or_init(|| unsafe { IsUserAnAdmin() != 0 })
}

/// Someone is looking: the island shows the apps view, or settings is open.
fn wanted() -> bool {
    let island = f32::from_bits(ANIM.load(Relaxed)) > 0.0 && CONFIG.lock().unwrap().graph_view == 3;
    island || settings::is_open()
}

/// One open connection: its row in the form the statistics calls want.
pub struct Conn {
    pub pid: u32,
    pub v6: bool,
    pub row: [u32; 13], // MIB_TCPROW_LH (5 words) or MIB_TCP6ROW (13 words)
}

// ---- Today, per app (exact mode only) ----
/// What each app used today: (day, app -> bytes down and up). Kept in a file, so it goes on
/// after a restart.
static TODAY: Mutex<(i64, Option<Totals>)> = Mutex::new((0, None));
type Totals = HashMap<String, (u64, u64)>;
const SAVE_S: u64 = 60;

fn today_path() -> std::path::PathBuf {
    files::path("pingisland-apps-today.txt")
}
fn today_text(day: i64, totals: &Totals) -> String {
    let mut text = format!("day {day}\n");
    for (name, (down, up)) in totals {
        text += &format!("{down} {up} {name}\n");
    }
    text
}
fn parse_today(text: &str) -> Option<(i64, Totals)> {
    let mut lines = text.lines();
    let day = lines.next()?.strip_prefix("day ")?.trim().parse().ok()?;
    let app = |l: &str| {
        let mut p = l.splitn(3, ' ');
        let (down, up) = (p.next()?.parse().ok()?, p.next()?.parse().ok()?);
        Some((p.next()?.to_string(), (down, up)))
    };
    Some((day, lines.filter_map(app).collect()))
}

/// Today's totals, for reading or adding. They're read from the file the first time, and
/// start again on a new day.
fn with_today<T>(f: impl FnOnce(&mut Totals) -> T) -> T {
    let now = usage::today_no();
    let mut t = TODAY.lock().unwrap();
    if t.1.is_none() {
        let (day, totals) = files::read(&today_path()).ok().and_then(|x| parse_today(&x)).unwrap_or_default();
        *t = (day, Some(totals));
    }
    if t.0 != now {
        *t = (now, Some(Totals::new()));
    }
    f(t.1.as_mut().unwrap())
}
pub fn save_today() {
    if exact() {
        let text = with_today(|t| today_text(usage::today_no(), t));
        let _ = files::write(&today_path(), text);
    }
}
/// The apps that used the most today: (name, bytes down, bytes up).
pub fn today() -> Vec<(String, u64, u64)> {
    let mut list: Vec<_> = with_today(|t| t.iter().filter(|(_, n)| n.0 + n.1 > 0).map(|(a, n)| (a.clone(), n.0, n.1)).collect());
    list.sort_by(|a, b| (b.1 + b.2).cmp(&(a.1 + a.2)).then(a.0.cmp(&b.0)));
    list
}
/// Card `n` of them for settings: (title, line).
pub fn today_card(n: usize) -> (String, String) {
    let Some((name, down, up)) = today().into_iter().nth(n) else { return Default::default() };
    (format!("{name} today"), usage::line(down, up))
}

pub fn apps_loop() {
    let mut names: HashMap<String, String> = HashMap::new(); // exe path -> display name
    let me = std::process::id();
    // Exact mode: last byte counts per connection.
    let mut seen: HashMap<(bool, [u32; 13]), (u64, u64)> = HashMap::new();
    let mut saved = Instant::now();
    let mut last = Instant::now();
    loop {
        let looking = wanted();
        if !exact() && !looking {
            *TOP.lock().unwrap() = None;
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        let mut name_of = |pid: u32| match unsafe { exe_path(pid) } {
            Some(path) => names.entry(path.clone()).or_insert_with(|| display_name(&path)).clone(),
            None => SYSTEM.to_string(),
        };
        let conns: Vec<Conn> = connections().into_iter().filter(|c| c.pid != me && c.pid != 0).collect();
        let mut apps: HashMap<String, App> = HashMap::new();

        if exact() {
            let secs = last.elapsed().as_secs_f64().max(0.2);
            last = Instant::now();
            let mut now_seen = HashMap::new();
            let mut moved: HashMap<String, (u64, u64)> = HashMap::new(); // bytes this round per app
            for c in &conns {
                let name = name_of(c.pid);
                slot(&mut apps, &name).conns += 1;
                let key = (c.v6, c.row);
                let counts = unsafe { read_counts(c) };
                let (down, up) = match (counts, seen.get(&key)) {
                    (Some(now), Some(&before)) => {
                        // A counter that went back, or a jump no line can carry (16 GB in one
                        // look), is a bad reading: count nothing this time.
                        let (d, u) = (now.0.wrapping_sub(before.0), now.1.wrapping_sub(before.1));
                        if d > 1 << 34 || u > 1 << 34 { (0, 0) } else { (d, u) }
                    }
                    // Counting was off: switch it on; it counts from zero from now.
                    (None, _) => {
                        unsafe { enable_counts(c) };
                        now_seen.insert(key, (0, 0));
                        continue;
                    }
                    // Already counting when first seen (switched on by an earlier run):
                    // those bytes came before this run, so they only set the start.
                    (Some(_), None) => (0, 0),
                };
                now_seen.insert(key, counts.unwrap());
                let m = moved.entry(name).or_default();
                m.0 += down;
                m.1 += up;
            }
            seen = now_seen; // closed connections drop out
            let totals = with_today(|t| {
                for (name, (down, up)) in &moved {
                    let n = t.entry(name.clone()).or_default();
                    *n = (n.0 + down, n.1 + up);
                }
                t.clone()
            });
            if saved.elapsed().as_secs() >= SAVE_S {
                saved = Instant::now();
                save_today();
            }
            for (name, (down, up)) in moved {
                let a = slot(&mut apps, &name);
                a.down_bps = (down as f64 / secs) as u64;
                a.up_bps = (up as f64 / secs) as u64;
            }
            for (name, &(down, up)) in &totals {
                let a = slot(&mut apps, name);
                a.total_down = down;
                a.total_up = up;
            }
            let mut list: Vec<App> = apps.into_values().filter(|a| a.total_down + a.total_up > 0 || a.down_bps + a.up_bps > 0).collect();
            // Busiest right now first, then the most used so far.
            list.sort_by(|a, b| {
                (b.down_bps + b.up_bps).cmp(&(a.down_bps + a.up_bps)).then((b.total_down + b.total_up).cmp(&(a.total_down + a.total_up)))
            });
            list.truncate(KEEP);
            *TOP.lock().unwrap() = Some(list);
        } else {
            for c in &conns {
                slot(&mut apps, &name_of(c.pid)).conns += 1; // an app's processes together
            }
            let mut list: Vec<App> = apps.into_values().collect();
            // Most connections first; the unnamed system services last (they're always there).
            list.sort_by(|a, b| (a.name == SYSTEM).cmp(&(b.name == SYSTEM)).then(b.conns.cmp(&a.conns)).then(a.name.cmp(&b.name)));
            list.truncate(KEEP);
            *TOP.lock().unwrap() = Some(list);
        }
        let wait = if !exact() { 2000 } else if looking { LOOK_MS } else { WATCH_MS };
        std::thread::sleep(Duration::from_millis(wait));
    }
}

/// An app's line in the list being built (its processes add up together).
fn slot<'a>(apps: &'a mut HashMap<String, App>, name: &str) -> &'a mut App {
    apps.entry(name.to_string())
        .or_insert_with(|| App { name: name.to_string(), conns: 0, down_bps: 0, up_bps: 0, total_down: 0, total_up: 0 })
}

/// Open TCP connections to somewhere other than this PC.
pub fn connections() -> Vec<Conn> {
    let mut list = Vec::new();
    for af in [2u32, 23] {
        let (row_size, remote_at, state_at, pid_at) = if af == 2 { (24usize, 12usize, 0usize, 20usize) } else { (56, 24, 48, 52) };
        unsafe {
            let mut size = 0u32;
            GetExtendedTcpTable(null_mut(), &mut size, 0, af, TCP_TABLE_OWNER_PID_CONNECTIONS, 0);
            if size == 0 {
                continue;
            }
            let mut buf = vec![0u8; size as usize + 1024];
            size = buf.len() as u32;
            if GetExtendedTcpTable(buf.as_mut_ptr() as *mut c_void, &mut size, 0, af, TCP_TABLE_OWNER_PID_CONNECTIONS, 0) != 0 {
                continue;
            }
            let n = u32::from_ne_bytes(buf[0..4].try_into().unwrap()) as usize;
            let rows = &buf[4..];
            for i in 0..n {
                let Some(row) = rows.get(i * row_size..(i + 1) * row_size) else { break };
                let word = |at: usize| u32::from_ne_bytes(row[at..at + 4].try_into().unwrap());
                let remote = &row[remote_at..remote_at + if af == 2 { 4 } else { 16 }];
                let local_only = if af == 2 { remote[0] == 127 } else { remote[..15].iter().all(|&b| b == 0) && remote[15] == 1 };
                if word(state_at) != ESTABLISHED || local_only {
                    continue;
                }
                let mut r = [0u32; 13];
                if af == 2 {
                    // MIB_TCPROW_OWNER_PID starts with MIB_TCPROW: state, local addr/port, remote addr/port.
                    for (w, slot) in r.iter_mut().enumerate().take(5) {
                        *slot = word(w * 4);
                    }
                } else {
                    // MIB_TCP6ROW is the state, then the owner-PID row's first 48 bytes.
                    r[0] = word(state_at);
                    for w in 0..12 {
                        r[w + 1] = word(w * 4);
                    }
                }
                list.push(Conn { pid: word(pid_at), v6: af == 23, row: r });
            }
        }
    }
    list
}

/// (bytes in, bytes out) since counting was switched on; None while it's off.
/// Windows answers "fine" for a connection whose counting is off too, with
/// "not available" (all ones) in the byte fields, so ask whether it's on first.
unsafe fn read_counts(c: &Conn) -> Option<(u64, u64)> {
    let mut rw: TCP_ESTATS_DATA_RW_v0 = zeroed();
    let mut rod: TCP_ESTATS_DATA_ROD_v0 = zeroed();
    let (rw_p, rw_size) = (&mut rw as *mut _ as *mut u8, size_of::<TCP_ESTATS_DATA_RW_v0>() as u32);
    let (rod_p, rod_size) = (&mut rod as *mut _ as *mut u8, size_of::<TCP_ESTATS_DATA_ROD_v0>() as u32);
    let err = if c.v6 {
        GetPerTcp6ConnectionEStats(c.row.as_ptr() as *const MIB_TCP6ROW, TcpConnectionEstatsData, rw_p, 0, rw_size, null_mut(), 0, 0, rod_p, 0, rod_size)
    } else {
        GetPerTcpConnectionEStats(c.row.as_ptr() as *const MIB_TCPROW_LH, TcpConnectionEstatsData, rw_p, 0, rw_size, null_mut(), 0, 0, rod_p, 0, rod_size)
    };
    const SANE: u64 = 1 << 50; // a petabyte: anything above is "not available", not bytes
    (err == 0 && rw.EnableCollection != 0 && rod.DataBytesIn < SANE && rod.DataBytesOut < SANE).then_some((rod.DataBytesIn, rod.DataBytesOut))
}

/// Switches byte counting on for a connection (needs administrator).
unsafe fn enable_counts(c: &Conn) {
    let rw = TCP_ESTATS_DATA_RW_v0 { EnableCollection: 1 };
    let rw_p = &rw as *const _ as *const u8;
    let size = size_of::<TCP_ESTATS_DATA_RW_v0>() as u32;
    if c.v6 {
        SetPerTcp6ConnectionEStats(c.row.as_ptr() as *const MIB_TCP6ROW, TcpConnectionEstatsData, rw_p, 0, size, 0);
    } else {
        SetPerTcpConnectionEStats(c.row.as_ptr() as *const MIB_TCPROW_LH, TcpConnectionEstatsData, rw_p, 0, size, 0);
    }
}

/// "Exact app usage": starts this exe again as administrator (Windows asks first),
/// then this copy closes so the new one can take over. False if it didn't start.
pub fn restart_as_admin() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    // Settings was open: the new copy opens it again on the same tab.
    let args = match settings::open_page() {
        Some(page) => format!("--restarted --page={page} {}", files::arg()),
        None => format!("--restarted {}", files::arg()),
    };
    let ok = unsafe {
        ShellExecuteW(null_mut(), wide("runas").as_ptr(), wide(&exe.display().to_string()).as_ptr(), wide(&args).as_ptr(), null(), SW_SHOWNORMAL)
    } as isize
        > 32;
    if ok {
        unsafe { PostMessageW(MAIN_HWND.load(Relaxed) as HWND, WM_CLOSE, 0, 0) };
    }
    ok
}

/// The programs with an internet connection open now, as (name, file), by name.
/// Without Windows' own, the VPN app's (blocking or freeing those breaks things) and this one.
pub fn online() -> Vec<(String, String)> {
    let me = std::process::id();
    let mut pids: Vec<u32> = connections().iter().map(|c| c.pid).filter(|&p| p != me && p != 0).collect();
    pids.sort();
    pids.dedup();
    let mut files: Vec<String> = pids.into_iter().filter_map(|pid| unsafe { exe_path(pid) }).collect();
    files.sort();
    files.dedup();
    let mut list: Vec<(String, String)> = files
        .into_iter()
        .filter(|p| {
            let low = p.to_lowercase();
            !low.contains("\\windows\\system32\\") && !leak::is_vpn_app(p)
        })
        .map(|p| (display_name(&p), p))
        .collect();
    list.sort_by_key(|(name, _)| name.to_lowercase());
    list
}

/// The program's file, if Windows lets us see it.
pub unsafe fn exe_path(pid: u32) -> Option<String> {
    let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
    if h.is_null() {
        return None;
    }
    let mut path = [0u16; 520];
    let mut len = path.len() as u32;
    let ok = QueryFullProcessImageNameW(h, 0, path.as_mut_ptr(), &mut len) != 0;
    CloseHandle(h);
    ok.then(|| String::from_utf16_lossy(&path[..len as usize]))
}

/// "Google Chrome" from the program's own description, else its file name.
pub fn display_name(path: &str) -> String {
    let stem = std::path::Path::new(path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    unsafe {
        let wpath = wide(path);
        let size = GetFileVersionInfoSizeW(wpath.as_ptr(), null_mut());
        if size == 0 {
            return stem;
        }
        let mut data = vec![0u8; size as usize];
        if GetFileVersionInfoW(wpath.as_ptr(), 0, size, data.as_mut_ptr() as *mut c_void) == 0 {
            return stem;
        }
        // The first language the file has text for.
        let mut tr: *mut c_void = null_mut();
        let mut tr_len = 0u32;
        if VerQueryValueW(data.as_ptr() as *const c_void, wide("\\VarFileInfo\\Translation").as_ptr(), &mut tr, &mut tr_len) == 0
            || tr_len < 4
        {
            return stem;
        }
        let (lang, cp) = (*(tr as *const u16), *(tr as *const u16).add(1));
        let key = wide(&format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\FileDescription"));
        let mut text: *mut c_void = null_mut();
        let mut text_len = 0u32;
        if VerQueryValueW(data.as_ptr() as *const c_void, key.as_ptr(), &mut text, &mut text_len) == 0 || text_len <= 1 {
            return stem;
        }
        let name = wstr(text as *const u16).trim().to_string();
        if name.is_empty() || name.len() > 32 { stem } else { name }
    }
}

/// "12 connections" / "1 connection"
pub fn conns_text(n: usize) -> String {
    if n == 1 { "1 connection".into() } else { format!("{n} connections") }
}

/// Exact mode: "↓ 1.2 MB ↑ 58 KB · 456 MB" (speeds now, then the total so far).
pub fn usage_text(a: &App) -> String {
    format!(
        "\u{2193} {}  \u{2191} {}  \u{00B7}  {}",
        speed(a.down_bps),
        speed(a.up_bps),
        usage::size(a.total_down + a.total_up)
    )
}

/// For settings: "Google Chrome ↓ 1.2 MB ↑ 58 KB · 456 MB  |  ..." or "Google Chrome (12) · ..."
pub fn summary() -> String {
    match &*TOP.lock().unwrap() {
        None => "Looking\u{2026}".into(),
        Some(list) if list.is_empty() => {
            if exact() { "No app has used the internet yet".into() } else { "No app is online right now".into() }
        }
        Some(list) if exact() => list.iter().take(SUMMARY).map(|a| format!("{}  {}", a.name, usage_text(a))).collect::<Vec<_>>().join("   |   "),
        Some(list) => list.iter().take(SUMMARY).map(|a| format!("{} ({})", a.name, a.conns)).collect::<Vec<_>>().join("  \u{00B7}  "),
    }
}

#[cfg(test)]
mod today_tests {
    use super::*;

    #[test]
    fn todays_file_reads_back() {
        let totals: Totals = [("Google Chrome".to_string(), (500, 20)), ("7 Zip 2".to_string(), (1, 2))].into();
        assert_eq!(parse_today(&today_text(20817, &totals)), Some((20817, totals)));
        assert_eq!(parse_today(""), None);
        assert_eq!(parse_today("day 5\nbroken line\n"), Some((5, Totals::new())));
    }
}
