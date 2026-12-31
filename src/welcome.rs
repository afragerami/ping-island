// The welcome cards: on the first start they show how the bar works and ask two things
// (start with Windows, check for updates). Someone who already used an older version only
// gets the question about updates, once. Each card stays until it's answered; if another
// alert takes its place, it comes back after that.
use super::*;

const START: u32 = 3;
/// Someone with settings from an older version starts here (see load_config).
pub const UPDATES: u32 = 4;
const DONE: u32 = 5;
pub const H: f32 = 112.0; // higher than an alert: the buttons are below the text
const WAIT_S: u32 = 3; // after the start, so the bar is seen first

static SECONDS: AtomicU32 = AtomicU32::new(0);
static TOUR: AtomicBool = AtomicBool::new(false); // all the cards, not only the one question

/// Title, text and buttons of a card.
fn card(step: u32) -> (&'static str, &'static str, [&'static str; 2]) {
    match step {
        1 => ("Welcome to Ping Island", "Your ping and VPN, always in this bar. Point at it to see more.", ["Next", "Skip"]),
        2 => ("Two things to know", "Double-click the bar to keep it open. Right-click it for the settings.", ["Next", "Skip"]),
        START => ("Start with Windows?", "Then the bar is there each time you sign in.", ["Turn on", "Not now"]),
        _ => ("Check for updates?", "Asks GitHub once a day. Nothing is installed until you click.", ["Turn on", "Not now"]),
    }
}
pub fn buttons(step: u32) -> [&'static str; 2] {
    card(step).2
}
/// "2 of 4", while it's the whole tour.
pub fn progress(step: u32) -> String {
    if TOUR.load(Relaxed) { format!("{step} of {}", DONE - 1) } else { String::new() }
}

/// The next card from `step` on: without questions that are answered already.
fn next(mut step: u32, starts: bool, checks: bool) -> u32 {
    if step == START && starts {
        step += 1;
    }
    if step == UPDATES && checks {
        step += 1;
    }
    step
}

fn go(step: u32) -> u32 {
    let starts = step == START && autostart_on(); // before the lock: it looks at the settings too
    let mut cfg = CONFIG.lock().unwrap();
    let step = next(step, starts, cfg.check_updates);
    if cfg.welcome != step {
        cfg.welcome = step;
        save_config(&cfg);
    }
    step
}

/// Once a second on the window's thread: shows the card that's due, when nothing else is open.
pub unsafe fn tick(hwnd: HWND) {
    let step = CONFIG.lock().unwrap().welcome;
    if step >= DONE || SECONDS.fetch_add(1, Relaxed) < WAIT_S {
        return;
    }
    let busy = alert_on() || HOVER.load(Relaxed) || PINNED.load(Relaxed) || speedtest::screen() || MENU_OPEN.load(Relaxed);
    if !busy && IsWindowVisible(hwnd) != 0 {
        show(hwnd, go(step));
    }
}

unsafe fn show(hwnd: HWND, step: u32) {
    if step >= DONE {
        return;
    }
    if step < START {
        TOUR.store(true, Relaxed);
    }
    let (title, text, _) = card(step);
    show_alert(hwnd, Alert { title: title.into(), text: text.into(), color: GOOD, button: None, sticky: true, lasting: false, step, app: None });
}

/// A button on a card: the first is Next / Turn on, the second Skip / Not now.
pub unsafe fn press(hwnd: HWND, step: u32, first: bool) {
    match (step, first) {
        (START, true) => set_autostart(true),
        (UPDATES, true) => CONFIG.lock().unwrap().check_updates = true, // saved by go()
        _ => {}
    }
    settings::sync_welcome();
    let skipped = step < START && !first;
    let after = go(if skipped { DONE } else { step + 1 });
    if after >= DONE {
        dismiss_alert(hwnd);
    } else {
        show(hwnd, after);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_only_what_is_open() {
        assert_eq!(next(1, true, true), 1); // the tour itself always shows
        assert_eq!(next(START, false, false), START);
        assert_eq!(next(START, true, false), UPDATES);
        assert_eq!(next(START, true, true), DONE);
        assert_eq!(next(UPDATES, false, true), DONE);
        assert_eq!(next(UPDATES, true, false), UPDATES);
    }
}
