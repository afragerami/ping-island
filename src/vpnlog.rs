// What the widget has seen of the VPN: how long it was connected, and how good each
// location was (ping, lost pings, speed tests), to compare them. Only listens in on the
// pings and speed tests that happen anyway. Kept in pingisland-vpn.txt.

use super::*;

const GAP_S: u64 = 120; // not seen connected for longer than this: a new connection
const FULL: u32 = 43_200; // pings kept per place (a day's worth); then old ones count half
const ENOUGH: u32 = 100; // pings before a place is ranked
const SAVE_EVERY_S: u64 = 60;
const HINT_AFTER_S: u64 = 300; // in one place this long before another is suggested
const HINT_KNOWN_S: u64 = 30 * 86400; // only places used in the last 30 days

/// What's compared: a location, over one protocol and one network (each can make
/// the same location better or worse).
#[derive(Clone, Default, PartialEq, Debug)]
pub struct At {
    pub vpn: String,
    pub name: String,  // "London, GB"
    pub proto: String, // "OpenVPN", empty if unknown
    pub net: String,   // Wi-Fi name, or "Ethernet"; empty if unknown
}

#[derive(Clone, Default, PartialEq, Debug)]
struct Place {
    at: At,
    sum: u64,
    ok: u32,
    lost: u32,
    down: f64, // speed tests added together, bits per second
    up: f64,
    tests: u32,
    last: u64, // unix time last used
}

impl Place {
    fn avg(&self) -> Option<i32> {
        (self.ok > 0).then(|| (self.sum / self.ok as u64) as i32)
    }
    fn loss(&self) -> f64 {
        self.lost as f64 * 100.0 / (self.ok + self.lost).max(1) as f64
    }
    /// Lower is better: the ping, and each percent of lost pings counts like 5 ms.
    /// None = too few pings to say.
    fn score(&self) -> Option<f64> {
        (self.ok + self.lost >= ENOUGH).then_some(())?;
        Some(self.avg()? as f64 + self.loss() * 5.0)
    }
}

#[derive(Default)]
struct Log {
    since: u64, // when this connection was first seen
    last: u64,  // ... and last seen (0 = not connected)
    days: Vec<(String, u64)>, // connected seconds per day ("2026-12-26"), oldest first
    places: Vec<Place>,
    saved: u64,
}

static LOG: Mutex<Log> = Mutex::new(Log { since: 0, last: 0, days: Vec::new(), places: Vec::new(), saved: 0 });

/// Pings since the location was last looked up. They're only counted once the next
/// lookup says it's still the same place, so a switch never mixes two places.
struct Pending {
    at: Option<At>,
    sum: u64,
    ok: u32,
    lost: u32,
}
static PENDING: Mutex<Pending> = Mutex::new(Pending { at: None, sum: 0, ok: 0, lost: 0 });

// ---- What happens ----
/// Every ping round: is the VPN connected?
pub fn tick(on: bool) {
    let mut log = LOG.lock().unwrap();
    let now = outage::now();
    let changed = count(&mut log, on, now, &outage::stamp(now)[..10], &outage::stamp(now.saturating_sub(6 * 86400))[..10]);
    if changed || now.saturating_sub(log.saved) >= SAVE_EVERY_S {
        write(&mut log);
    }
}

fn count(log: &mut Log, on: bool, now: u64, today: &str, oldest: &str) -> bool {
    let was = log.last;
    if !on {
        log.last = 0;
        return was != 0;
    }
    log.last = now;
    if was == 0 || now < was || now - was > GAP_S {
        log.since = now;
        return true;
    }
    if log.days.last().is_none_or(|d| d.0 != today) {
        log.days.push((today.to_string(), 0));
        log.days.retain(|d| d.0.as_str() >= oldest);
    }
    if let Some(d) = log.days.last_mut() {
        d.1 += now - was;
    }
    false
}

/// A ping to the main server (not during speed tests: those slow it on purpose).
pub fn ping(ms: i32) {
    let mut p = PENDING.lock().unwrap();
    if p.at.is_none() {
        return;
    }
    if ms >= 0 {
        p.sum += ms as u64;
        p.ok += 1;
    } else {
        p.lost += 1;
    }
}

/// The VPN went off or changed: we don't know where we are until the next lookup.
pub fn moved() {
    *PENDING.lock().unwrap() = Pending { at: None, sum: 0, ok: 0, lost: 0 };
}

/// A lookup says the VPN is at this place.
pub fn seen_at(at: At) {
    let at = Some(at);
    let was = std::mem::replace(&mut *PENDING.lock().unwrap(), Pending { at: at.clone(), sum: 0, ok: 0, lost: 0 });
    let mut log = LOG.lock().unwrap();
    let p = place_mut(&mut log, at.as_ref().unwrap());
    p.last = outage::now();
    if was.at == at {
        p.sum += was.sum;
        p.ok += was.ok;
        p.lost += was.lost;
        if p.ok + p.lost > FULL {
            (p.sum, p.ok, p.lost) = (p.sum / 2, p.ok / 2, p.lost / 2);
        }
    }
    let hint = faster(&log.places, at.as_ref().unwrap(), p_now(), outage::now());
    write(&mut log);
    let here = at != was.at;
    drop(log);
    suggest(hint, here);
}

/// The ping of the last minutes: the hint must be true now, not only on average.
fn p_now() -> Option<i32> {
    recent_avg(120)
}

/// A place on this network that is clearly better than `at`, as (place, its ping).
fn faster(places: &[Place], at: &At, now_ms: Option<i32>, now: u64) -> Option<(At, i32)> {
    let here = places.iter().find(|p| p.at == *at)?;
    let (mine, now_ms) = (here.score()?, now_ms?);
    let best = places
        .iter()
        .filter(|p| p.at.net == at.net && p.at != *at && now.saturating_sub(p.last) < HINT_KNOWN_S)
        .filter_map(|p| Some((p, p.score()?, p.avg()?)))
        .min_by(|a, b| a.1.total_cmp(&b.1))?;
    let (p, score, ms) = best;
    let better = |than: f64, it: f64| it <= than * 0.75 && than - it >= 30.0;
    (better(mine, score) && better(now_ms as f64, ms as f64)).then(|| (p.at.clone(), ms))
}

/// Shows the hint, once a day at most.
fn suggest(hint: Option<(At, i32)>, just_moved: bool) {
    static SINCE: Mutex<Option<Instant>> = Mutex::new(None);
    let long_enough = {
        let mut since = SINCE.lock().unwrap();
        if just_moved || since.is_none() {
            *since = Some(Instant::now());
        }
        since.is_some_and(|s| s.elapsed().as_secs() >= HINT_AFTER_S)
    };
    let (Some((to, ms)), true) = (hint, long_enough) else { return };
    let Some(now) = p_now() else { return };
    let today = outage::stamp(outage::now())[..10].to_string();
    {
        let mut cfg = CONFIG.lock().unwrap();
        if !cfg.alert_place || cfg.hint_day == today || speedtest::busy_within(180) {
            return;
        }
        cfg.hint_day = today;
        save_config(&cfg);
    }
    let here = VPN_LOC.lock().unwrap().as_ref().map(|l| l.place.clone()).unwrap_or_default();
    push_alert(hint_card(&to, ms, &here, now));
}

fn hint_card(to: &At, ms: i32, here: &str, now: i32) -> Alert {
    let town = |s: &str| s.split(',').next().unwrap_or(s).to_string();
    // The same place over another protocol (or VPN): then that's the difference to name.
    let proto = VPN_NAME.lock().unwrap().as_ref().and_then(|v| v.protocol).unwrap_or_default();
    let name = if to.name != here { town(&to.name) } else if to.proto != proto { to.proto.clone() } else { to.vpn.clone() };
    let title = format!("{name} is usually faster");
    Alert { title, text: format!("About {ms} ms with it, and {now} ms now."), color: VPN_ON, button: Some("Compare"), sticky: false, lasting: false, step: 0, app: None }
}

/// A finished speed test (bits per second).
pub fn speed(down: f64, up: f64) {
    let Some(at) = PENDING.lock().unwrap().at.clone() else { return };
    let mut log = LOG.lock().unwrap();
    let p = place_mut(&mut log, &at);
    p.down += down;
    p.up += up;
    p.tests += 1;
    write(&mut log);
}

fn place_mut<'a>(log: &'a mut Log, at: &At) -> &'a mut Place {
    // One saved before the protocol and network were noted becomes this one.
    let old = |p: &Place| p.at.vpn == at.vpn && p.at.name == at.name && p.at.proto.is_empty() && p.at.net.is_empty();
    let found = log.places.iter().position(|p| p.at == *at).or_else(|| log.places.iter().position(old));
    let i = found.unwrap_or_else(|| {
        log.places.push(Place::default());
        log.places.len() - 1
    });
    log.places[i].at = at.clone();
    &mut log.places[i]
}

// ---- Cards ----
/// "Connected for 3 h 12 min  ·  last 7 days: 41 h 5 min, dropped 3 times"
pub fn time_text() -> String {
    let now = outage::now();
    let week = now.saturating_sub(7 * 86400);
    let drops = outage::EVENTS
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e.kind == outage::Kind::Vpn && e.start >= week && !e.detail.contains("on purpose"))
        .count();
    let log = LOG.lock().unwrap();
    let mut t = if log.last != 0 && now.saturating_sub(log.last) <= GAP_S {
        format!("Connected for {}  \u{00B7}  ", outage::duration(log.last.saturating_sub(log.since)))
    } else {
        "Not connected  \u{00B7}  ".to_string()
    };
    let total: u64 = log.days.iter().map(|d| d.1).sum();
    t += &format!("last 7 days: {}, ", outage::duration(total));
    t += &match drops {
        0 => "no drops".to_string(),
        1 => "dropped once".to_string(),
        n => format!("dropped {n} times"),
    };
    t
}

/// The places, best first; those with too few pings last.
fn ranked() -> Vec<Place> {
    let mut list = LOG.lock().unwrap().places.clone();
    list.sort_by(|a, b| {
        let s = |p: &Place| p.score().unwrap_or(f64::MAX);
        s(a).total_cmp(&s(b)).then(b.last.cmp(&a.last))
    });
    list
}

pub fn places() -> usize {
    LOG.lock().unwrap().places.len()
}

/// Card 0 says which is best, the others are the places in order.
pub fn card(n: usize) -> (String, String) {
    let list = ranked();
    if n == 0 {
        let known = list.iter().filter(|p| p.score().is_some()).count();
        return match known {
            0 => ("Nothing to compare yet".into(), "Use a VPN location for a few minutes and it appears here".into()),
            1 => (format!("Only {} so far", list[0].at.name), "Switch to another location in your VPN to compare".into()),
            n => (format!("Best of {n}: {}", [&list[0].at.name, &list[0].at.proto, &list[0].at.net].into_iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join(", ")), "Judged by ping and lost pings, while you use each one".into()),
        };
    }
    let Some(p) = list.get(n - 1) else { return Default::default() };
    let here = PENDING.lock().unwrap().at.as_ref() == Some(&p.at);
    let when = if here { "In use now".to_string() } else { speedtest::when_text(&outage::stamp(p.last)) };
    // "London, GB · Windscribe · OpenVPN · HomeWiFi"
    let title = [&p.at.name, &p.at.vpn, &p.at.proto, &p.at.net].into_iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join("  \u{00B7}  ");
    let mut text = match (p.score(), p.avg()) {
        (Some(_), Some(ms)) => format!("{when}  \u{00B7}  ping {ms} ms  \u{00B7}  {:.1}% lost", p.loss()),
        _ => format!("{when}  \u{00B7}  still measuring the ping"),
    };
    if p.tests > 0 {
        let n = p.tests as f64;
        text += &format!("  \u{00B7}  \u{2193} {} \u{2191} {} Mbps", speedtest::mbps(p.down / n), speedtest::mbps(p.up / n));
    } else {
        text += "  \u{00B7}  no speed test yet";
    }
    (title, text)
}

/// For the report: VPN, place, protocol, network, ping, lost %, download, upload (Mbps), tests.
pub fn rows() -> Vec<[String; 9]> {
    ranked()
        .into_iter()
        .map(|p| {
            let speed = |v: f64| if p.tests > 0 { format!("{:.2}", v / p.tests as f64 / 1e6) } else { String::new() };
            [
                p.at.vpn.clone(),
                p.at.name.clone(),
                p.at.proto.clone(),
                p.at.net.clone(),
                p.avg().map_or(String::new(), |a| a.to_string()),
                format!("{:.1}", p.loss()),
                speed(p.down),
                speed(p.up),
                p.tests.to_string(),
            ]
        })
        .collect()
}

// ---- File ----
fn path() -> std::path::PathBuf {
    files::path("pingisland-vpn.txt")
}

pub fn save() {
    write(&mut LOG.lock().unwrap());
}

fn write(log: &mut Log) {
    log.saved = outage::now();
    let _ = std::fs::write(path(), text(log));
}

fn text(log: &Log) -> String {
    let mut t = format!("session\t{}\t{}\n", log.since, log.last);
    for (day, secs) in &log.days {
        t += &format!("day\t{day}\t{secs}\n");
    }
    for p in &log.places {
        t += &format!("place\t{}\t{}\t{}\t{}\t{}\t{:.0}\t{:.0}\t{}\t{}\t{}\t{}\n", p.at.vpn, p.at.name, p.sum, p.ok, p.lost, p.down, p.up, p.tests, p.last, p.at.proto, p.at.net);
    }
    t
}

fn parse(text: &str) -> Log {
    let mut log = Log::default();
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        let n = |i: usize| f.get(i).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        match (f[0], f.len()) {
            ("session", 3) => (log.since, log.last) = (n(1), n(2)),
            ("day", 3) => log.days.push((f[1].into(), n(2))),
            ("place", 10 | 12) => log.places.push(Place {
                at: At {
                    vpn: f[1].into(),
                    name: f[2].into(),
                    proto: f.get(10).copied().unwrap_or_default().into(),
                    net: f.get(11).copied().unwrap_or_default().into(),
                },
                sum: n(3),
                ok: n(4) as u32,
                lost: n(5) as u32,
                down: n(6) as f64,
                up: n(7) as f64,
                tests: n(8) as u32,
                last: n(9),
            }),
            _ => {}
        }
    }
    log
}

pub fn load() {
    if let Ok(t) = std::fs::read_to_string(path()) {
        *LOG.lock().unwrap() = parse(&t);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connected_time() {
        let mut l = Log::default();
        let mut at = |on, now| count(&mut l, on, now, "2026-12-26", "2026-12-20");
        assert!(at(true, 1000)); // connected
        assert!(!at(true, 1060));
        assert!(!at(true, 1100));
        assert!(at(true, 5000)); // the PC slept: a new connection, the gap isn't counted
        assert!(!at(true, 5010));
        assert!(at(false, 5012));
        assert_eq!((l.since, l.days.clone()), (5000, vec![("2026-12-26".to_string(), 110)]));
    }

    fn at(proto: &str) -> At {
        At { vpn: "W".into(), name: "London, GB".into(), proto: proto.into(), net: "Home".into() }
    }

    #[test]
    fn each_protocol_apart_and_old_lines_kept() {
        let mut l = parse("place\tW\tLondon, GB\t500\t5\t0\t0\t0\t0\t9\n");
        assert_eq!(place_mut(&mut l, &at("OpenVPN")).ok, 5); // the old line is taken over
        assert_eq!(place_mut(&mut l, &at("WireGuard")).ok, 0);
        assert_eq!(place_mut(&mut l, &at("OpenVPN")).ok, 5);
        assert_eq!(l.places.len(), 2);
    }

    #[test]
    fn suggests_only_what_is_clearly_faster() {
        let day = 86400;
        let p = |name: &str, net: &str, ms: u64, last: u64| Place {
            at: At { name: name.into(), net: net.into(), ..at("OpenVPN") },
            sum: ms * 200,
            ok: 200,
            last,
            ..Place::default()
        };
        let now = 100 * day;
        let list = [p("London, GB", "Home", 150, now), p("Frankfurt, DE", "Home", 90, now - day), p("Paris, FR", "Work", 20, now)];
        let hint = |list: &[Place], ms| faster(list, &list[0].at, Some(ms), now).map(|h| (h.0.name, h.1));
        assert_eq!(hint(&list, 150), Some(("Frankfurt, DE".into(), 90))); // Paris was on another network
        assert_eq!(hint(&list, 95), None); // it's fine right now
        assert_eq!(hint(&[list[0].clone(), p("Oslo, NO", "Home", 130, now)], 150), None); // hardly faster
        assert_eq!(hint(&[list[0].clone(), p("Oslo, NO", "Home", 60, now - 40 * day)], 150), None); // long ago
        let few = Place { ok: 20, sum: 20 * 60, ..list[1].clone() };
        assert_eq!(hint(&[list[0].clone(), few], 150), None); // hardly measured
    }

    #[test]
    fn file_and_score() {
        let p = |sum, ok, lost| Place { at: at("OpenVPN"), sum, ok, lost, down: 2e7, up: 1e7, tests: 1, last: 9 };
        let l = Log { since: 5, last: 6, days: vec![("2026-12-26".into(), 7)], places: vec![p(20_000, 200, 0)], saved: 0 };
        let back = parse(&text(&l));
        assert_eq!((back.since, back.last, &back.days, &back.places), (5, 6, &l.days, &l.places));
        assert_eq!(p(50, 5, 0).score(), None);
        // 100 ms with no loss beats 90 ms with 10% lost.
        assert!(p(20_000, 200, 0).score() < p(16_200, 180, 20).score());
    }
}
