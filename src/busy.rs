// "Who is using my internet?": when the ping jumps while this PC is downloading or
// uploading a lot, a card names the app behind it.
//
// With "Exact app usage" on, the app comes from its real byte counts (see apps). Without
// it Windows doesn't say how much each app receives, but it does count what each program
// reads and writes: a program that is online and saves about as much as is coming in is
// very likely the one, and the card says "Probably". When nothing fits, or two do, it
// says so instead of guessing. Nothing is sent anywhere, and no test traffic is made.

use super::*;
use std::collections::{HashMap, HashSet};
use windows_sys::Win32::System::ProcessStatus::K32EnumProcesses;
use windows_sys::Win32::System::Threading::{GetProcessIoCounters, OpenProcess, IO_COUNTERS, PROCESS_QUERY_LIMITED_INFORMATION};

const EVERY_S: u64 = 2;
const NOW_S: u64 = 10; // "now" is the last 10 seconds ...
const BEFORE_S: (u64, u64) = (30, 300); // ... compared with this long ago
const BUSY_DOWN: u64 = 300 * 1024; // bytes per second that can fill a slow line
const BUSY_UP: u64 = 60 * 1024; // uploads slow the ping much sooner
const LOOKS: u32 = 3; // must hold this many looks in a row ...
const PATIENT: u32 = 8; // ... and this many before the card says it can't tell which app
const KEEP: usize = 8; // looks the apps are judged by
const AGAIN_S: u64 = 600; // no second card within this long

#[derive(Clone, PartialEq, Debug)]
enum Who {
    Sure(String),
    Likely(String),
    Unclear,
}

/// The cause of the slow spell going on, for the outage history: (when seen last, text).
static CAUSE: Mutex<Option<(Instant, String)>> = Mutex::new(None);

pub fn cause() -> Option<String> {
    CAUSE.lock().unwrap().as_ref().filter(|(at, _)| at.elapsed().as_secs() < 60).map(|(_, c)| c.clone())
}

pub fn busy_loop() {
    let mut names: HashMap<String, String> = HashMap::new();
    let mut last: Option<(Instant, HashMap<u32, Io>)> = None; // the programs' counters at the last look
    let mut used: VecDeque<Look> = VecDeque::new();
    let mut looks = 0u32;
    let mut usual = 0; // the ping before this spell; 0 = no spell
    let mut told: Option<Instant> = None;
    loop {
        std::thread::sleep(Duration::from_secs(EVERY_S));
        let Some((down, up)) = traffic().filter(|_| !speedtest::busy_within(BEFORE_S.0 + NOW_S) && !killswitch::blocking()) else {
            (last, looks, usual) = (None, 0, 0);
            used.clear();
            continue;
        };
        // Which way: uploads count for more, see above.
        let upload = up / BUSY_UP as f64 > down / BUSY_DOWN as f64;
        let ping = pings();
        if usual > 0 && ping.is_some_and(|(_, now)| !jumped(usual, now) && now * 4 <= usual * 5) {
            usual = 0; // back to normal: the next jump is a new one
        }
        if (down as u64) < BUSY_DOWN && (up as u64) < BUSY_UP {
            (last, looks) = (None, 0);
            used.clear();
            continue;
        }
        // Add up what each app does while the line is busy.
        let now = unsafe { programs(&mut names, upload) };
        if let Some((at, before)) = &last {
            let mut look = Look { secs: at.elapsed().as_secs_f64(), apps: HashMap::new() };
            for (pid, io) in &now {
                if let Some(b) = before.get(pid).filter(|b| b.name == io.name) {
                    look.apps.entry(io.name.clone()).or_default().1 += io.bytes.saturating_sub(b.bytes) as f64;
                }
            }
            if apps::exact() {
                for a in apps::TOP.lock().unwrap().iter().flatten().filter(|a| !leak::is_vpn_app(&a.name)) {
                    let rate = if upload { a.up_bps } else { a.down_bps };
                    look.apps.entry(a.name.clone()).or_default().0 += rate as f64 * look.secs;
                }
            }
            used.push_back(look);
            if used.len() > KEEP {
                used.pop_front();
            }
        }
        last = Some((Instant::now(), now));
        let Some((before, ping)) = ping else { continue };
        let before = if usual > 0 { usual } else { before };
        looks = if jumped(before, ping) { looks + 1 } else { 0 };
        if looks < LOOKS || used.len() < LOOKS as usize {
            continue;
        }
        let total = if upload { up } else { down };
        let who = pick(&rates(&used), total);
        let doing = if upload { "uploading" } else { "downloading" };
        *CAUSE.lock().unwrap() = Some((
            Instant::now(),
            match &who {
                Who::Sure(app) => format!("{app} was {doing}"),
                Who::Likely(app) => format!("Probably {app} {doing}"),
                Who::Unclear => format!("This PC was {doing} a lot"),
            },
        ));
        if usual > 0 {
            continue; // this spell has had its card
        }
        if who == Who::Unclear && looks < PATIENT {
            continue; // a few more looks may tell
        }
        usual = before;
        if CONFIG.lock().unwrap().alert_busy && told.is_none_or(|t| t.elapsed().as_secs() >= AGAIN_S) {
            told = Some(Instant::now());
            let title = match &who {
                Who::Sure(app) => format!("Slowed by {app}"),
                Who::Likely(app) => format!("Probably {app}"),
                Who::Unclear => format!("Something is {doing}"),
            };
            let what = match &who {
                Who::Unclear => "",
                _ if upload => "Uploading ",
                _ => "Downloading ",
            };
            let text = format!("{what}{}/s. Ping went from {before} to {ping} ms.", speed(total as u64));
            // Not sure which: exact app usage (on the Data tab) can tell.
            let button = (who == Who::Unclear && !apps::exact()).then_some("Find out");
            push_alert(Alert { title, text, color: SLOW, button, sticky: false, lasting: false, step: 0, app: None });
        }
    }
}

/// What each app did between two looks: bytes (exact, by disk).
struct Look {
    secs: f64,
    apps: HashMap<String, (f64, f64)>,
}

/// Each app's bytes per second over the last looks. By disk without its busiest look, so
/// another program saving something big just once doesn't count.
fn rates(looks: &VecDeque<Look>) -> Vec<(String, f64, f64)> {
    let secs: f64 = looks.iter().map(|l| l.secs).sum();
    let most = looks.iter().map(|l| l.secs).fold(0.0, f64::max);
    let names: HashSet<&String> = looks.iter().flat_map(|l| l.apps.keys()).collect();
    names
        .into_iter()
        .map(|n| {
            let of = |l: &Look| l.apps.get(n).copied().unwrap_or_default();
            let exact: f64 = looks.iter().map(|l| of(l).0).sum();
            let disk: f64 = looks.iter().map(|l| of(l).1).sum();
            let peak = looks.iter().map(|l| of(l).1).fold(0.0, f64::max);
            (n.clone(), exact / secs.max(1.0), (disk - peak) / (secs - most).max(1.0))
        })
        .collect()
}

/// Clearly higher than usual, not just a little wobble.
fn jumped(before: i32, now: i32) -> bool {
    now * 2 >= before * 3 && now >= before + 40
}

/// The app behind most of the `total` bytes per second. Each app: (name, exact, by disk).
fn pick(apps: &[(String, f64, f64)], total: f64) -> Who {
    if let Some(a) = apps.iter().find(|a| a.1 >= total * 0.5) {
        return Who::Sure(a.0.clone());
    }
    // By disk: about as much as the traffic (games are unpacked while saving, so up to 4x),
    // and clearly more than any other app.
    let mut by_disk: Vec<_> = apps.iter().collect();
    by_disk.sort_by(|a, b| b.2.total_cmp(&a.2));
    let next = by_disk.get(1).map_or(0.0, |a| a.2);
    match by_disk.first() {
        Some(a) if a.2 >= total * 0.5 && a.2 <= total * 4.0 && a.2 >= next * 2.0 => Who::Likely(a.0.clone()),
        _ => Who::Unclear,
    }
}

fn median(mut v: Vec<i32>) -> i32 {
    v.sort_unstable();
    v[v.len() / 2]
}

/// The usual ping (before) and the ping now, when there's enough to tell.
fn pings() -> Option<(i32, i32)> {
    let every = CONFIG.lock().unwrap().interval_s as u64;
    let h = HISTORY.lock().unwrap();
    let part = |from: u64, to: u64| -> Vec<i32> {
        h.iter().filter(|(t, ms)| *ms >= 0 && (from..=to).contains(&t.elapsed().as_secs())).map(|(_, ms)| *ms).collect()
    };
    let (before, now) = (part(BEFORE_S.0, BEFORE_S.1), part(0, NOW_S.max(every * 4)));
    (before.len() >= 10 && now.len() >= 3).then(|| (median(before), median(now)))
}

/// Average bytes per second now, (down, up).
fn traffic() -> Option<(f64, f64)> {
    let h = TRAFFIC.lock().unwrap();
    let (mut n, mut down, mut up) = (0u32, 0.0, 0.0);
    for (_, u, d) in h.iter().rev().take_while(|(t, _, _)| t.elapsed().as_secs() <= NOW_S) {
        n += 1;
        down += *d as f64;
        up += *u as f64;
    }
    (n >= 3).then(|| (down / n as f64, up / n as f64))
}

struct Io {
    name: String,
    bytes: u64,
}

/// What the online apps have written (or read, for an upload) so far, per process. All of an
/// app's processes: in a browser, one is online and another saves the file.
unsafe fn programs(names: &mut HashMap<String, String>, upload: bool) -> HashMap<u32, Io> {
    let online: HashSet<String> = apps::connections()
        .iter()
        .map(|c| c.pid)
        .collect::<HashSet<u32>>()
        .into_iter()
        .filter(|&p| p != std::process::id() && p != 0)
        .filter_map(|p| apps::exe_path(p))
        .filter(|p| !leak::is_vpn_app(p))
        .collect();
    let mut pids = [0u32; 4096];
    let mut size = 0u32;
    K32EnumProcesses(pids.as_mut_ptr(), size_of_val(&pids) as u32, &mut size);
    let mut list = HashMap::new();
    for &pid in &pids[..size as usize / 4] {
        let Some(path) = apps::exe_path(pid).filter(|p| online.contains(p)) else { continue };
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            continue;
        }
        let mut io: IO_COUNTERS = zeroed();
        let ok = GetProcessIoCounters(h, &mut io) != 0;
        CloseHandle(h);
        if ok {
            let name = names.entry(path.clone()).or_insert_with(|| apps::display_name(&path)).clone();
            list.insert(pid, Io { name, bytes: if upload { io.ReadTransferCount } else { io.WriteTransferCount } });
        }
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_clear_jumps() {
        assert!(jumped(40, 210));
        assert!(jumped(140, 215));
        assert!(!jumped(10, 45)); // more than double, but still fine
        assert!(!jumped(150, 200)); // a wobble on a far server
    }

    #[test]
    fn one_burst_does_not_count() {
        let look = |a: f64, b: f64| Look { secs: 2.0, apps: HashMap::from([("A".to_string(), (0.0, a)), ("B".to_string(), (0.0, b))]) };
        let looks = VecDeque::from([look(2000.0, 0.0), look(2000.0, 90000.0), look(2000.0, 0.0), look(2000.0, 0.0)]);
        assert_eq!(pick(&rates(&looks), 1000.0), Who::Likely("A".into()));
    }

    #[test]
    fn names_an_app_only_when_it_fits() {
        let app = |n: &str, exact: f64, disk: f64| (n.to_string(), exact, disk);
        let likely = |n: &str| Who::Likely(n.into());
        assert_eq!(pick(&[app("A", 0.0, 900.0), app("B", 0.0, 20.0)], 1000.0), likely("A"));
        assert_eq!(pick(&[app("A", 0.0, 1900.0)], 1000.0), likely("A")); // unpacks while saving
        assert_eq!(pick(&[app("A", 0.0, 900.0), app("B", 0.0, 800.0)], 1000.0), Who::Unclear);
        assert_eq!(pick(&[app("A", 0.0, 90000.0)], 1000.0), Who::Unclear); // busy with something else
        assert_eq!(pick(&[app("A", 0.0, 100.0)], 1000.0), Who::Unclear);
        assert_eq!(pick(&[], 1000.0), Who::Unclear);
        // Real byte counts win.
        assert_eq!(pick(&[app("A", 0.0, 900.0), app("B", 700.0, 0.0)], 1000.0), Who::Sure("B".into()));
    }
}
