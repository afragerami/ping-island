// "New app online": a card the first time a program uses the internet, with a button to
// keep it offline. The first days only learn which programs are usual on this PC, so
// there isn't a card for each of them. Windows' own programs and VPN apps are left out.
// Only looks at the open connections; the list stays on this PC (pingisland-apps.txt).

use super::*;
use std::collections::HashSet;

const LEARN_S: u64 = 3 * 86400;
const LOOK_S: u64 = 3;
const APART_S: u64 = 20; // between two cards; programs seen in between share the next one

pub fn newapp_loop() {
    let file = files::path("pingisland-apps.txt");
    let (mut since, mut known) = parse(&std::fs::read_to_string(&file).unwrap_or_default());
    if since == 0 {
        since = outage::now();
        let _ = std::fs::write(&file, format!("since\t{since}\n"));
    }
    let me = std::env::current_exe().map(|p| p.to_string_lossy().to_lowercase()).unwrap_or_default();
    let windows = std::env::var("SystemRoot").unwrap_or("C:\\Windows".into()).to_lowercase() + "\\";
    let mut pids: HashSet<u32> = HashSet::new(); // looked at already
    let mut fresh: Vec<String> = Vec::new(); // waiting for a card
    let mut last: Option<Instant> = None;
    loop {
        let now: HashSet<u32> = apps::connections().iter().map(|c| c.pid).filter(|&p| p != 0).collect();
        for &pid in now.difference(&pids) {
            let Some(path) = (unsafe { apps::exe_path(pid) }) else { continue };
            let low = path.to_lowercase();
            if low == me || low.starts_with(&windows) || leak::is_vpn_app(&path) || !known.insert(key(&path)) {
                continue;
            }
            use std::io::Write as _;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&file) {
                let _ = writeln!(f, "app\t{}", key(&path));
            }
            if outage::now().saturating_sub(since) >= LEARN_S {
                fresh.push(path);
            }
        }
        pids = now;
        if !fresh.is_empty() && last.is_none_or(|t| t.elapsed().as_secs() >= APART_S) {
            last = Some(Instant::now());
            let list = std::mem::take(&mut fresh);
            if CONFIG.lock().unwrap().alert_newapp {
                push_alert(card(&list));
            }
        }
        std::thread::sleep(Duration::from_secs(LOOK_S));
    }
}

fn card(list: &[String]) -> Alert {
    let names: Vec<String> = list.iter().map(|p| apps::display_name(p)).collect();
    let (title, text, button) = match &names[..] {
        [one] => (one.clone(), "Uses the internet for the first time.".to_string(), Some("Block")),
        _ => (format!("{} new apps online", names.len()), names.join(", "), None),
    };
    Alert { title, text, color: VPN_ON, button, sticky: false, lasting: true, step: 0, app: button.map(|_| list[0].clone()) }
}

/// How a program is remembered: its path, but the same after an update that changes a
/// version number or a code in it ("app-1.2.3", "30b9c0b19dc4").
fn key(path: &str) -> String {
    let part = |p: &str| {
        let code = p.len() >= 8 && p.chars().all(|c| c.is_ascii_hexdigit()) && p.chars().any(|c| c.is_ascii_digit());
        if code {
            return "#".to_string();
        }
        let mut out = String::new();
        for c in p.chars() {
            match c {
                '0'..='9' if out.ends_with('#') => {}
                '0'..='9' => out.push('#'),
                '.' if out.ends_with('#') => {} // 1.2.3 is one number, and so is 1.2.3.4
                c => out.push(c),
            }
        }
        out
    };
    path.to_lowercase().split('\\').map(part).collect::<Vec<_>>().join("\\")
}

/// (when the learning started, the programs known)
fn parse(text: &str) -> (u64, HashSet<String>) {
    let mut since = 0;
    let mut known = HashSet::new();
    for line in text.lines() {
        match line.split_once('\t') {
            Some(("since", t)) => since = t.trim().parse().unwrap_or(0),
            Some(("app", p)) => {
                known.insert(p.trim().to_string());
            }
            _ => {}
        }
    }
    (since, known)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_update_is_not_a_new_app() {
        assert_eq!(key("C:\\Apps\\Chat\\app-1.0.9\\Chat.exe"), key("c:\\apps\\chat\\app-1.10.12.4\\chat.exe"));
        assert_eq!(key("C:\\Apps\\X\\2.1.3\\30b9c0b19dc4\\x.exe"), key("C:\\Apps\\X\\2.1.4\\ffa9c0b1aaaa\\x.exe"));
        assert_ne!(key("C:\\Apps\\Chat\\chat.exe"), key("C:\\Temp\\chat.exe"));
        assert_ne!(key("C:\\Apps\\a.exe"), key("C:\\Apps\\b.exe"));
    }

    #[test]
    fn block_is_about_the_app_on_the_card() {
        let (a, b) = ("C:\\Apps\\a.exe".to_string(), "C:\\Apps\\b.exe".to_string());
        let one = card(&[a.clone()]);
        assert_eq!((one.button, one.app), (Some("Block"), Some(a.clone())));
        let two = card(&[a, b]);
        assert_eq!((two.button, two.app), (None, None));
    }

    #[test]
    fn reads_the_list_back() {
        let (since, known) = parse("since\t50\napp\tc:\\a.exe\nsomething else\n");
        assert_eq!((since, known.len(), known.contains("c:\\a.exe")), (50, 1, true));
    }
}
