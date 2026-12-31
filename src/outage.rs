// Outage history: each time the internet goes down, the VPN drops, website
// names stop resolving (DNS) or the connection stays slow, with when it started,
// when it ended and what the widget could tell about it. Kept in
// pingisland-outages.txt, readable as it is (for a complaint to
// the internet provider, say); the settings Outages tab shows the latest.

use super::*;
use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

const KEEP: usize = 500; // events kept in the file
const MERGE_S: u64 = 60; // the same trouble again within this long counts as one outage
const MERGE_SLOW_S: u64 = 300; // ... longer for slow: a ping around the limit comes and goes

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Offline,
    Vpn,
    Dns,
    Slow,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Offline => "Internet down",
            Kind::Vpn => "VPN dropped",
            Kind::Dns => "Websites not loading",
            Kind::Slow => "Slow connection",
        }
    }
    fn code(self) -> &'static str {
        match self {
            Kind::Offline => "offline",
            Kind::Vpn => "vpn",
            Kind::Dns => "dns",
            Kind::Slow => "slow",
        }
    }
    fn from_code(s: &str) -> Option<Kind> {
        [Kind::Offline, Kind::Vpn, Kind::Dns, Kind::Slow].into_iter().find(|k| k.code() == s)
    }
}

#[derive(Clone)]
pub struct Event {
    pub kind: Kind,
    pub start: u64,       // unix seconds
    pub end: Option<u64>, // None while it's still going on
    pub detail: String,
}

pub static EVENTS: Mutex<Vec<Event>> = Mutex::new(Vec::new()); // oldest first

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Something went wrong `ago` seconds ago (and is still wrong). False when it's an
/// outage already noted, still going or going on again.
pub fn begin(kind: Kind, detail: String, ago: u64) -> bool {
    let mut list = EVENTS.lock().unwrap();
    if list.iter().any(|e| e.kind == kind && e.end.is_none()) {
        return false;
    }
    // The same trouble again soon after: it's the same outage, carry it on.
    let t = now().saturating_sub(ago);
    if let Some(last) = list.iter_mut().rev().find(|e| e.kind == kind) {
        if last.end.is_some_and(|end| joins(kind, end, t)) {
            last.end = None;
            save(&list);
            return false;
        }
    }
    list.push(Event { kind, start: now().saturating_sub(ago), end: None, detail });
    let extra = list.len().saturating_sub(KEEP);
    list.drain(..extra);
    save(&list);
    true
}

/// Trouble at `t` belongs to the outage that ended at `end`.
fn joins(kind: Kind, end: u64, t: u64) -> bool {
    t.saturating_sub(end) <= if kind == Kind::Slow { MERGE_SLOW_S } else { MERGE_S }
}

/// It's fine again; `note` is added to the details.
pub fn end(kind: Kind, note: Option<&str>) {
    let mut list = EVENTS.lock().unwrap();
    let Some(e) = list.iter_mut().rev().find(|e| e.kind == kind && e.end.is_none()) else { return };
    e.end = Some(now());
    if let Some(n) = note {
        e.detail = format!("{} ({n})", e.detail);
    }
    save(&list);
}

/// Between the cause found by the automatic check and the rest of the details.
const CAUSE: &str = "  \u{00B7}  ";

/// The start of the outage going on now, if its cause hasn't been found yet.
pub fn unexplained(kind: Kind) -> Option<u64> {
    let list = EVENTS.lock().unwrap();
    list.iter().rev().find(|e| e.kind == kind && e.end.is_none() && !e.detail.contains(CAUSE)).map(|e| e.start)
}

/// Notes the cause of the outage that started at `start` (it may be over by now).
pub fn explain(kind: Kind, start: u64, cause: &str) {
    let mut list = EVENTS.lock().unwrap();
    if let Some(e) = list.iter_mut().rev().find(|e| e.kind == kind && e.start == start) {
        e.detail = format!("{cause}{CAUSE}{}", e.detail);
        save(&list);
    }
}

/// The cause found, if the automatic check got to it.
pub fn cause(e: &Event) -> Option<&str> {
    e.detail.split_once(CAUSE).map(|(c, _)| c)
}

/// The widget is closing: whatever is still going on ends here, as far as we know.
pub fn close_all() {
    let mut list = EVENTS.lock().unwrap();
    let t = now();
    let mut changed = false;
    for e in list.iter_mut().filter(|e| e.end.is_none()) {
        e.end = Some(t);
        e.detail = format!("{} (until the app closed)", e.detail);
        changed = true;
    }
    if changed {
        save(&list);
    }
}

// ---- Text ----
fn local(unix: u64) -> SYSTEMTIME {
    unsafe {
        let ticks = (unix + 11_644_473_600) * 10_000_000; // since 1601, in 100 ns
        let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
        let (mut utc, mut loc) = (zeroed::<SYSTEMTIME>(), zeroed::<SYSTEMTIME>());
        FileTimeToSystemTime(&ft, &mut utc);
        SystemTimeToTzSpecificLocalTime(null(), &utc, &mut loc);
        loc
    }
}

pub fn stamp(unix: u64) -> String {
    let t = local(unix);
    format!("{}-{:02}-{:02} {:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// "45 s", "3 min", "1 h 12 min"
pub fn duration(secs: u64) -> String {
    match secs {
        s if s < 60 => format!("{s} s"),
        s if s < 3600 => format!("{} min", (s + 30) / 60),
        s => format!("{} h {} min", s / 3600, (s % 3600) / 60),
    }
}

/// Card title: "Internet down · Today 14:02, 3 min" / "... · since 14:02"
pub fn title(e: &Event) -> String {
    let when = speedtest::when_text(&stamp(e.start)); // "Today 14:02" / "Dec 24, 14:02"
    match e.end {
        Some(end) => format!("{}  \u{00B7}  {}, {}", e.kind.name(), when, duration(end.saturating_sub(e.start))),
        None => format!("{}  \u{00B7}  since {}, still going", e.kind.name(), when),
    }
}

/// The 7-day summary card: (title, text).
pub fn summary() -> (String, String) {
    let list = EVENTS.lock().unwrap();
    if list.is_empty() {
        return ("No outages recorded yet".into(), "From now on, each drop is noted here with its time and length".into());
    }
    let since = now().saturating_sub(7 * 24 * 3600);
    let t = now();
    let parts: Vec<String> = [Kind::Offline, Kind::Vpn, Kind::Dns, Kind::Slow]
        .into_iter()
        .filter_map(|k| {
            let hits: Vec<&Event> = list.iter().filter(|e| e.kind == k && e.start >= since).collect();
            if hits.is_empty() {
                return None;
            }
            let total: u64 = hits.iter().map(|e| e.end.unwrap_or(t).saturating_sub(e.start)).sum();
            let name = match k { Kind::Offline => "Down", Kind::Vpn => "VPN", Kind::Dns => "Web", Kind::Slow => "Slow" }; // short, so all four fit
            Some(format!("{name} {}\u{00D7} ({})", hits.len(), duration(total)))
        })
        .collect();
    let text = if parts.is_empty() { "No problems in the last 7 days".to_string() } else { parts.join(" \u{00B7} ") };
    ("Last 7 days".into(), text)
}

// ---- File ----
fn path() -> std::path::PathBuf {
    files::path("pingisland-outages.txt")
}

/// Opens the full log (in Notepad, or whatever opens .txt files).
pub fn open_log() {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    let p = path();
    if !p.exists() {
        save(&EVENTS.lock().unwrap());
    }
    let p = wide(&p.to_string_lossy());
    unsafe { ShellExecuteW(null_mut(), wide("open").as_ptr(), p.as_ptr(), null(), null(), SW_SHOWNORMAL) };
}

// One line per event: the readable part first, then the same in numbers for the widget.
// start  end  length  what  details  |  start_unix  end_unix  kind
fn save(list: &[Event]) {
    let mut text = String::from("Started\tEnded\tLength\tWhat\tDetails\t\t(for the app)\n");
    for e in list {
        let (end, len) = match e.end {
            Some(end) => (stamp(end), duration(end.saturating_sub(e.start))),
            None => ("still going".into(), "-".into()),
        };
        let end_unix = e.end.map_or("-".to_string(), |v| v.to_string());
        text += &format!(
            "{}\t{}\t{}\t{}\t{}\t\t{}\t{}\t{}\n",
            stamp(e.start), end, len, e.kind.name(), e.detail, e.start, end_unix, e.kind.code()
        );
    }
    let _ = std::fs::write(path(), text);
}

pub fn load() {
    let text = std::fs::read_to_string(path()).unwrap_or_default();
    let list: Vec<Event> = text
        .lines()
        .skip(1)
        .filter_map(|line| {
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() < 9 {
                return None;
            }
            let n = f.len();
            Some(Event {
                kind: Kind::from_code(f[n - 1])?,
                start: f[n - 3].parse().ok()?,
                end: f[n - 2].parse().ok(),
                detail: f[4].to_string(),
            })
        })
        .collect();
    let mut list = list;
    // Still open means the widget was stopped without closing (killed, crash, power cut).
    // The data-usage file is saved every minute, so its time is about when that was.
    let last_alive = std::fs::metadata(files::path("pingisland-usage.ini"))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs());
    let mut changed = false;
    for e in list.iter_mut().filter(|e| e.end.is_none()) {
        e.end = Some(last_alive.unwrap_or(e.start).max(e.start));
        e.detail = format!("{} (until the app stopped, about)", e.detail);
        changed = true;
    }
    if changed {
        save(&list);
    }
    *EVENTS.lock().unwrap() = list;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_spells_join() {
        assert!(joins(Kind::Slow, 1000, 1300) && !joins(Kind::Slow, 1000, 1301));
        assert!(joins(Kind::Offline, 1000, 1060) && !joins(Kind::Offline, 1000, 1061));
        assert!(joins(Kind::Slow, 1000, 990)); // began before the last one was seen to end
    }
}
