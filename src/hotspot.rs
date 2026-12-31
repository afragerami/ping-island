// Hotspot mode: on a phone's hotspot, or a network Windows treats as metered, a card tells
// when a lot of data goes by in a short time. It only looks at the data already counted.

use super::*;

const LOOK_S: u64 = 10;
const SPAN_S: u64 = 300; // this much ...
const MUCH: u64 = 100_000_000; // ... within that long is a lot for a phone's data
const AGAIN_S: u64 = 900;

/// Why data counts on this network.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Phone,
    Metered,
}

/// `metered`: Windows says so (set by hand, or the phone said it). Phones that don't say
/// it are known by the address they always use.
pub fn kind(metered: bool, gateway: Option<Ipv4Addr>) -> Option<Kind> {
    match gateway.map(|g| g.octets()) {
        Some([172, 20, 10, 1]) => Some(Kind::Phone), // iPhone
        Some([192, 168, 43, 1] | [192, 168, 42, 129]) => Some(Kind::Phone), // Android, over Wi-Fi and USB
        _ => metered.then_some(Kind::Metered),
    }
}

/// The network we're on, if data counts there: (its name, why).
fn now() -> Option<(String, Kind)> {
    LAN.lock().unwrap().as_ref().and_then(|l| Some((l.name.clone(), l.hotspot?)))
}

/// For settings, under the switch.
pub fn hint() -> &'static str {
    match now() {
        Some((_, Kind::Phone)) => "On a phone hotspot now",
        Some((_, Kind::Metered)) => "On a metered network now",
        None => "Big downloads on a phone",
    }
}

pub fn hotspot_loop() {
    let mut on: Option<(String, Kind)> = None;
    let mut since = Instant::now();
    let mut told: Option<Instant> = None;
    loop {
        std::thread::sleep(Duration::from_secs(LOOK_S));
        let is = now();
        if is != on {
            (on, since, told) = (is, Instant::now(), None);
        }
        let Some((_, kind)) = &on else { continue };
        if !CONFIG.lock().unwrap().alert_hotspot || told.is_some_and(|t| t.elapsed().as_secs() < AGAIN_S) || speedtest::busy_within(SPAN_S) {
            continue; // (a speed test is meant to use data)
        }
        // One entry a second, so the speeds add up to the bytes.
        let (down, up) = {
            let h = TRAFFIC.lock().unwrap();
            let recent = h.iter().rev().take_while(|(t, _, _)| *t >= since && t.elapsed().as_secs() < SPAN_S);
            recent.fold((0, 0), |sum, (_, u, d)| (sum.0 + d, sum.1 + u))
        };
        if down + up >= MUCH {
            told = Some(Instant::now());
            push_alert(card(*kind, down, up, top_app()));
        }
    }
}

/// The app using the most right now, when that's known for sure.
fn top_app() -> Option<String> {
    if !apps::exact() {
        return None;
    }
    let top = apps::TOP.lock().unwrap().clone().unwrap_or_default();
    top.into_iter().find(|a| a.down_bps + a.up_bps > 100 * 1024 && !leak::is_vpn_app(&a.name)).map(|a| a.name)
}

fn card(kind: Kind, down: u64, up: u64, app: Option<String>) -> Alert {
    let on = if kind == Kind::Phone { "a hotspot" } else { "metered data" };
    let title = if up > down { format!("Big upload on {on}") } else { format!("Big download on {on}") };
    let much = usage::size(down + up);
    let text = match app {
        Some(app) => format!("{much}, mostly {app}."),
        None => format!("{much} in the last few minutes."),
    };
    Alert { title, text, color: SLOW, button: Some("Details"), sticky: false, lasting: false, step: 0, app: None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn which_networks_count() {
        let at = |a, b, c, d| Some(Ipv4Addr::new(a, b, c, d));
        assert_eq!(kind(false, at(172, 20, 10, 1)), Some(Kind::Phone));
        assert_eq!(kind(false, at(192, 168, 43, 1)), Some(Kind::Phone));
        assert_eq!(kind(true, at(192, 168, 1, 1)), Some(Kind::Metered));
        assert_eq!(kind(false, at(192, 168, 1, 1)), None);
        assert_eq!(kind(false, None), None);
    }

    #[test]
    fn card_says_which_way_and_who() {
        let c = card(Kind::Phone, 200 << 20, 1 << 20, Some("Steam".into()));
        assert_eq!((c.title.as_str(), c.text.as_str()), ("Big download on a hotspot", "201 MB, mostly Steam."));
        assert_eq!(card(Kind::Metered, 1, 2, None).title, "Big upload on metered data");
    }
}
