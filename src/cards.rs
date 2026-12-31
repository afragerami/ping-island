// Which alert card is up, and which ones wait. One card at a time: the next comes
// when the one before is gone. A card that stays until clicked steps aside for the
// others and comes back after them. While the bar is hidden (a full-screen app)
// nothing is shown, and no card's time runs.

use super::*;

const NEWS_S: u64 = 60; // "Internet is back" and the like say nothing after this long

struct Waiting {
    al: Alert,
    since: Instant,
}
static WAITING: Mutex<Vec<Waiting>> = Mutex::new(Vec::new()); // oldest first

/// Still worth reading later: summaries, and what has a button or stays up. The
/// rest tells what just happened, and is in the outage history too.
fn lasting(al: &Alert) -> bool {
    al.sticky || al.button.is_some() || al.lasting
}

/// What a waiting card's button would do can be done, or over, by the time it's its turn.
fn still_true(al: &Alert) -> bool {
    match al.button {
        Some("Allow internet") => killswitch::blocking(),
        Some("Turn on") => !CONFIG.lock().unwrap().kill_switch,
        Some("Turn off") => CONFIG.lock().unwrap().kill_switch || killswitch::kept(),
        Some("Update now") => update::newer().is_some(),
        _ => true,
    }
}

/// Puts a card in line; it replaces a waiting one with the same title.
fn add(list: &mut Vec<Waiting>, al: Alert, now: Instant) {
    list.retain(|w| w.al.title != al.title);
    list.push(Waiting { al, since: now });
}

/// Takes the next card: the oldest of those that go by themselves, else the newest
/// of those that stay. Old news is dropped.
fn pick(list: &mut Vec<Waiting>, now: Instant) -> Option<Alert> {
    list.retain(|w| lasting(&w.al) || now.duration_since(w.since).as_secs() < NEWS_S);
    let i = list.iter().position(|w| !w.al.sticky).or(list.len().checked_sub(1))?;
    Some(list.remove(i).al)
}

/// New cards came in (WM_APP_ALERT).
pub unsafe fn arrived(hwnd: HWND) {
    let new = std::mem::take(&mut *ALERTS.lock().unwrap());
    if new.is_empty() {
        return;
    }
    for al in new {
        notify(hwnd, &al);
        add(&mut WAITING.lock().unwrap(), al, Instant::now());
    }
    next(hwnd);
}

/// Shows the next card, if it's its turn.
pub unsafe fn next(hwnd: HWND) {
    if IsWindowVisible(hwnd) == 0 || SHOWN_ALERT.lock().unwrap().as_ref().is_some_and(|al| !al.sticky) {
        return;
    }
    let mut list = WAITING.lock().unwrap();
    list.retain(|w| still_true(&w.al));
    let Some(al) = pick(&mut list, Instant::now()) else { return };
    // The one that's up stays until clicked: it comes back after this one.
    // (A welcome card comes back by itself.)
    if let Some(old) = SHOWN_ALERT.lock().unwrap().take().filter(|old| old.step == 0 && old.title != al.title) {
        add(&mut list, old, Instant::now());
    }
    drop(list);
    show_alert(hwnd, al);
}

/// The bar was hidden: the card on it waits for its return.
pub unsafe fn hold(hwnd: HWND) {
    let mut shown = SHOWN_ALERT.lock().unwrap();
    if shown.as_ref().is_some_and(|al| al.step == 0) {
        let al = shown.take().unwrap();
        drop(shown);
        WAITING.lock().unwrap().insert(0, Waiting { al, since: Instant::now() });
        clear(hwnd);
    }
}

/// The same as a Windows notification, for those who switched that on.
unsafe fn notify(hwnd: HWND, al: &Alert) {
    if !CONFIG.lock().unwrap().alert_windows {
        return;
    }
    let mut n = tray_data(hwnd);
    n.uFlags = NIF_INFO;
    n.dwInfoFlags = if al.color == GOOD { NIIF_INFO } else { NIIF_WARNING };
    let t: Vec<u16> = al.title.encode_utf16().take(63).collect();
    n.szInfoTitle[..t.len()].copy_from_slice(&t);
    let b: Vec<u16> = al.text.encode_utf16().take(255).collect();
    n.szInfo[..b.len()].copy_from_slice(&b);
    Shell_NotifyIconW(NIM_MODIFY, &n);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(title: &str, color: u32, sticky: bool) -> Alert {
        Alert { title: title.into(), text: String::new(), color, button: None, sticky, lasting: false, step: 0, app: None }
    }
    fn titles(list: &mut Vec<Waiting>, at: Instant) -> Vec<String> {
        std::iter::from_fn(|| pick(list, at)).map(|al| al.title).collect()
    }

    #[test]
    fn one_after_the_other() {
        let (mut list, t) = (Vec::new(), Instant::now());
        add(&mut list, card("Update", GOOD, true), t);
        add(&mut list, Alert { lasting: true, ..card("Yesterday", GOOD, false) }, t);
        add(&mut list, Alert { lasting: true, ..card("Your week", GOOD, false) }, t);
        add(&mut list, card("Blocked", BAD, true), t);
        assert_eq!(titles(&mut list, t), ["Yesterday", "Your week", "Blocked", "Update"]);
    }

    #[test]
    fn old_news_is_dropped() {
        let (mut list, t) = (Vec::new(), Instant::now());
        add(&mut list, card("Internet is down", BAD, false), t);
        add(&mut list, card("Router is back", GOOD, false), t);
        add(&mut list, Alert { lasting: true, ..card("Yesterday", GOOD, false) }, t);
        add(&mut list, Alert { button: Some("Details"), ..card("Data limit reached", BAD, false) }, t);
        add(&mut list, card("Update", GOOD, true), t);
        let later = t + Duration::from_secs(7200);
        add(&mut list, card("Internet is back", GOOD, false), later);
        assert_eq!(titles(&mut list, later), ["Yesterday", "Data limit reached", "Internet is back", "Update"]);
    }

    #[test]
    fn same_title_waits_once() {
        let (mut list, t) = (Vec::new(), Instant::now());
        add(&mut list, card("Weak Wi-Fi", SLOW, false), t);
        add(&mut list, card("Weak Wi-Fi", SLOW, false), t);
        assert_eq!(titles(&mut list, t), ["Weak Wi-Fi"]);
    }
}
