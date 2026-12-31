// DNS and IPv6 leak check: can website lookups or IPv6 go around the VPN?
//
// Nothing is sent to the internet for this. It reads what Windows is set up to do, and:
// - DNS: Windows may ask the DNS servers of every adapter, so the ones of the Wi-Fi or
//   Ethernet count too, unless the VPN blocks them. If that server is the router (or
//   another device at home), it's tried with a bare connection to its DNS port, with no
//   lookup in it. That stays inside the home network. A DNS server on the internet isn't
//   tried, as that would go outside the VPN: then the card says it can't tell.
// - IPv6: if the way to the IPv6 internet doesn't lead through the VPN, it could leak. It
//   counts as a leak once the leak watch (leak.rs) sees an app do it.

use super::*;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use windows_sys::Win32::NetworkManagement::IpHelper::{GetBestRoute2, MIB_IPFORWARD_ROW2};
use windows_sys::Win32::Networking::WinSock::{
    bind, closesocket, connect, getsockopt, ioctlsocket, select, socket, WSAGetLastError, AF_INET, AF_INET6, FD_SET, FIONBIO,
    INVALID_SOCKET, SOCKADDR, SOCKADDR_IN, SOCKADDR_INET, SOCK_STREAM, SOL_SOCKET, SO_ERROR, TIMEVAL, WSAEACCES, WSAECONNREFUSED,
    WSAEWOULDBLOCK,
};

const SETTLE_S: u64 = 10; // after a change, before the first check
const SURE_S: u64 = 20; // a leak is looked at again after this long before the card
const EVERY_S: u64 = 300;
const TRY_MS: i32 = 4000; // Windows itself takes 2 s to believe a "no"

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum State {
    Waiting, // no VPN, or not checked yet
    Safe,
    Unsure,
    Leak,
}
static DNS: Mutex<State> = Mutex::new(State::Waiting);
static V6: Mutex<State> = Mutex::new(State::Waiting);

#[derive(Clone, PartialEq, Default, Debug)]
struct Net {
    vpn: bool,
    index: [u32; 2], // Windows' number for it, for IPv4 and IPv6
    addr: Option<Ipv4Addr>,
    dns: Vec<IpAddr>,
    v6: bool, // has an address for the IPv6 internet
}

/// What came of trying a DNS server.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Try {
    Reached,
    Blocked,
    Silent,
    NotTried,
}

pub fn leakcheck_loop() {
    let mut nets: Vec<Net> = Vec::new();
    let mut due: Option<Instant> = None;
    let mut before = (State::Waiting, State::Waiting);
    let mut told: Vec<(String, bool)> = Vec::new(); // VPN, and whether it was about DNS
    loop {
        std::thread::sleep(Duration::from_secs(3));
        let needle = CONFIG.lock().unwrap().vpn_match.trim().to_lowercase();
        let now = adapters(&needle);
        if !now.iter().any(|n| n.vpn) {
            set(State::Waiting, State::Waiting);
            (nets, due, before) = (Vec::new(), None, (State::Waiting, State::Waiting));
            continue;
        }
        if now != nets {
            nets = now;
            due = Some(Instant::now() + Duration::from_secs(SETTLE_S));
        }
        // An app went around over IPv6: no need to wait for the next check.
        let seen = leak::OVER_V6.load(Relaxed);
        if seen && *V6.lock().unwrap() != State::Leak {
            due = Some(Instant::now());
        }
        if due.is_some_and(|d| Instant::now() < d) {
            continue;
        }
        let found = (dns_state(&nets), v6_state(&nets, v6_way(), seen));
        set(found.0, found.1);
        let vpn = VPN_NAME.lock().unwrap().as_ref().map(|v| v.name.clone()).unwrap_or_default();
        let mut wait = EVERY_S;
        for (is_dns, state, was) in [(true, found.0, before.0), (false, found.1, before.1)] {
            if state != State::Leak || told.contains(&(vpn.clone(), is_dns)) {
                continue;
            }
            if was != State::Leak {
                wait = SURE_S; // look once more to be sure
                continue;
            }
            if CONFIG.lock().unwrap().alert_leak {
                told.push((vpn.clone(), is_dns));
                let (title, text) = if is_dns {
                    ("DNS can skip the VPN", "Your router could see which sites you visit.")
                } else {
                    ("IPv6 goes around the VPN", "An app went online with your real address.")
                };
                push_alert(Alert { title: title.into(), text: text.into(), color: BAD, button: Some("Show"), sticky: false, lasting: false, step: 0, app: None });
                wait = SURE_S;
                break; // one card at a time: the other follows
            }
        }
        before = found;
        due = Some(Instant::now() + Duration::from_secs(wait));
    }
}

fn set(dns: State, v6: State) {
    let changed = std::mem::replace(&mut *DNS.lock().unwrap(), dns) != dns;
    if (std::mem::replace(&mut *V6.lock().unwrap(), v6) != v6) | changed {
        unsafe { PostMessageW(MAIN_HWND.load(Relaxed) as HWND, WM_APP_UPDATE, 0, 0) };
    }
}

/// For settings: (title, line).
pub fn card(dns: bool) -> (String, String) {
    let state = if dns { *DNS.lock().unwrap() } else { *V6.lock().unwrap() };
    let (title, line) = match (dns, state) {
        (true, State::Waiting) => ("DNS leak check", "Checks when the VPN connects"),
        (true, State::Safe) => ("DNS stays in the VPN", "No way around it found for website lookups"),
        (true, State::Unsure) => ("DNS: can't tell", "Windows also has a DNS server outside the VPN, and it may be used"),
        (true, State::Leak) => ("DNS can skip the VPN", "Windows can also ask your router. Turn on DNS protection in your VPN app"),
        (false, State::Waiting) => ("IPv6 leak check", "Checks when the VPN connects"),
        (false, State::Safe) => ("IPv6 stays in the VPN", "No way around it found"),
        (false, State::Unsure) => ("IPv6 may skip the VPN", "Your network has IPv6 and the VPN doesn't carry it. No app has used it yet"),
        (false, State::Leak) => ("IPv6 goes around the VPN", "Seen in an app. Turn on IPv6 protection in your VPN app"),
    };
    (title.into(), line.into())
}

// ---- DNS ----
fn dns_state(nets: &[Net]) -> State {
    let inside: Vec<IpAddr> = nets.iter().filter(|n| n.vpn).flat_map(|n| n.dns.clone()).collect();
    if !inside.is_empty() && only_vpn_dns() {
        return State::Safe; // Windows is told to ask only the VPN's
    }
    let mut tries = Vec::new();
    for n in nets.iter().filter(|n| !n.vpn) {
        for ip in n.dns.iter().filter(|ip| !inside.contains(ip)) {
            tries.push(match (ip, n.addr) {
                (ip, _) if ip.is_loopback() => continue, // a DNS program on this PC
                (IpAddr::V4(ip), Some(from)) if leak::nearby(&IpAddr::V4(*ip)) => try_dns(from, *ip),
                _ => Try::NotTried,
            });
        }
    }
    // The router doesn't answer a ping either: the VPN keeps the home network out.
    judge(&tries, ROUTER_MS.load(Relaxed) == -3)
}

fn judge(tries: &[Try], home_blocked: bool) -> State {
    let shut = |t: &Try| *t == Try::Blocked || (*t == Try::Silent && home_blocked);
    if tries.contains(&Try::Reached) {
        State::Leak
    } else if tries.iter().all(shut) {
        State::Safe
    } else if tries.iter().any(shut) {
        // One is shut off, so the VPN guards DNS: it does so for all of them.
        State::Safe
    } else {
        State::Unsure
    }
}

/// Knocks on a DNS server's port from this address, and hangs up. No lookup is sent.
fn try_dns(from: Ipv4Addr, to: Ipv4Addr) -> Try {
    // (The first socket made by the standard library also starts Windows' socket system.)
    let _ = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0));
    let addr = |ip: Ipv4Addr, port: u16| {
        let mut a: SOCKADDR_IN = unsafe { zeroed() };
        a.sin_family = AF_INET;
        a.sin_port = port.to_be();
        a.sin_addr.S_un.S_addr = u32::from_ne_bytes(ip.octets());
        a
    };
    let size = size_of::<SOCKADDR_IN>() as i32;
    unsafe {
        let s = socket(AF_INET as i32, SOCK_STREAM, 0);
        if s == INVALID_SOCKET {
            return Try::NotTried;
        }
        let (from, to) = (addr(from, 0), addr(to, 53));
        let mut on = 1u32;
        let result = if bind(s, &from as *const _ as *const SOCKADDR, size) != 0 || ioctlsocket(s, FIONBIO, &mut on) != 0 {
            Try::NotTried
        } else {
            let mut err = if connect(s, &to as *const _ as *const SOCKADDR, size) == 0 { 0 } else { WSAGetLastError() };
            let mut done = err != WSAEWOULDBLOCK;
            if !done {
                let mut ok: FD_SET = zeroed();
                (ok.fd_count, ok.fd_array[0]) = (1, s);
                let mut bad = ok;
                let time = TIMEVAL { tv_sec: TRY_MS / 1000, tv_usec: TRY_MS % 1000 * 1000 };
                if select(0, null_mut(), &mut ok, &mut bad, &time) > 0 {
                    let mut len = 4;
                    getsockopt(s, SOL_SOCKET, SO_ERROR, &mut err as *mut i32 as *mut u8, &mut len);
                    done = true;
                }
            }
            match err {
                _ if !done => Try::Silent,
                0 | WSAECONNREFUSED => Try::Reached, // "no" is an answer too: it got there
                WSAEACCES => Try::Blocked,
                _ => Try::Silent,
            }
        };
        closesocket(s);
        result
    }
}

/// Windows has a rule that sends every lookup to set servers, or only asks the best adapter.
fn only_vpn_dns() -> bool {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_DWORD, RRF_RT_REG_MULTI_SZ,
        RRF_RT_REG_SZ,
    };
    const POLICY: &str = "SOFTWARE\\Policies\\Microsoft\\Windows NT\\DNSClient";
    unsafe {
        let (mut off, mut size) = (0u32, 4u32);
        let r = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(POLICY).as_ptr(),
            wide("DisableSmartNameResolution").as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            &mut off as *mut u32 as *mut c_void,
            &mut size,
        );
        if r == 0 && off == 1 {
            return true;
        }
        for root in ["SYSTEM\\CurrentControlSet\\Services\\Dnscache\\Parameters\\DnsPolicyConfig", &format!("{POLICY}\\DnsPolicyConfig")] {
            let mut key = null_mut();
            if RegOpenKeyExW(HKEY_LOCAL_MACHINE, wide(root).as_ptr(), 0, KEY_READ, &mut key) != 0 {
                continue;
            }
            let mut all = false;
            for i in 0..200 {
                let mut name = [0u16; 256];
                let mut len = name.len() as u32;
                if RegEnumKeyExW(key, i, name.as_mut_ptr(), &mut len, null_mut(), null_mut(), null_mut(), null_mut()) != 0 {
                    break;
                }
                // The names the rule is for; "." is every name.
                let mut names = [0u16; 512];
                let mut size = size_of_val(&names) as u32;
                let kinds = RRF_RT_REG_MULTI_SZ | RRF_RT_REG_SZ;
                if RegGetValueW(key, name.as_ptr(), wide("Name").as_ptr(), kinds, null_mut(), names.as_mut_ptr() as *mut c_void, &mut size) == 0 {
                    all |= names[..size as usize / 2].split(|&c| c == 0).any(|n| n == [b'.' as u16]);
                }
            }
            RegCloseKey(key);
            if all {
                return true;
            }
        }
    }
    false
}

// ---- IPv6 ----
/// The adapter Windows would use for the IPv6 internet (only looked up, nothing is sent).
fn v6_way() -> Option<u32> {
    let mut to: SOCKADDR_INET = unsafe { zeroed() };
    let SocketAddr::V6(any) = SocketAddr::from(([0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8888], 0)) else { return None };
    unsafe {
        to.si_family = AF_INET6;
        to.Ipv6.sin6_addr.u.Byte = any.ip().octets();
        let mut row: MIB_IPFORWARD_ROW2 = zeroed();
        let mut from: SOCKADDR_INET = zeroed();
        (GetBestRoute2(null(), 0, null(), &to, 0, &mut row, &mut from) == 0).then_some(row.InterfaceIndex)
    }
}

fn v6_state(nets: &[Net], way: Option<u32>, seen: bool) -> State {
    if seen {
        return State::Leak;
    }
    let outside = way.is_some_and(|w| nets.iter().any(|n| !n.vpn && n.v6 && n.index[1] == w));
    if outside && !killswitch::active() { State::Unsure } else { State::Safe }
}

// ---- Adapters ----
/// The VPN's, and the ones that lead to the internet without it.
fn adapters(needle: &str) -> Vec<Net> {
    let mut list = Vec::new();
    for a in net::adapters(false).up() {
        let vpn = unsafe { vpn_hit(a, needle) };
        if !vpn && a.FirstGatewayAddress.is_null() {
            continue; // leads nowhere
        }
        let mut n = Net { vpn, index: [unsafe { a.Anonymous1.Anonymous.IfIndex }, a.Ipv6IfIndex], ..Net::default() };
        let mut u = a.FirstUnicastAddress;
        while !u.is_null() {
            match unsafe { leak::sock_ip((*u).Address.lpSockaddr) } {
                Some(IpAddr::V4(ip)) => n.addr = n.addr.or(Some(ip)),
                Some(IpAddr::V6(ip)) => n.v6 |= ip.segments()[0] & 0xe000 == 0x2000,
                None => {}
            }
            u = unsafe { (*u).Next };
        }
        let mut d = a.FirstDnsServerAddress;
        while !d.is_null() {
            // (fec0:: ones are Windows' placeholders for "none".)
            let ip = unsafe { leak::sock_ip((*d).Address.lpSockaddr) };
            n.dns.extend(ip.filter(|ip| !matches!(ip, IpAddr::V6(v) if v.segments()[0] == 0xfec0)));
            d = unsafe { (*d).Next };
        }
        list.push(n);
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dns_verdict() {
        use Try::*;
        assert_eq!(judge(&[], false), State::Safe); // only the VPN has DNS servers
        assert_eq!(judge(&[Reached, NotTried], false), State::Leak);
        assert_eq!(judge(&[Blocked, NotTried], false), State::Safe);
        assert_eq!(judge(&[Silent], true), State::Safe);
        assert_eq!(judge(&[Silent], false), State::Unsure);
        assert_eq!(judge(&[NotTried], true), State::Unsure);
    }

    #[test]
    fn ipv6_verdict() {
        let net = |vpn, i, v6| Net { vpn, index: [i, i], v6, ..Net::default() };
        let nets = [net(true, 5, false), net(false, 9, true)];
        assert_eq!(v6_state(&nets, Some(9), false), State::Unsure);
        assert_eq!(v6_state(&nets, Some(5), false), State::Safe); // through the VPN
        assert_eq!(v6_state(&nets, None, false), State::Safe); // no IPv6 internet at all
        assert_eq!(v6_state(&nets, Some(9), true), State::Leak);
    }

    #[test]
    fn a_closed_port_still_counts_as_reached() {
        // Port 53 of this PC: closed, or a DNS program. Either way it gets there.
        assert_eq!(try_dns(Ipv4Addr::LOCALHOST, Ipv4Addr::LOCALHOST), Try::Reached);
    }

    /// For looking by hand: cargo test real_state -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_state() {
        for n in adapters("") {
            let ways: Vec<_> = n.dns.iter().filter(|_| !n.vpn).map(|ip| match (ip, n.addr) {
                (IpAddr::V4(ip), Some(from)) if leak::nearby(&IpAddr::V4(*ip)) => try_dns(from, *ip),
                _ => Try::NotTried,
            }).collect();
            println!("vpn {} dns {} v6 {} tried {ways:?}", n.vpn, n.dns.len(), n.v6);
        }
        println!("rule {} ipv6 way {}", only_vpn_dns(), v6_way().is_some());
    }
}
