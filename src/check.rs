// "Where is it slow?": a few seconds of pings to each step on the way to the internet
// (router, then VPN server or internet provider, then the server we ping) plus a
// name lookup, and a plain answer about which step is the problem.
//
// Every ping takes the normal route. The step after the PC is found with a ping that
// may only go one hop: with a VPN on that is the VPN's server, answering from inside
// the tunnel, so the check sends nothing around the VPN (the router is on the local
// network). Without a VPN the second hop is the internet provider.

use super::*;
use windows_sys::Win32::NetworkManagement::IpHelper::{IcmpCloseHandle, IP_OPTION_INFORMATION};

const PINGS: u32 = 10;
const TIMEOUT_MS: u32 = 1000;
const GAP_MS: u64 = 200;
const TTL_EXPIRED: u32 = 11013;

/// One step's result: average of the pings that came back, and lost of PINGS.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Step {
    ms: Option<i32>,
    lost: u32,
}
impl Step {
    fn bad(&self, slow_ms: i32) -> bool {
        self.ms.is_some_and(|ms| ms > slow_ms) || (self.ms.is_some() && self.lost * 10 >= PINGS)
    }
    /// "Good: 24 ms, nothing lost"
    fn text(&self, slow_ms: i32) -> String {
        match self.ms {
            None => "No answer".into(),
            Some(ms) => {
                let word = if self.bad(slow_ms) { "Slow" } else { "Good" };
                let lost = if self.lost == 0 { "nothing lost".into() } else { format!("{}% lost", self.lost * 100 / PINGS) };
                format!("{word}: {} ms, {lost}", ms.max(1))
            }
        }
    }
}

#[derive(Clone, Default)]
struct Found {
    vpn: bool,
    signal: Option<i32>,
    router: Step,
    next: Step, // VPN server, or the provider
    net: Step,
    dns_ms: Option<i32>, // None = failed
    blocked: bool,       // by the kill switch
    warn: i32,
    host: String,
    at: u64, // unix time
}

static RUNNING: AtomicBool = AtomicBool::new(false);
static FOUND: Mutex<Option<Found>> = Mutex::new(None);

pub fn running() -> bool {
    RUNNING.load(Relaxed)
}
pub fn done() -> bool {
    FOUND.lock().unwrap().is_some()
}

pub fn start() {
    if RUNNING.swap(true, Relaxed) {
        return;
    }
    std::thread::spawn(|| {
        run();
    });
}

/// Runs the check (RUNNING is ours already) and shows it; gives what it found.
fn run() -> Found {
    let found = measure();
    *FOUND.lock().unwrap() = Some(found.clone());
    RUNNING.store(false, Relaxed);
    unsafe { PostMessageW(MAIN_HWND.load(Relaxed) as HWND, WM_APP_UPDATE, 0, 0) }; // settings redraws
    found
}

/// An outage has just been noted: find out where the problem is, and note that with it.
pub fn explain(kind: outage::Kind) {
    if !CONFIG.lock().unwrap().auto_check {
        return;
    }
    let Some(start) = outage::unexplained(kind) else { return };
    std::thread::spawn(move || {
        // Wait for a check that's already going.
        for _ in 0..60 {
            if !RUNNING.swap(true, Relaxed) {
                let mut f = run();
                // A slow spell lasts until it's 10% under the limit, so judge it by that.
                f.warn = f.warn * 9 / 10;
                // This PC using the line itself explains a slow spell best.
                let own = if kind == outage::Kind::Slow { busy::cause() } else { None };
                outage::explain(kind, start, &own.unwrap_or_else(|| cause(&f)));
                return;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}

fn cause(f: &Found) -> String {
    match verdict(f).0 {
        v if v == ALL_FINE => "Passed before it was checked".into(),
        v => v,
    }
}

/// The button's description.
pub fn hint() -> String {
    if running() {
        return "Checking... a few seconds".into();
    }
    match FOUND.lock().unwrap().as_ref() {
        Some(f) => format!("Last check: {}", speedtest::when_text(&outage::stamp(f.at))),
        None => "Tests each step for you".into(),
    }
}

fn measure() -> Found {
    let cfg = CONFIG.lock().unwrap().clone();
    let vpn = VPN_NAME.lock().unwrap().is_some();
    let lan = LAN.lock().unwrap().clone();
    let router = if cfg.router.is_empty() { lan.as_ref().and_then(|l| l.gateway) } else { resolve(&cfg.router) };
    let host = resolve(&cfg.host);
    let mut f = Found {
        vpn,
        signal: lan.and_then(|l| l.signal),
        blocked: killswitch::blocking(),
        warn: cfg.warn_ms as i32,
        host: cfg.host.clone(),
        at: outage::now(),
        ..Found::default()
    };
    std::thread::scope(|s| {
        let router = s.spawn(|| step(router, None));
        let next = s.spawn(|| step(host, Some(if vpn { 1 } else { 2 })));
        let net = s.spawn(|| step(host, None));
        let dns = s.spawn(|| {
            let t = Instant::now();
            dns_works(&cfg.dns_name).then(|| t.elapsed().as_millis() as i32)
        });
        f.router = router.join().unwrap_or_default();
        f.next = next.join().unwrap_or_default();
        f.net = net.join().unwrap_or_default();
        f.dns_ms = dns.join().unwrap_or_default();
    });
    f
}

/// PINGS pings to `ip`, or with `hops` to whoever is that many hops along the way.
fn step(ip: Option<Ipv4Addr>, hops: Option<u8>) -> Step {
    let nothing = Step { ms: None, lost: PINGS };
    let Some(ip) = ip else { return nothing };
    let icmp = unsafe { IcmpCreateFile() };
    if icmp == INVALID_HANDLE_VALUE {
        return nothing;
    }
    let (mut sum, mut ok) = (0i32, 0u32);
    for _ in 0..PINGS {
        if let Some(ms) = unsafe { probe(icmp, ip, hops) } {
            sum += ms;
            ok += 1;
        }
        std::thread::sleep(Duration::from_millis(GAP_MS));
    }
    unsafe { IcmpCloseHandle(icmp) };
    Step { ms: (ok > 0).then(|| sum / ok as i32), lost: PINGS - ok }
}

unsafe fn probe(icmp: HANDLE, ip: Ipv4Addr, hops: Option<u8>) -> Option<i32> {
    let data = *b"pingisland-probe";
    let mut reply = [0u64; 32];
    let mut opt: IP_OPTION_INFORMATION = zeroed();
    opt.Ttl = hops.unwrap_or(128);
    let t = Instant::now(); // Windows doesn't always fill in the time for an expired hop
    let n = IcmpSendEcho(
        icmp,
        u32::from_ne_bytes(ip.octets()),
        data.as_ptr() as *const c_void,
        data.len() as u16,
        &opt,
        reply.as_mut_ptr() as *mut c_void,
        size_of::<[u64; 32]>() as u32,
        TIMEOUT_MS,
    );
    let ms = t.elapsed().as_millis() as i32;
    let status = (*(reply.as_ptr() as *const ICMP_ECHO_REPLY)).Status;
    (n > 0 && (status == 0 || (hops.is_some() && status == TTL_EXPIRED))).then_some(ms)
}

// ---- The answer ----
const ALL_FINE: &str = "Nothing is slow right now";
const WEAK_DBM: i32 = -75;
const ROUTER_SLOW_MS: i32 = 30;
const DNS_SLOW_MS: i32 = 1000;

/// (what's wrong, what to do about it)
fn verdict(f: &Found) -> (String, String) {
    let v = |a: &str, b: &str| (a.to_string(), b.to_string());
    let router_says = f.router.ms.is_some();
    let weak = f.signal.is_some_and(|d| d < WEAK_DBM);
    let next_slow = f.next.bad(f.warn);
    // Nothing comes back from the internet at all.
    if f.net.ms.is_none() {
        return if f.blocked {
            v("The kill switch is blocking", "There's no VPN now, so nothing gets online")
        } else if f.next.ms.is_some() {
            (format!("It stops after {}", if f.vpn { "the VPN server" } else { "your provider" }), format!("{} may be down: try another server to ping", f.host))
        } else if router_says && f.vpn {
            v("The VPN isn't passing anything", "Reconnect it, or pick another location")
        } else if router_says {
            v("Your internet provider", "The router answers but nothing past it does")
        } else {
            v("No connection at all", "Check the Wi-Fi and the router first")
        };
    }
    // From here out it works; which step makes it slow? Nearest first.
    if f.router.bad(ROUTER_SLOW_MS) {
        return v("Your Wi-Fi or router", if weak { "The signal is weak: move closer to the router" } else { "Restart the router, or move closer to it" });
    }
    if f.net.bad(f.warn) {
        if weak {
            return v("Probably your Wi-Fi", "The signal is weak: move closer to the router");
        }
        // The step after the PC accounts for it if most of the time goes there.
        let (net, next) = (f.net.ms.unwrap_or(0), f.next.ms.unwrap_or(0));
        let its_fault = next_slow || (f.next.ms.is_some() && net > f.warn && next * 10 >= net * 6);
        return match (its_fault, f.vpn) {
            // The router can't be ruled out when the VPN hides it.
            (true, true) if router_says => v("The VPN, or your provider", "Your router is fine: try a VPN location closer to you"),
            (true, true) => v("On the way to the VPN server", "Try a closer VPN location; if no better, it's your line"),
            (true, false) => v("Your internet provider", "Your own network is fine up to there"),
            (false, _) if f.next.ms.is_none() => v("Somewhere past your network", "The step in between doesn't answer pings"),
            (false, true) => (format!("Past the VPN, near {}", f.host), "The VPN itself is quick: try another server to ping".into()),
            (false, false) => (format!("Past your provider, near {}", f.host), "Your own line is quick: try another server to ping".into()),
        };
    }
    match f.dns_ms {
        None => v("Website names (DNS)", "Pings are fine but names can't be looked up"),
        Some(ms) if ms > DNS_SLOW_MS => v("Website names (DNS)", "Pings are fine but looking up names is slow"),
        _ => v(ALL_FINE, "Check again when it feels slow"),
    }
}

/// The VPN server's or provider's line. When the step after it is fine, it isn't slow
/// itself: it just takes its time to answer pings, or skips some.
fn next_text(f: &Found) -> String {
    let fine_after = f.net.ms.is_some() && !f.net.bad(f.warn);
    match f.next.ms {
        None => "Doesn't answer pings".into(),
        Some(ms) if fine_after && ms > f.warn => format!("Good: only its own answers are slow ({ms} ms)"),
        Some(ms) if fine_after && f.next.bad(f.warn) => format!("Good: {} ms, doesn't answer every ping", ms.max(1)),
        _ => f.next.text(f.warn),
    }
}

/// A result card: 0 = the answer, 1 = router, 2 = VPN / provider, 3 = internet, 4 = names.
pub fn card(n: usize) -> (String, String) {
    let found = FOUND.lock().unwrap().clone();
    let Some(f) = found else { return Default::default() };
    match n {
        0 => verdict(&f),
        1 => {
            let mut t = match f.router.ms {
                None if f.vpn => "Can't be checked: the VPN hides it".to_string(),
                _ => f.router.text(ROUTER_SLOW_MS),
            };
            if let Some(d) = f.signal {
                t += &format!("  \u{00B7}  signal {d} dBm");
            }
            ("Wi-Fi and router".into(), t)
        }
        2 => (if f.vpn { "VPN server" } else { "Internet provider" }.into(), next_text(&f)),
        3 => (format!("Internet ({})", f.host), f.net.text(f.warn)),
        _ => (
            "Website names (DNS)".into(),
            match f.dns_ms {
                None => "Not working".into(),
                Some(ms) => format!("{}: looked up in {} ms", if ms > DNS_SLOW_MS { "Slow" } else { "Good" }, ms.max(1)),
            },
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(ms: i32, lost: u32) -> Step {
        Step { ms: Some(ms), lost }
    }
    const NONE: Step = Step { ms: None, lost: PINGS };
    fn says(vpn: bool, signal: i32, router: Step, next: Step, net: Step, dns: Option<i32>) -> String {
        verdict(&Found { vpn, signal: Some(signal), router, next, net, dns_ms: dns, blocked: false, warn: 150, host: "x".into(), at: 0 }).0
    }

    #[test]
    fn the_step_agrees_with_the_answer() {
        let text = |next, net| next_text(&Found { next, net, warn: 150, ..Default::default() });
        assert_eq!(text(s(117, 4), s(135, 0)), "Good: 117 ms, doesn't answer every ping");
        assert_eq!(text(s(240, 0), s(60, 0)), "Good: only its own answers are slow (240 ms)");
        assert_eq!(text(s(90, 0), s(100, 0)), "Good: 90 ms, nothing lost");
        assert_eq!(text(s(90, 3), s(100, 3)), "Slow: 90 ms, 30% lost"); // lost further on too
        assert_eq!(text(s(240, 0), s(250, 0)), "Slow: 240 ms, nothing lost");
        assert_eq!(text(NONE, s(60, 0)), "Doesn't answer pings");
    }

    #[test]
    fn verdicts() {
        let dns = Some(40);
        assert_eq!(says(true, -60, NONE, s(90, 0), s(100, 0), dns), "Nothing is slow right now");
        assert_eq!(says(true, -60, NONE, s(90, 0), s(100, 0), None), "Website names (DNS)");
        assert_eq!(says(false, -60, s(80, 0), s(90, 0), s(200, 0), dns), "Your Wi-Fi or router");
        assert_eq!(says(true, -80, NONE, s(200, 0), s(250, 0), dns), "Probably your Wi-Fi");
        assert_eq!(says(true, -60, NONE, s(240, 0), s(250, 0), dns), "On the way to the VPN server");
        assert_eq!(says(true, -60, s(3, 0), s(240, 0), s(250, 0), dns), "The VPN, or your provider");
        assert_eq!(says(true, -60, NONE, s(60, 0), s(400, 0), dns), "Past the VPN, near x");
        assert_eq!(says(false, -60, s(3, 0), s(200, 0), s(210, 0), dns), "Your internet provider");
        assert_eq!(says(false, -60, s(3, 0), NONE, s(210, 0), dns), "Somewhere past your network");
        assert_eq!(says(false, -60, s(3, 0), NONE, NONE, None), "Your internet provider");
        assert_eq!(says(false, -60, NONE, NONE, NONE, None), "No connection at all");
        assert_eq!(says(true, -60, NONE, s(90, 0), NONE, None), "It stops after the VPN server");
        // Loss alone counts too: a tenth of the pings gone.
        assert_eq!(says(true, -60, NONE, s(90, 3), s(100, 3), dns), "On the way to the VPN server");
    }
}
