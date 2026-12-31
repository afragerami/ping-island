// Data used: since the PC started (Windows' own adapter counters), and today /
// this month, which the widget adds up itself and saves in pingisland-usage.ini
// so they survive restarts. Only real Wi-Fi / Ethernet adapters are counted
// (see total_bytes), so VPN traffic isn't counted twice.
//
// Traffic while the widget wasn't running is caught up at start: Windows'
// counters run from when the PC started, and the file remembers how far into
// them we had already counted for this start.

use super::*;
use windows_sys::Win32::System::SystemInformation::{GetLocalTime, GetTickCount64};

pub struct Usage {
    pub day: (u16, u16, u16), // year, month, day the "today" counts belong to
    pub day_down: u64,
    pub day_up: u64,
    days: Vec<Day>, // each day's data, oldest first, for the month (which may start on any day)
    told: (i64, u32, u32), // the limit card shown last: month it was about (first day), percent, limit
    ping_sum: u64, // today's successful pings: sum of ms and count, for the day's average
    ping_n: u64,
    // The last finished day, for the daily summary card.
    pub prev_day: (u16, u16, u16),
    pub prev_down: u64,
    pub prev_up: u64,
    pub prev_ping: Option<u32>, // average ms
    week: u64, // number of the week (Monday to Sunday) we're in, for the weekly summary
    boot: u64,          // when the PC started (seconds since 1970), to tell one start from the next
    counted_down: u64,  // how far into Windows' counters we have counted for that start
    counted_up: u64,
}

/// One day's data on one network. Days are counted from 1970.
#[derive(Clone, PartialEq, Debug)]
struct Day {
    day: i64,
    net: String, // the network's name; empty when it isn't known
    down: u64,
    up: u64,
}
const KEEP_DAYS: i64 = 70;

pub static USAGE: Mutex<Usage> = Mutex::new(Usage {
    day: (0, 0, 0),
    day_down: 0,
    day_up: 0,
    days: Vec::new(),
    told: (0, 0, 0),
    ping_sum: 0,
    ping_n: 0,
    prev_day: (0, 0, 0),
    prev_down: 0,
    prev_up: 0,
    prev_ping: None,
    week: 0,
    boot: 0,
    counted_down: 0,
    counted_up: 0,
});
pub static SINCE_START_DOWN: AtomicU64 = AtomicU64::new(0);
pub static SINCE_START_UP: AtomicU64 = AtomicU64::new(0);
static SUMMARY_DUE: AtomicBool = AtomicBool::new(false); // a day just ended: show its summary card

static WEEK_DUE: AtomicBool = AtomicBool::new(false); // likewise a week

/// Weeks counted from 1970, local time, starting on Mondays (1970 began on a Thursday).
fn this_week() -> u64 {
    use windows_sys::Win32::System::Time::SystemTimeToFileTime;
    unsafe {
        let (mut t, mut ft) = (zeroed::<SYSTEMTIME>(), zeroed::<FILETIME>());
        GetLocalTime(&mut t);
        SystemTimeToFileTime(&t, &mut ft);
        let secs = ((ft.dwHighDateTime as u64) << 32 | ft.dwLowDateTime as u64) / 10_000_000;
        (secs.saturating_sub(11_644_473_600) / 86400 + 3) / 7
    }
}

/// True once after a new week started.
pub fn take_week() -> bool {
    WEEK_DUE.swap(false, Relaxed)
}

/// Today, counted from 1970.
pub fn today_no() -> i64 {
    day_no(today())
}
fn today() -> (u16, u16, u16) {
    let mut t = unsafe { zeroed() };
    unsafe { GetLocalTime(&mut t) };
    (t.wYear, t.wMonth, t.wDay)
}

// ---- Dates ----
fn day_no((y, m, d): (u16, u16, u16)) -> i64 {
    // Years start in March here, so the leap day comes last.
    let (y, m) = if m <= 2 { (y as i64 - 1, m as i64 + 9) } else { (y as i64, m as i64 - 3) };
    365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) + (153 * m + 2) / 5 + d as i64 - 1 - 719_468
}
fn date(day: i64) -> (u16, u16, u16) {
    let z = day + 719_468;
    let mut y = (z * 400 + 200).div_euclid(146_097) + 1;
    while 365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) > z {
        y -= 1;
    }
    let d = z - (365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400));
    let m = (5 * d + 2) / 153;
    let (year, month) = if m >= 10 { (y + 1, m - 9) } else { (y, m + 3) };
    (year as u16, month as u16, (d - (153 * m + 2) / 5 + 1) as u16)
}
/// The day the month around `day` started, when months start on the `starts`th. (In a
/// month without that day: on its last.)
fn month_start(day: i64, starts: u32) -> i64 {
    let (y, m, _) = date(day);
    let in_month = |y: u16, m: u16| {
        let next = if m == 12 { (y + 1, 1, 1) } else { (y, m + 1, 1) };
        (day_no((y, m, 1)) + starts as i64 - 1).min(day_no(next) - 1)
    };
    let this = in_month(y, m);
    if day >= this { this } else if m == 1 { in_month(y - 1, 12) } else { in_month(y, m - 1) }
}
fn next_start(day: i64, starts: u32) -> i64 {
    (day + 1..).find(|&n| month_start(n, starts) == n).unwrap()
}
/// "Jan 15"
fn short(day: i64) -> String {
    let (_, m, d) = date(day);
    format!("{} {d}", MONTHS[m as usize - 1])
}
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

fn note(days: &mut Vec<Day>, day: i64, net: &str, down: u64, up: u64) {
    if down == 0 && up == 0 {
        return;
    }
    match days.iter_mut().rev().find(|d| d.day == day && d.net == net) {
        Some(d) => (d.down, d.up) = (d.down + down, d.up + up),
        None => {
            days.push(Day { day, net: net.into(), down, up });
            days.sort_by_key(|d| d.day);
        }
    }
}
/// Up to and including `to`: a day after today comes from a clock that was wrong once.
fn sum(days: &[Day], from: i64, to: i64) -> (u64, u64) {
    days.iter().filter(|d| (from..=to).contains(&d.day)).fold((0, 0), |t, d| (t.0 + d.down, t.1 + d.up))
}

/// Data per network from that day to the other, the most used first; unknown ones together at the end.
fn per_network(days: &[Day], from: i64, to: i64) -> Vec<(String, u64, u64)> {
    let mut list: Vec<(String, u64, u64)> = Vec::new();
    for d in days.iter().filter(|d| (from..=to).contains(&d.day)) {
        match list.iter_mut().find(|n| n.0 == d.net) {
            Some(n) => (n.1, n.2) = (n.1 + d.down, n.2 + d.up),
            None => list.push((d.net.clone(), d.down, d.up)),
        }
    }
    list.sort_by_key(|n| (n.0.is_empty(), std::cmp::Reverse(n.1 + n.2)));
    list
}
/// The networks used this month, for settings. Empty until one is known by name.
pub fn networks() -> Vec<(String, u64, u64)> {
    let starts = CONFIG.lock().unwrap().month_day;
    let day = day_no(today());
    let list = per_network(&USAGE.lock().unwrap().days, month_start(day, starts), day);
    if list.first().is_some_and(|n| !n.0.is_empty()) { list } else { Vec::new() }
}
/// Card `n` of them: (title, line).
pub fn network_card(n: usize) -> (String, String) {
    let Some((net, down, up)) = networks().into_iter().nth(n) else { return Default::default() };
    let title = if net.is_empty() { "Not known on which network".into() } else { format!("On {net}") };
    (title, line(down, up))
}

/// Data used since the month started: (down, up).
pub fn month() -> (u64, u64) {
    let starts = CONFIG.lock().unwrap().month_day;
    let day = day_no(today());
    sum(&USAGE.lock().unwrap().days, month_start(day, starts), day)
}
/// "This month", or "Since Dec 15" when it doesn't start on the 1st.
pub fn month_title() -> String {
    let starts = CONFIG.lock().unwrap().month_day;
    if starts == 1 { "This month".into() } else { format!("Since {}", short(month_start(day_no(today()), starts))) }
}

// ---- The monthly limit ----
/// "500", "1.5" or "1,5" (GB) as millions of bytes; empty is no limit.
pub fn parse_limit(text: &str) -> Option<u32> {
    let t = text.trim().to_lowercase().replace(',', ".");
    let t = t.trim_end_matches("gb").trim();
    if t.is_empty() {
        return Some(0);
    }
    t.parse::<f64>().ok().filter(|gb| (0.0..=1_000_000.0).contains(gb)).map(|gb| (gb * 1000.0).round() as u32)
}
pub fn limit_gb(mb: u32) -> String {
    if mb == 0 { String::new() } else { format!("{}", mb as f64 / 1000.0) }
}
fn percent(used: u64, limit_mb: u32) -> u32 {
    (used as f64 / (limit_mb as f64 * 1e6) * 100.0).min(9999.0) as u32
}
fn level(percent: u32) -> u32 {
    match percent {
        100.. => 100,
        80.. => 80,
        _ => 0,
    }
}
fn in_days(n: i64) -> String {
    if n == 1 { "tomorrow".into() } else { format!("in {n} days") }
}

/// For settings: "82% of 500 GB  ·  starts again on Jan 15, in 16 days"
pub fn limit_text() -> String {
    let (limit, starts) = { let c = CONFIG.lock().unwrap(); (c.limit_mb, c.month_day) };
    let (down, up) = month();
    let day = day_no(today());
    let next = next_start(day, starts);
    format!("{}% of {} GB  \u{00B7}  starts again on {}, {}", percent(down + up, limit.max(1)), limit_gb(limit), short(next), in_days(next - day))
}

/// The card at 80% and at 100% of the limit, each once a month.
pub fn limit_alert() -> Option<Alert> {
    let (limit, starts) = { let c = CONFIG.lock().unwrap(); (c.limit_mb, c.month_day) };
    if limit == 0 {
        return None;
    }
    let day = day_no(today());
    let start = month_start(day, starts);
    let mut u = USAGE.lock().unwrap();
    let (down, up) = sum(&u.days, start, day);
    let used = percent(down + up, limit);
    let now = (start, level(used), limit);
    if !worth_telling(u.told, now) {
        return None;
    }
    u.told = now;
    let next = in_days(next_start(day, starts) - day);
    let (title, color) = if now.1 == 100 { ("Data limit reached", BAD) } else { ("Data is running low", SLOW) };
    let text = format!("{used}% of {} GB used. Starts again {next}.", limit_gb(limit));
    Some(Alert { title: title.into(), text, color, button: Some("Details"), sticky: false, lasting: false, step: 0, app: None })
}
fn worth_telling(told: (i64, u32, u32), now: (i64, u32, u32)) -> bool {
    let before = if (told.0, told.2) == (now.0, now.2) { told.1 } else { 0 };
    now.1 > before
}

fn path() -> std::path::PathBuf {

    files::path("pingisland-usage.ini")
}

/// Starts a new day / month when the date has moved on.
fn roll(u: &mut Usage) {
    let d = today();
    if u.day != d {
        if u.day.0 != 0 {
            // The day that ended becomes "yesterday" for the summary card.
            u.prev_day = u.day;
            u.prev_down = u.day_down;
            u.prev_up = u.day_up;
            u.prev_ping = (u.ping_n > 0).then(|| (u.ping_sum / u.ping_n) as u32);
            SUMMARY_DUE.store(true, Relaxed);
        }
        u.day = d;
        u.day_down = 0;
        u.day_up = 0;
        u.ping_sum = 0;
        u.ping_n = 0;
    }
    let week = this_week();
    if u.week != week {
        if u.week != 0 {
            WEEK_DUE.store(true, Relaxed);
        }
        u.week = week;
    }
    let old = day_no(d) - KEEP_DAYS;
    u.days.retain(|x| x.day > old);
}

pub fn load() {
    let mut u = USAGE.lock().unwrap();
    let mut month = ((0, 0), 0, 0); // versions before 1.0.12 only kept the month's sum
    if let Ok(text) = std::fs::read_to_string(path()) {
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let nums: Vec<u16> = v.trim().split('-').filter_map(|n| n.parse().ok()).collect();
            let n: u64 = v.trim().parse().unwrap_or(0);
            match k.trim() {
                "day" if nums.len() == 3 => u.day = (nums[0], nums[1], nums[2]),
                "day_down" => u.day_down = n,
                "day_up" => u.day_up = n,
                "month" if nums.len() == 2 => month.0 = (nums[0], nums[1]),
                "month_down" => month.1 = n,
                "month_up" => month.2 = n,
                "used" => {
                    if let Some((day, net, down, up)) = parse_used(v) {
                        note(&mut u.days, day, net, down, up);
                    }
                }
                "limit_told" => {
                    if let [start, percent, limit] = numbers(v)[..] {
                        u.told = (start as i64, percent as u32, limit as u32);
                    }
                }
                "ping_sum" => u.ping_sum = n,
                "ping_n" => u.ping_n = n,
                "prev_day" if nums.len() == 3 => u.prev_day = (nums[0], nums[1], nums[2]),
                "prev_down" => u.prev_down = n,
                "prev_up" => u.prev_up = n,
                "prev_ping" => u.prev_ping = v.trim().parse().ok(),
                "week" => u.week = n,
                "boot" => u.boot = n,
                "counted_down" => u.counted_down = n,
                "counted_up" => u.counted_up = n,
                _ => {}
            }
        }
    }
    if u.days.is_empty() && u.day.0 != 0 {
        u.days = from_month(month, (u.day, u.day_down, u.day_up));
    }
    roll(&mut u);
}

/// "20817 2000 300 HomeWiFi" (the name can have spaces, or be missing)
fn parse_used(v: &str) -> Option<(i64, &str, u64, u64)> {
    let mut p = v.splitn(4, ' ');
    let mut n = || p.next()?.trim().parse::<u64>().ok();
    let (day, down, up) = (n()?, n()?, n()?);
    Some((day as i64, p.next().unwrap_or("").trim(), down, up))
}

fn numbers(v: &str) -> Vec<u64> {
    v.split_whitespace().filter_map(|n| n.parse().ok()).collect()
}

/// The days made from an older version's sums: the last day it ran, and the rest of that
/// month on the 1st, as it doesn't say when that was.
fn from_month((month, down, up): ((u16, u16), u64, u64), (day, day_down, day_up): ((u16, u16, u16), u64, u64)) -> Vec<Day> {
    let mut days = Vec::new();
    if month == (day.0, day.1) {
        note(&mut days, day_no((day.0, day.1, 1)), "", down.saturating_sub(day_down), up.saturating_sub(day_up));
    }
    note(&mut days, day_no(day), "", day_down, day_up);
    days
}

fn uptime_s() -> u64 {
    (unsafe { GetTickCount64() }) / 1000
}

/// Seconds since local midnight.
fn since_midnight() -> u64 {
    let mut t = unsafe { zeroed::<SYSTEMTIME>() };
    unsafe { GetLocalTime(&mut t) };
    t.wHour as u64 * 3600 + t.wMinute as u64 * 60 + t.wSecond as u64
}

/// The day for what was used while the widget wasn't running: the one it surely belongs
/// to, or else the nearest one known. That's the last day it `ran` since the PC started,
/// or the day the PC started.
fn missed_day(uptime: u64, midnight: u64, ran: Option<i64>, today: i64) -> i64 {
    let started = today - uptime.saturating_sub(midnight).div_ceil(86400) as i64;
    ran.unwrap_or(started).clamp(started, today)
}

/// At start: adds what Windows counted while the widget wasn't running.
/// `down`/`up` are Windows' counters now (bytes since the PC started).
pub fn catch_up(down: u64, up: u64) {
    let mut u = USAGE.lock().unwrap();
    let ran = u.day; // the last day it ran
    roll(&mut u);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let uptime = uptime_s();
    let boot = now.saturating_sub(uptime);
    let same_start = u.boot != 0 && boot.abs_diff(u.boot) < 120;
    let (missed_down, missed_up) = if same_start {
        // Same PC start: just the part we hadn't counted yet.
        (down.saturating_sub(u.counted_down), up.saturating_sub(u.counted_up))
    } else if u.boot == 0 {
        // First run of this version: today's counts so far are already part of the counters.
        (down.saturating_sub(u.day_down), up.saturating_sub(u.day_up))
    } else {
        // New PC start: everything since the start is new.
        (down, up)
    };
    let today = day_no(u.day);
    let ran = if same_start && ran.0 != 0 { Some(day_no(ran)) } else { None };
    let day = missed_day(uptime, since_midnight(), ran, today);
    if day == today {
        u.day_down += missed_down;
        u.day_up += missed_up;
    }
    note(&mut u.days, day, "", missed_down, missed_up);
    u.boot = boot;
    u.counted_down = down;
    u.counted_up = up;
}

/// Adds the bytes moved in the last moment on this network; `down`/`up` are Windows'
/// counters now.
pub fn add(net: &str, down_delta: u64, up_delta: u64, down: u64, up: u64) {
    let mut u = USAGE.lock().unwrap();
    roll(&mut u);
    u.day_down += down_delta;
    u.day_up += up_delta;
    let today = day_no(u.day);
    note(&mut u.days, today, net, down_delta, up_delta);
    u.counted_down = down;
    u.counted_up = up;
}

pub fn save() {
    let u = USAGE.lock().unwrap();
    // (The calendar month's sum is only for going back to an older version.)
    let (month_down, month_up) = sum(&u.days, month_start(day_no(u.day), 1), day_no(u.day));
    let mut text = format!(
        "day={}-{:02}-{:02}\nday_down={}\nday_up={}\nmonth={}-{:02}\nmonth_down={}\nmonth_up={}\nping_sum={}\nping_n={}\nprev_day={}-{:02}-{:02}\nprev_down={}\nprev_up={}\nprev_ping={}\nweek={}\nboot={}\ncounted_down={}\ncounted_up={}\n",
        u.day.0, u.day.1, u.day.2, u.day_down, u.day_up, u.day.0, u.day.1, month_down, month_up,
        u.ping_sum, u.ping_n, u.prev_day.0, u.prev_day.1, u.prev_day.2, u.prev_down, u.prev_up,
        u.prev_ping.map_or(String::new(), |p| p.to_string()), u.week, u.boot, u.counted_down, u.counted_up
    );
    text += &format!("limit_told={} {} {}\n", u.told.0, u.told.1, u.told.2);
    for d in &u.days {
        text += &format!("used={} {} {} {}\n", d.day, d.down, d.up, d.net);
    }
    let _ = std::fs::write(path(), text);
}

/// A successful ping, for today's average.
pub fn ping(ms: i32) {
    if ms >= 0 {
        let mut u = USAGE.lock().unwrap();
        roll(&mut u);
        u.ping_sum += ms as u64;
        u.ping_n += 1;
    }
}

/// The summary card of the day that just ended, once: (title, text).
/// "Yesterday" / "No outages · 1.42 GB used · avg ping 48 ms"
pub fn take_summary() -> Option<(String, String)> {
    if !SUMMARY_DUE.swap(false, Relaxed) {
        return None;
    }
    let (date, used, ping) = {
        let u = USAGE.lock().unwrap();
        (u.prev_day, u.prev_down + u.prev_up, u.prev_ping)
    };
    let day = format!("{}-{:02}-{:02}", date.0, date.1, date.2);
    // Outages that started that day (local time), and how long they lasted in all.
    let now = outage::now();
    let (count, secs) = outage::EVENTS
        .lock()
        .unwrap()
        .iter()
        .filter(|e| outage::stamp(e.start).starts_with(&day))
        .fold((0, 0), |(n, s), e| (n + 1, s + e.end.unwrap_or(now).saturating_sub(e.start)));
    let outages = match count {
        0 => "No outages".to_string(),
        1 => format!("1 outage ({})", outage::duration(secs)),
        n => format!("{n} outages ({})", outage::duration(secs)),
    };
    let mut text = format!("{outages}  \u{00B7}  {} used", size(used));
    if let Some(p) = ping {
        text += &format!("  \u{00B7}  avg ping {p} ms");
    }
    let yesterday = outage::stamp(now.saturating_sub(86400));
    let title = if yesterday.starts_with(&day) {
        "Yesterday".to_string()
    } else {
        format!("{} {}", MONTHS[(date.1 as usize).clamp(1, 12) - 1], date.2)
    };
    Some((title, text))
}

/// 820 KB, 350 MB, 1.42 GB.
pub fn size(bytes: u64) -> String {
    let kb = bytes as f64 / 1024.0;
    let mb = kb / 1024.0;
    let gb = mb / 1024.0;
    if gb >= 1.0 {
        format!("{gb:.2} GB")
    } else if mb >= 1.0 {
        format!("{mb:.0} MB")
    } else {
        format!("{kb:.0} KB")
    }
}

/// "↓ 1.31 GB down  ·  ↑ 90 MB up  ·  1.40 GB total" (the island shows the total)
pub fn line(down: u64, up: u64) -> String {
    format!(
        "\u{2193} {} down  \u{00B7}  \u{2191} {} up  \u{00B7}  {} total",
        size(down),
        size(up),
        size(down + up)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missed_data_goes_to_the_right_day() {
        let (hour, noon) = (3600, 12 * 3600);
        assert_eq!(missed_day(hour, noon, None, 100), 100); // the PC started today
        assert_eq!(missed_day(30 * hour, noon, None, 100), 99); // started yesterday, first run
        assert_eq!(missed_day(30 * hour, noon, Some(100), 100), 100); // ... and it ran today already
        assert_eq!(missed_day(80 * hour, noon, Some(98), 100), 98);
        assert_eq!(missed_day(30 * hour, noon, Some(400), 100), 100); // the clock was wrong then
    }

    #[test]
    fn days_to_come_dont_count() {
        let mut days = Vec::new();
        for (day, down) in [(9, 5), (10, 7), (70, 1000)] {
            note(&mut days, day, "Home", down, 0);
        }
        assert_eq!(sum(&days, 1, 10), (12, 0));
        assert_eq!(per_network(&days, 1, 10), [("Home".to_string(), 12, 0)]);
    }

    #[test]
    fn dates_both_ways() {
        assert_eq!(day_no((1970, 1, 1)), 0);
        assert_eq!(day_no((2026, 12, 30)), 20_817);
        for n in (0..60_000).step_by(1) {
            assert_eq!(day_no(date(n)), n);
        }
        assert_eq!(date(day_no((2028, 2, 29)) + 1), (2028, 3, 1));
    }

    #[test]
    fn months_that_start_on_any_day() {
        let start = |d, starts| date(month_start(day_no(d), starts));
        assert_eq!(start((2026, 12, 30), 1), (2026, 12, 1));
        assert_eq!(start((2026, 12, 14), 15), (2026, 11, 15));
        assert_eq!(start((2026, 12, 15), 15), (2026, 12, 15));
        assert_eq!(start((2027, 1, 3), 15), (2026, 12, 15));
        // February has no 31st: that month starts on its last day.
        assert_eq!(start((2027, 2, 28), 31), (2027, 2, 28));
        assert_eq!(start((2027, 3, 5), 31), (2027, 2, 28));
        assert_eq!(date(next_start(day_no((2027, 1, 31)), 31)), (2027, 2, 28));
        assert_eq!(date(next_start(day_no((2026, 12, 30)), 1)), (2027, 1, 1));
    }

    #[test]
    fn limit_as_typed() {
        assert_eq!(parse_limit("500"), Some(500_000));
        assert_eq!(parse_limit(" 1,5 GB "), Some(1500));
        assert_eq!(parse_limit(""), Some(0));
        assert_eq!(parse_limit("lots"), None);
        assert_eq!(parse_limit("-5"), None);
        assert_eq!((limit_gb(1500), limit_gb(500_000), limit_gb(0)), ("1.5".into(), "500".into(), "".into()));
    }

    #[test]
    fn each_card_once_a_month() {
        assert_eq!((level(79), level(80), level(99), level(100)), (0, 80, 80, 100));
        assert_eq!((percent(400_000_000_000, 500_000), percent(1, 500_000)), (80, 0));
        assert!(!worth_telling((0, 0, 0), (5, 0, 500)));
        assert!(worth_telling((0, 0, 0), (5, 80, 500)));
        assert!(!worth_telling((5, 80, 500), (5, 80, 500)));
        assert!(worth_telling((5, 80, 500), (5, 100, 500)));
        assert!(!worth_telling((5, 100, 500), (5, 100, 500)));
        assert!(worth_telling((5, 100, 500), (35, 80, 500))); // the next month
        assert!(worth_telling((5, 100, 500), (5, 80, 600))); // another limit
    }

    #[test]
    fn each_network_apart() {
        assert_eq!(parse_used("9 200 30 My Home 5"), Some((9, "My Home 5", 200, 30)));
        assert_eq!(parse_used("9 200 30"), Some((9, "", 200, 30))); // from 1.0.12
        assert_eq!(parse_used("9 200"), None);
        let mut days = Vec::new();
        for (day, net, down) in [(1, "Home", 900), (5, "Home", 10), (5, "Cafe", 30), (5, "", 99), (6, "Home", 5), (6, "Cafe", 0)] {
            note(&mut days, day, net, down, 0);
        }
        let list = per_network(&days, 5, 6);
        assert_eq!(list, vec![("Cafe".into(), 30, 0), ("Home".into(), 15, 0), ("".into(), 99, 0)]);
        assert_eq!(sum(&days, 5, 6), (144, 0));
    }

    #[test]
    fn older_versions_month_is_kept() {
        let days = from_month(((2026, 12), 900, 90), ((2026, 12, 30), 100, 10));
        assert_eq!(sum(&days, day_no((2026, 12, 1)), day_no((2026, 12, 31))), (900, 90));
        assert_eq!(sum(&days, day_no((2026, 12, 30)), day_no((2026, 12, 31))), (100, 10));
        // On the 1st both are the same day.
        let days = from_month(((2026, 12), 100, 10), ((2026, 12, 1), 100, 10));
        assert_eq!((days.len(), sum(&days, 0, i64::MAX)), (1, (100, 10)));
    }
}
