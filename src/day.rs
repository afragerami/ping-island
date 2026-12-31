// The last week of pings to the main server, in five-minute slots: the island's
// 24-hour graph, the cards in settings, the weekly summary and the report come from here. Kept in
// pingisland-day.txt, so it survives restarts.

use super::*;

const SLOT_S: u64 = 300;
const SLOTS: u64 = 24 * 3600 / SLOT_S; // in a day
const KEEP: u64 = 7 * SLOTS;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Slot {
    at: u64, // unix time / SLOT_S
    sum: u64,
    ok: u32,
    lost: u32,
}

impl Slot {
    pub fn start(&self) -> u64 {
        self.at * SLOT_S
    }
}

static DAY: Mutex<VecDeque<Slot>> = Mutex::new(VecDeque::new()); // oldest first

/// Pings added together: average (None if none came back) and lost, of how many.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Sum {
    sum: u64,
    ok: u32,
    lost: u32,
}
impl Sum {
    fn add(&mut self, s: &Slot) {
        self.sum += s.sum;
        self.ok += s.ok;
        self.lost += s.lost;
    }
    pub fn avg(&self) -> Option<i32> {
        (self.ok > 0).then(|| (self.sum / self.ok as u64) as i32)
    }
    pub fn loss(&self) -> u32 {
        self.lost * 100 / (self.ok + self.lost).max(1)
    }
    pub fn empty(&self) -> bool {
        self.ok + self.lost == 0
    }
}

fn path() -> std::path::PathBuf {
    files::path("pingisland-day.txt")
}

pub fn load() {
    let Ok(text) = files::read(&path()) else { return };
    let mut list: VecDeque<Slot> = text
        .lines()
        .filter_map(|l| {
            let f: Vec<u64> = l.split_whitespace().filter_map(|n| n.parse().ok()).collect();
            (f.len() == 4).then(|| Slot { at: f[0], sum: f[1], ok: f[2] as u32, lost: f[3] as u32 })
        })
        .collect();
    trim(&mut list, outage::now() / SLOT_S);
    *DAY.lock().unwrap() = list;
}

pub fn save() {
    let text: String = DAY.lock().unwrap().iter().map(|s| format!("{} {} {} {}\n", s.at, s.sum, s.ok, s.lost)).collect();
    let _ = files::write(&path(), text);
}

/// Drops slots older than a week (and any "from the future" after a clock change).
fn trim(list: &mut VecDeque<Slot>, now: u64) {
    list.retain(|s| s.at <= now && now - s.at < KEEP);
}

/// A ping to the main server: ms, or -1 for no reply.
pub fn add(ms: i32) {
    let at = outage::now() / SLOT_S;
    let mut list = DAY.lock().unwrap();
    let fresh = list.back().is_none_or(|s| s.at != at);
    if fresh {
        trim(&mut list, at);
        list.push_back(Slot { at, sum: 0, ok: 0, lost: 0 });
    }
    let s = list.back_mut().unwrap();
    if ms >= 0 {
        s.sum += ms as u64;
        s.ok += 1;
    } else {
        s.lost += 1;
    }
    drop(list);
    if fresh {
        save();
    }
}

/// The day so far in `n` equal parts, oldest first, ending now.
pub fn parts(n: usize) -> Vec<Sum> {
    split(&DAY.lock().unwrap(), outage::now() / SLOT_S, n)
}

fn split(list: &VecDeque<Slot>, now: u64, n: usize) -> Vec<Sum> {
    let mut out = vec![Sum::default(); n];
    for s in list.iter().filter(|s| s.at <= now && now - s.at < SLOTS) {
        let i = (SLOTS - 1 - (now - s.at)) as usize * n / SLOTS as usize;
        out[i].add(s);
    }
    out
}

pub fn total() -> Sum {
    parts(1)[0]
}

/// The whole week in one.
pub fn week_total() -> Sum {
    let mut t = Sum::default();
    DAY.lock().unwrap().iter().for_each(|s| t.add(s));
    t
}

/// The hour of the day that was slowest over the week: (hour, average ms).
pub fn week_worst_hour() -> Option<(String, i32)> {
    let mut by = vec![Sum::default(); 24];
    for s in DAY.lock().unwrap().iter() {
        if let Ok(h) = outage::stamp(s.start())[11..13].parse::<usize>() {
            by[h.min(23)].add(s);
        }
    }
    // An hour needs some pings to count, and there must be a few hours to compare.
    let known: Vec<(usize, i32)> = by.iter().enumerate().filter(|(_, s)| s.ok >= 100).filter_map(|(h, s)| Some((h, s.avg()?))).collect();
    if known.len() < 3 {
        return None;
    }
    known.into_iter().max_by_key(|h| h.1).map(|(h, ms)| (format!("{h:02}:00"), ms))
}

/// By hour of the clock, oldest first: ("2026-12-26 20", sum).
pub fn hours(days: u64) -> Vec<(String, Sum)> {
    let from = (outage::now() / SLOT_S).saturating_sub(days * SLOTS);
    let mut out: Vec<(String, Sum)> = Vec::new();
    for s in DAY.lock().unwrap().iter().filter(|s| s.at > from) {
        let hour = outage::stamp(s.start())[..13].to_string();
        if out.last().is_none_or(|(h, _)| *h != hour) {
            out.push((hour, Sum::default()));
        }
        out.last_mut().unwrap().1.add(s);
    }
    out
}

/// The settings card's title: "Last 24 hours · slowest at 20:00 (310 ms)".
pub fn title() -> String {
    let hours: Vec<(String, i32)> = hours(1).into_iter().filter_map(|(h, s)| Some((h, s.avg()?))).collect();
    let mut t = "Last 24 hours".to_string();
    if hours.len() >= 3 {
        if let Some((h, ms)) = hours.iter().max_by_key(|h| h.1) {
            t += &format!("  \u{00B7}  slowest at {}:00 ({ms} ms)", &h[11..13]);
        }
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_slot_is_last_part_and_day_old_is_gone() {
        let s = |at| Slot { at, sum: 100, ok: 1, lost: 1 };
        let now = 10_000;
        let mut l: VecDeque<Slot> = [now - SLOTS, now - SLOTS + 1, now, now + 5].into_iter().map(s).collect();
        let p = split(&l, now, 90);
        assert!(!p[0].empty() && !p[89].empty());
        assert_eq!(p.iter().filter(|x| !x.empty()).count(), 2);
        assert_eq!((p[89].avg(), p[89].loss()), (Some(100), 50));
        l.push_front(s(now - KEEP));
        trim(&mut l, now);
        assert_eq!(l.len(), 3); // gone: over a week old, and from the future
    }
}
