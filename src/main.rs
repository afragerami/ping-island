// Ping Island: a small glass pill above the taskbar clock that shows the ping
// to a server (green = good, amber = slow, red = offline) and whether a VPN is
// connected. Point at it and it opens into a bigger "island" with details.
// Settings live in the tray icon (the taskbar's hidden icons).
#![windows_subsystem = "windows"]

mod apps;
mod busy;
mod cards;
mod check;
mod day;
mod files;
mod hotspot;
mod killswitch;
mod lan;
mod leak;
mod leakcheck;
mod net;
mod newapp;
mod outage;
mod report;
mod settings;
mod signin;
mod speedtest;
mod update;
mod usage;
mod vpnlog;
mod week;
mod welcome;

use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::net::{Ipv4Addr, ToSocketAddrs};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicPtr, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::result::Result::Ok; // GDI+ also defines an `Ok`
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Graphics::GdiPlus::*;
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, IcmpCreateFile, IcmpSendEcho, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_MULTICAST,
    ICMP_ECHO_REPLY, IP_ADAPTER_ADDRESSES_LH,
};
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows_sys::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::Shell::{
    SHQueryUserNotificationState, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_WARNING, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

// ---- Look and feel (logical pixels at 100% scaling, colours 0xRRGGBB) ----
const PILL_W: f32 = 134.0; // room for the ping, and the shield + padlock + "VPN" at the right
const PILL_LONG_W: f32 = 16.0; // extra bar width for a ping of 1000 ms or more
const PILL_TRAFFIC_W: f32 = 132.0; // extra bar width when it shows upload/download
const PILL_PING_W: f32 = 58.0; // room for "1703 ms" in the bar
const PILL_SPEED_W: f32 = 60.0; // room for each of "↑ 999 KB" / "↓ 1.2 MB"
const PILL_H: f32 = 26.0;
const ISLAND_W: f32 = 288.0;
const ISLAND_H: f32 = 196.0;
// The graph area (island y, logical): a label line, then the graph under it.
const GRAPH_LABEL_Y: f32 = 100.0;
const GRAPH_Y: f32 = 118.0;
const GRAPH_H: f32 = 40.0;
const FOOT_Y: f32 = 172.0; // footer line, island and speed test screen
const ISLAND_RADIUS: f32 = 20.0;
const MARGIN: f32 = 6.0; // gap between widget and the taskbar / screen edge

/// Where the bar can sit: (name in settings, side: -1 left / 0 centre / 1 right, at the top).
/// It opens towards the middle of the screen from there.
const POSITIONS: [(&str, i32, bool); 6] = [
    ("Above the clock", 1, false),
    ("Bottom left", -1, false),
    ("Bottom centre", 0, false),
    ("Top left", -1, true),
    ("Top centre", 0, true),
    ("Top right", 1, true),
];
const ANIM_MS: f32 = 180.0; // pill <-> island animation time
const GRAPH_MAX_MIN: u32 = 30; // longest graph span the settings allow (minutes)
const GRAPH_BUCKETS: usize = 90; // points drawn across the graph
const GRAPH_VIEWS: u32 = 5; // see Config::graph_view
const FOLLOW_MOUSE: u32 = 99; // Config::screen: whichever screen the pointer is on
const PING_TIMEOUT_MS: u32 = 2000;
// VPN location: looked up from the public IP while a VPN is connected.
const LOCATION_HOST: &str = "ipinfo.io";
const LOCATION_PATH: &str = "/json";
const LOCATION_REFRESH_S: u64 = 120;

const GLASS: u32 = 0x1C1C22;
const EDGE: u32 = 0xFFFFFF;
const EDGE_ALPHA: f32 = 0.14;
const TEXT: u32 = 0xF2F2F5;
const MUTED: u32 = 0x9A9AA6;
const GOOD: u32 = 0x3CCB6A;
const SLOW: u32 = 0xF0AA28;
const BAD: u32 = 0xEB4646;
const WAITING: u32 = 0x8A8A94;
const VPN_ON: u32 = GOOD; // connected
const VPN_OFF: u32 = 0x6A6A74; // no VPN
const VPN_INFO_BLUE: u32 = 0x6FA8FF; // download in the graph
const UPLOAD_PURPLE: u32 = 0xB48CFF; // upload in the graph
/// Accent colours to pick from on the Appearance tab: the pinned island's edge, the
/// speed test's button and the settings window's switches, sliders and tab marker.
const ACCENTS: [(&str, u32); 7] = [
    ("Cyan", 0x3BDDE6),
    ("Blue", 0x5B9DFF),
    ("Purple", 0xB48CFF),
    ("Pink", 0xFF7AC6),
    ("Orange", 0xFF9F43),
    ("Green", 0x4ADE80),
    ("White", 0xE8E8E8),
];
const SEE_THROUGH_MAX: u32 = 60; // % the glass can be made see-through

/// The chosen accent colour.
fn accent() -> u32 {
    ACCENTS[(CONFIG.lock().unwrap().accent as usize).min(ACCENTS.len() - 1)].1
}

/// How opaque the glass is (the setting is how see-through it is).
fn glass_alpha() -> f32 {
    1.0 - CONFIG.lock().unwrap().see_through.min(SEE_THROUGH_MAX) as f32 / 100.0
}
const VPN_DROPPED_COLOR: u32 = BAD; // dropped without being turned off (until reconnect or a click)

// Adapter names that usually mean "this is a VPN" (lower case).
const VPN_WORDS: &[&str] = &[
    "vpn", "wireguard", "wintun", "tap-windows", "openvpn", "nordlynx", "tailscale", "zerotier", "anyconnect",
    "fortinet", "forticlient", "globalprotect", "pangp", "juniper", "pulse secure", "sonicwall", "check point",
    "openconnect", "proton", "mullvad", "expressvpn", "surfshark",
];

// ---- Messages and ids ----
const WM_APP_UPDATE: u32 = WM_APP + 1;
const WM_APP_TRAY: u32 = WM_APP + 2;
const WM_APP_TRAFFIC: u32 = WM_APP + 3;
const WM_APP_ALERT: u32 = WM_APP + 4;
const WM_APP_SPEED: u32 = WM_APP + 5; // speed test: redraw
const WM_APP_QUIT: u32 = WM_APP + 6; // close: Windows lets a normal program send this to an admin copy too
const TIMER_WATCH: usize = 1;
const TIMER_ANIM: usize = 2;
const TIMER_HOVER: usize = 3;
const CLOSE_DELAY_MS: u32 = 300; // island stays open this long after the mouse leaves
const TIMER_ALERT: usize = 4;
const TIMER_TIP: usize = 5; // a tooltip shows when this fires (Windows' tooltip delay)
const ALERT_SHOW_MS: u32 = 7000; // how long an alert card stays up (longer while the mouse is on it)
const ALERT_H: f32 = 76.0; // alert card height (same width as the island)
const ID_SETTINGS: usize = 1001;
const ID_TOGGLE: usize = 1002;
const ID_EXIT: usize = 1003;

// ---- Shared state ----
#[derive(Clone, PartialEq)]
struct Config {
    host: String,
    interval_s: u32,
    warn_ms: u32,
    vpn_match: String,
    graph_min: u32, // how far back the island graph goes
    bar_traffic: bool, // show upload/download in the bar
    alert_vpn: bool,     // notify when the VPN drops / comes back
    alert_offline: bool, // notify when the internet goes down / comes back
    alert_slow: bool,    // notify when the ping stays slow for 30 s
    alert_busy: bool,    // name the app when the ping jumps because of it (see busy)
    alert_leak: bool,    // DNS or IPv6 can go around the VPN (see leakcheck)
    alert_place: bool,   // another VPN location is usually faster (see vpnlog)
    hint_day: String,    // the day that was last said
    alert_newapp: bool,  // an app goes online for the first time (see newapp)
    limit_mb: u32,       // data allowed per month, in millions of bytes; 0 = no limit
    month_day: u32,      // the day of the month it starts again
    alert_hotspot: bool, // a lot of data on a phone hotspot (see hotspot)
    alert_windows: bool, // also send a Windows notification (hidden by Do not disturb)
    router: String,      // router to ping; empty = the Wi-Fi's gateway
    dns_name: String,    // name looked up to check DNS works
    alert_dns: bool,     // notify when DNS stops / starts working
    alert_weak: bool,    // notify when the Wi-Fi signal stays weak
    alert_router: bool,  // notify when the router stops / starts answering
    alert_daily: bool,   // a summary card of yesterday when a new day starts
    alert_weekly: bool,  // ... and of the last 7 days on Mondays
    auto_check: bool,    // find the cause (check.rs) when the ping stays high or the internet drops
    graph_view: u32,     // island graph: 0 = ping + traffic, 1 = ping, 2 = traffic, 3 = apps, 4 = last 24 hours (click the graph to switch)
    position: u32,       // where the bar sits: see POSITIONS
    screen: u32,         // which screen: 0 = the main one, n = the nth other one, FOLLOW_MOUSE (see work_area)
    more_hosts: [String; 2], // other servers to ping, for the island only; empty = none
    accent: u32,         // index into ACCENTS
    see_through: u32,    // % the glass lets the desktop show through
    theme: u32,          // index into THEMES
    speed_single: bool,  // speed test over one connection instead of several
    speed_quick: bool,   // shorter speed test (Quick) instead of Full
    kill_switch: bool,   // only the VPN may reach the internet (needs administrator)
    tooltips: bool,      // describe island items when the pointer rests on them
    set_w: u32,          // size of the settings window inside its frame (logical pixels)
    set_h: u32,
    open_click: bool,    // the bar opens the island when clicked, not when hovered
    ks_allow: Vec<String>, // programs the kill switch lets online without the VPN
    ks_block: Vec<String>, // programs that never get online, VPN or not
    ks_keep: bool,         // the kill switch goes on blocking when the widget closes
    admin_start: String,   // the exe a sign-in task starts as administrator (see signin); empty = no task
    check_updates: bool,   // ask GitHub once a day if there's a newer version (see update)
    show_router: bool,     // the router's ping in the island's top line
    welcome: u32,          // the welcome card that's next (see welcome)
    update_told: String,   // the newer version a card was already shown for
}

static CONFIG: Mutex<Config> =
    Mutex::new(Config { host: String::new(), interval_s: 2, warn_ms: 150, vpn_match: String::new(), graph_min: 2, bar_traffic: false, alert_vpn: true, alert_offline: true, alert_slow: false, alert_busy: true, alert_leak: true, alert_place: true, hint_day: String::new(), alert_newapp: true, limit_mb: 0, month_day: 1, alert_hotspot: true, alert_windows: false, router: String::new(), dns_name: String::new(), alert_dns: true, alert_weak: true, alert_router: true, alert_daily: true, alert_weekly: true, auto_check: true, graph_view: 0, position: 0, screen: 0, more_hosts: [String::new(), String::new()], accent: 0, see_through: 8, theme: 0, speed_single: false, speed_quick: false, kill_switch: false, tooltips: true, set_w: settings::WIN_W as u32, set_h: settings::WIN_H as u32, open_click: false, ks_allow: Vec::new(), ks_block: Vec::new(), ks_keep: false, admin_start: String::new(), check_updates: false, show_router: false, welcome: 1, update_told: String::new() });
static TRAFFIC: Mutex<VecDeque<(Instant, u64, u64)>> = Mutex::new(VecDeque::new()); // (when, up B/s, down B/s), every second
static DNS_DOWN: AtomicBool = AtomicBool::new(false); // lookups failing while the ping works
static PING_THREAD: OnceLock<std::thread::Thread> = OnceLock::new(); // woken early when settings change
static ROUTER_MS: AtomicI32 = AtomicI32::new(-2); // router ping: -2 = none, -1 = no reply, -3 = can't be pinged (VPN firewall / router ignores pings), else ms
#[derive(Clone)]
struct Alert {
    title: String,
    text: String,
    color: u32, // BAD / SLOW for problems, GOOD for "it's fine again"
    button: Option<&'static str>, // a button on the card (the kill switch's "Allow internet")
    sticky: bool, // stays up until clicked (others go in between), instead of going after a few seconds
    lasting: bool, // still worth reading much later (a summary), so it waits as long as needed
    step: u32,    // a welcome card (see welcome), or 0
    app: Option<String>, // the program this card's "Block" button is about
}
static ALERT_BUTTON: Mutex<[f32; 4]> = Mutex::new([0.0; 4]); // the alert card's button, if any
static ALERT_SECOND: Mutex<[f32; 4]> = Mutex::new([0.0; 4]); // a welcome card's second button
static CARD_H: AtomicU32 = AtomicU32::new(0); // f32 bits: height of the card shown last
static ALERTS: Mutex<Vec<Alert>> = Mutex::new(Vec::new()); // waiting to be shown by the UI thread
static SHOWN_ALERT: Mutex<Option<Alert>> = Mutex::new(None); // the alert card on screen
static MODE: AtomicU32 = AtomicU32::new(0); // f32 bits: expanded shape, 0 = island, 1 = alert card
static PING_MS: AtomicI32 = AtomicI32::new(-2); // -2 = waiting, -1 = offline, else ms
static HISTORY: Mutex<VecDeque<(Instant, i32)>> = Mutex::new(VecDeque::new()); // (when, ms or -1)
#[derive(Clone)]
struct Vpn {
    name: String,   // connection name, e.g. "WindscribeOpenVPN"
    protocol: Option<&'static str>, // e.g. "OpenVPN", "WireGuard"
}
static VPN_NAME: Mutex<Option<Vpn>> = Mutex::new(None); // Some when a VPN is up
static LAN: Mutex<Option<lan::Lan>> = Mutex::new(None); // the Wi-Fi / Ethernet network we're on
static VPN_DROPPED: AtomicBool = AtomicBool::new(false); // a connected VPN went away
static VPN_LAST: Mutex<String> = Mutex::new(String::new()); // name of the VPN that dropped
#[derive(Clone)]
struct Location {
    place: String, // e.g. "Amsterdam, NL"
    ip: String,    // public IP the internet sees
}
static VPN_LOC: Mutex<Option<Location>> = Mutex::new(None);
static UP_BPS: AtomicU64 = AtomicU64::new(0); // bytes per second
static DOWN_BPS: AtomicU64 = AtomicU64::new(0);

// Adapter name / driver keywords -> protocol label shown in the island (lower case).
const PROTOCOLS: &[(&str, &str)] = &[
    ("wireguard", "WireGuard"),
    ("wintun", "WireGuard"),
    ("nordlynx", "WireGuard"),
    ("tailscale", "WireGuard"),
    ("openvpn", "OpenVPN"),
    ("tap-windows", "OpenVPN"),
    ("ikev2", "IKEv2"),
    ("l2tp", "L2TP"),
    ("sstp", "SSTP"),
    ("pptp", "PPTP"),
    ("anyconnect", "AnyConnect"),
    ("openconnect", "AnyConnect"),
    ("globalprotect", "GlobalProtect"),
    ("pangp", "GlobalProtect"),
    ("fortinet", "FortiClient"),
    ("forticlient", "FortiClient"),
    ("zerotier", "ZeroTier"),
];
/// The other servers' pings, by their place in Config::more_hosts.
struct More {
    host: String, // the one these pings are to
    ms: i32,      // like PING_MS
    history: VecDeque<(Instant, i32)>,
}
static MORE: Mutex<[More; 2]> = Mutex::new([const { More { host: String::new(), ms: -2, history: VecDeque::new() } }; 2]);
static SHOWN_SERVER: AtomicU32 = AtomicU32::new(0); // which server the island shows, in servers()
static SERVER_AREA: Mutex<[f32; 4]> = Mutex::new([0.0; 4]); // the island's ping, to click to the next server

/// The servers the island can show: the main one (None), then the others that are set.
fn servers(cfg: &Config) -> Vec<Option<usize>> {
    std::iter::once(None).chain((0..2).filter(|&i| !cfg.more_hosts[i].is_empty()).map(Some)).collect()
}
/// The one it shows now.
fn shown_server(cfg: &Config) -> Option<usize> {
    servers(cfg).get(SHOWN_SERVER.load(Relaxed) as usize).copied().flatten()
}
/// To the next server (or back again).
fn step_server(back: bool) {
    let n = servers(&CONFIG.lock().unwrap()).len() as u32;
    let now = SHOWN_SERVER.load(Relaxed).min(n - 1);
    SHOWN_SERVER.store((now + if back { n - 1 } else { 1 }) % n, Relaxed);
}
/// A server's pings so far.
fn history_of(server: Option<usize>) -> Vec<(Instant, i32)> {
    match server {
        None => HISTORY.lock().unwrap().iter().copied().collect(),
        Some(i) => MORE.lock().unwrap()[i].history.iter().copied().collect(),
    }
}

static KICK: AtomicBool = AtomicBool::new(false); // wake the ping thread early
static WANT_VISIBLE: AtomicBool = AtomicBool::new(true);
static HOVER: AtomicBool = AtomicBool::new(false);
static PINNED: AtomicBool = AtomicBool::new(false); // double-click keeps the island open
static SKIP_UP: AtomicBool = AtomicBool::new(false); // ignore the mouse release that ends a double-click
static OUTSIDE_MS: AtomicU32 = AtomicU32::new(0);
static MOUSE: Mutex<(f32, f32)> = Mutex::new((-1.0, -1.0)); // pointer in the widget (client px); -1 when away
// Tooltips: the areas drawn this frame that have a description, the one waiting for
// its delay, and the one on screen.
static TIPS: Mutex<Vec<([f32; 4], String)>> = Mutex::new(Vec::new());
static TIP_WAIT: Mutex<Option<[f32; 4]>> = Mutex::new(None);
static TIP_SHOWN: Mutex<Option<[f32; 4]>> = Mutex::new(None);
/// Says what the area under `r` is, if the pointer rests on it.
fn tip(r: [f32; 4], text: impl Into<String>) {
    TIPS.lock().unwrap().push((r, text.into()));
}
static MENU_OPEN: AtomicBool = AtomicBool::new(false); // a menu of ours is up: don't cover it, and keep the island open
static CLICK_OPEN: AtomicBool = AtomicBool::new(false); // "open by click": the bar was clicked (until the pointer leaves)
static KILL_ICON: Mutex<[f32; 4]> = Mutex::new([0.0; 4]); // the island's kill switch button: x, y, w, h
static SPEED_ICON: Mutex<[f32; 4]> = Mutex::new([0.0; 4]); // where the gauge icon was drawn: x, y, w, h
static SPEED_BUTTON: Mutex<[f32; 4]> = Mutex::new([0.0; 4]); // Start / Stop / Cancel
static SPEED_CLOSE: Mutex<[f32; 4]> = Mutex::new([0.0; 4]); // Cancel next to Start (before a test)
static APPS_SCROLL: AtomicU32 = AtomicU32::new(0); // first app shown in the island's apps view (mouse wheel)
const APPS_ROWS: usize = 3; // apps shown at once
static SPEED_MODES: Mutex<[[f32; 4]; 4]> = Mutex::new([[0.0; 4]; 4]); // Multi / Single / Quick / Full (before a test)
static HOT: AtomicU32 = AtomicU32::new(0); // which of those the pointer is on (to redraw on change)

fn inside(r: [f32; 4], p: (f32, f32)) -> bool {
    p.0 >= r[0] && p.0 < r[0] + r[2] && p.1 >= r[1] && p.1 < r[1] + r[3]
}
fn mouse_over(r: [f32; 4]) -> bool {
    inside(r, *MOUSE.lock().unwrap())
}
static ANIM: AtomicU32 = AtomicU32::new(0); // f32 bits, 0 = pill, 1 = island
static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);
static SETTINGS_HWND: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static TRAY_ICON: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static TRAY_COLOR: AtomicU32 = AtomicU32::new(u32::MAX);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static DPI: AtomicI32 = AtomicI32::new(96);

fn scale() -> f32 {
    DPI.load(Relaxed) as f32 / 96.0
}
fn s(v: i32) -> i32 {
    v * DPI.load(Relaxed) / 96
}
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}
fn hinst() -> HINSTANCE {
    unsafe { GetModuleHandleW(null()) }
}
fn colorref(c: u32) -> u32 {
    let c = themed(c);
    (c >> 16 & 0xFF) | (c & 0xFF00) | (c & 0xFF) << 16
}
fn argb(c: u32, alpha: f32) -> u32 {
    ((alpha.clamp(0.0, 1.0) * 255.0) as u32) << 24 | (themed(c) & 0xFFFFFF)
}

// ---- Light / dark ----
// Everything is designed dark; in light mode every colour drawn goes through this
// table on its way to the screen (argb / colorref), so the drawing code stays as is.
static LIGHT: AtomicBool = AtomicBool::new(false);
const THEMES: [&str; 3] = ["Follow Windows", "Dark", "Light"];

fn themed(c: u32) -> u32 {
    if !LIGHT.load(Relaxed) {
        return c;
    }
    match c & 0xFFFFFF {
        // Bar, island and alert cards
        0x1C1C22 => 0xF5F5F8, // glass
        0xFFFFFF => 0x000000, // faint edges, tracks and chips
        0xF2F2F5 => 0x1B1B20, // text
        0x9A9AA6 => 0x5F5F6B, // muted text
        0xB4B4C0 => 0x4A4A55, // alert text
        0x8A8A94 => 0x70707A, // waiting
        0x6A6A74 => 0x8A8A94, // no VPN
        0x3CCB6A => 0x1E9446, // good
        0xF0AA28 => 0xB97400, // slow
        0xEB4646 => 0xD12F2F, // bad
        0x6FA8FF => 0x2D6BD2, // download, blue
        0xB48CFF => 0x7646D6, // upload, purple
        // Accents not already above
        0x3BDDE6 => 0x0E97A6,
        0x5B9DFF => 0x2D6BD2,
        0xFF7AC6 => 0xC93A8C,
        0xFF9F43 => 0xC9650E,
        0x4ADE80 => 0x1E9446,
        0xE8E8E8 => 0x2A2A2A,
        // Settings window
        0x202020 => 0xF3F3F3, // background
        0x2B2B2B => 0xFBFBFB, // cards
        0x353535 => 0xE3E3E3, // card edges
        0x2E2E2E => 0xE6E6E6, // selected tab
        0x282828 => 0xECECEC, // hovered tab
        0x1C1C1C => 0xFFFFFF, // text boxes
        0x414141 => 0xC9C9C9, // text box edges
        0x5A5A5A => 0xC2C2C2, // slider track
        0x454545 => 0xFFFFFF, // slider thumb
        0x9A9A9A => 0x6E6E6E, // switch off
        0x101010 => 0xFFFFFF, // knob on a switch that's on
        x => x,
    }
}

/// Should the widget be light? Follows Windows' app mode unless set in Appearance.
fn want_light() -> bool {
    match CONFIG.lock().unwrap().theme {
        1 => false,
        2 => true,
        _ => unsafe {
            use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
            let mut v: u32 = 0;
            let mut size = 4u32;
            let key = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
            let ok = RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), wide("AppsUseLightTheme").as_ptr(), RRF_RT_REG_DWORD, null_mut(), &mut v as *mut u32 as *mut c_void, &mut size);
            ok == 0 && v != 0
        },
    }
}

/// "a|b" from the ini as a list of files.
fn path_list(v: &str) -> Vec<String> {
    v.split('|').map(str::trim).filter(|p| !p.is_empty()).map(String::from).collect()
}

// ---- Start with Windows: an entry in the user's Run key (no admin needed) ----
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_NAME: &str = "PingIsland";

/// The command in the Run key, if there is one.
fn autostart_entry() -> Option<String> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
    let mut buf = [0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    let ok = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, wide(RUN_KEY).as_ptr(), wide(RUN_NAME).as_ptr(), RRF_RT_REG_SZ, null_mut(), buf.as_mut_ptr() as *mut c_void, &mut size)
    };
    (ok == 0).then(|| String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1)]))
}

fn autostart_on() -> bool {
    autostart_entry().is_some() || signin::on()
}

/// Adds or removes the Run entry. It points at this exe, quoted.
fn set_autostart(on: bool) {
    use windows_sys::Win32::System::Registry::{RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
    unsafe {
        if on {
            let Ok(exe) = std::env::current_exe() else { return };
            let cmd = wide(&format!("\"{}\"", exe.display()));
            RegSetKeyValueW(HKEY_CURRENT_USER, wide(RUN_KEY).as_ptr(), wide(RUN_NAME).as_ptr(), REG_SZ, cmd.as_ptr() as *const c_void, (cmd.len() * 2) as u32);
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(RUN_KEY).as_ptr(), wide(RUN_NAME).as_ptr());
        }
    }
}

/// The exe was moved since the entry was made: point the entry at where it is now.
fn autostart_follow_exe() {
    let (Some(entry), Ok(exe)) = (autostart_entry(), std::env::current_exe()) else { return };
    if entry.trim_matches('"') != exe.display().to_string() {
        set_autostart(true);
    }
}

/// Picks light or dark again; redraws everything if it changed.
fn refresh_theme() {
    let light = want_light();
    if LIGHT.swap(light, Relaxed) != light {
        unsafe {
            settings::retheme();
            let hwnd = MAIN_HWND.load(Relaxed) as HWND;
            if !hwnd.is_null() {
                render(hwnd);
            }
        }
    }
}
#[derive(PartialEq)]
enum VpnState {
    On,
    Off,
    Dropped,
}
fn vpn_state() -> VpnState {
    if VPN_NAME.lock().unwrap().is_some() {
        VpnState::On
    } else if VPN_DROPPED.load(Relaxed) {
        VpnState::Dropped
    } else {
        VpnState::Off
    }
}
fn vpn_color() -> u32 {
    match vpn_state() {
        VpnState::On => VPN_ON,
        VpnState::Off => VPN_OFF,
        VpnState::Dropped => VPN_DROPPED_COLOR,
    }
}

// ---- Config file (pingisland.ini, see files.rs) ----
fn config_path() -> std::path::PathBuf {
    files::path("pingisland.ini")
}

/// The settings file was there but no use, so the defaults are used (a card says so).
static SETTINGS_LOST: AtomicBool = AtomicBool::new(false);

/// There's at least one setting in it.
fn has_settings(text: &str) -> bool {
    text.lines().filter_map(|l| l.split_once('=')).any(|(k, _)| {
        let k = k.trim();
        !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

/// The settings' text; None the first time the app runs.
fn settings_text() -> Option<String> {
    let path = config_path();
    match files::read(&path) {
        Ok(text) if has_settings(&text) => return Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        _ => {}
    }
    SETTINGS_LOST.store(true, Relaxed);
    let _ = std::fs::copy(&path, files::path("pingisland-damaged.ini")); // the next change writes over it
    Some(String::new())
}

fn load_config() {
    let mut cfg = CONFIG.lock().unwrap();
    cfg.host = "8.8.8.8".into();
    cfg.dns_name = "google.com".into();
    if let Some(text) = settings_text() {
        cfg.welcome = welcome::UPDATES; // settings from before there were welcome cards
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            match k.trim() {
                "host" if !host_name(v).is_empty() => cfg.host = host_name(v).into(),
                "host2" => cfg.more_hosts[0] = host_name(v).into(),
                "host3" => cfg.more_hosts[1] = host_name(v).into(),
                "interval" => cfg.interval_s = v.parse().unwrap_or(2).clamp(1, 3600),
                "warn" => cfg.warn_ms = v.parse().unwrap_or(150).clamp(1, 10000),
                "vpn_match" => cfg.vpn_match = v.into(),
                "graph" => cfg.graph_min = v.parse().unwrap_or(2).clamp(1, GRAPH_MAX_MIN),
                "bar_traffic" => cfg.bar_traffic = v == "1",
                "alert_vpn" => cfg.alert_vpn = v == "1",
                "alert_offline" => cfg.alert_offline = v == "1",
                "alert_slow" => cfg.alert_slow = v == "1",
                "alert_busy" => cfg.alert_busy = v == "1",
                "alert_leak" => cfg.alert_leak = v == "1",
                "alert_place" => cfg.alert_place = v == "1",
                "hint_day" => cfg.hint_day = v.into(),
                "alert_newapp" => cfg.alert_newapp = v == "1",
                "limit_mb" => cfg.limit_mb = v.parse().unwrap_or(0),
                "month_day" => cfg.month_day = v.parse().unwrap_or(1).clamp(1, 31),
                "alert_hotspot" => cfg.alert_hotspot = v == "1",
                "alert_windows" => cfg.alert_windows = v == "1",
                "router" => cfg.router = host_name(v).into(),
                "dns_name" if !host_name(v).is_empty() => cfg.dns_name = host_name(v).into(),
                "alert_dns" => cfg.alert_dns = v == "1",
                "alert_weak" => cfg.alert_weak = v == "1",
                "alert_router" => cfg.alert_router = v == "1",
                "alert_daily" => cfg.alert_daily = v == "1",
                "alert_weekly" => cfg.alert_weekly = v == "1",
                "auto_check" => cfg.auto_check = v == "1",
                "graph_view" => cfg.graph_view = v.parse().unwrap_or(0).min(GRAPH_VIEWS - 1),
                "position" => cfg.position = v.parse().unwrap_or(0).min(POSITIONS.len() as u32 - 1),
                "screen" => cfg.screen = v.parse().unwrap_or(0),
                "accent" => cfg.accent = v.parse().unwrap_or(0).min(ACCENTS.len() as u32 - 1),
                "see_through" => cfg.see_through = v.parse().unwrap_or(8).min(SEE_THROUGH_MAX),
                "theme" => cfg.theme = v.parse().unwrap_or(0).min(THEMES.len() as u32 - 1),
                "speed_single" => cfg.speed_single = v == "1",
                "speed_quick" => cfg.speed_quick = v == "1",
                "kill_switch" => cfg.kill_switch = v == "1",
                "tooltips" => cfg.tooltips = v == "1",
                "open_click" => cfg.open_click = v == "1",
                "set_w" => cfg.set_w = v.parse().unwrap_or(settings::WIN_W as u32),
                "set_h" => cfg.set_h = v.parse().unwrap_or(settings::WIN_H as u32),
                "ks_allow" => cfg.ks_allow = path_list(v),
                "ks_block" => cfg.ks_block = path_list(v),
                "ks_keep" => cfg.ks_keep = v == "1",
                "admin_start" => cfg.admin_start = v.into(),
                "check_updates" => cfg.check_updates = v == "1",
                "show_router" => cfg.show_router = v == "1",
                "welcome" => cfg.welcome = v.parse().unwrap_or(welcome::UPDATES),
                "update_told" => cfg.update_told = v.into(),
                _ => {}
            }
        }
    }
}

/// Makes new settings take effect: saves them and pings again straight away.
fn apply_config(cfg: Config) {
    let old = CONFIG.lock().unwrap().clone();
    if cfg == old {
        return;
    }
    save_config(&cfg);
    let host_changed = cfg.host != old.host;
    *CONFIG.lock().unwrap() = cfg;
    refresh_theme();
    if host_changed {
        HISTORY.lock().unwrap().clear();
        PING_MS.store(-2, Relaxed);
    }
    KICK.store(true, Relaxed);
    if let Some(t) = PING_THREAD.get() {
        t.unpark();
    }
    unsafe { PostMessageW(MAIN_HWND.load(Relaxed) as HWND, WM_APP_UPDATE, 0, 0) };
}

fn save_config(cfg: &Config) {
    let text = format!(
        "host={}\nhost2={}\nhost3={}\ninterval={}\nwarn={}\nvpn_match={}\ngraph={}\nbar_traffic={}\nalert_vpn={}\nalert_offline={}\nalert_slow={}\nalert_busy={}\nalert_leak={}\nalert_place={}\nhint_day={}\nalert_newapp={}\nlimit_mb={}\nmonth_day={}\nalert_hotspot={}\nalert_windows={}\nrouter={}\ndns_name={}\nalert_dns={}\nalert_weak={}\nalert_router={}\nalert_daily={}\nalert_weekly={}\nauto_check={}\ngraph_view={}\nposition={}\nscreen={}\naccent={}\nsee_through={}\ntheme={}\nspeed_single={}\nspeed_quick={}\nkill_switch={}\ntooltips={}\nopen_click={}\nset_w={}\nset_h={}\nks_allow={}\nks_block={}\nks_keep={}\nadmin_start={}\ncheck_updates={}\nshow_router={}\nwelcome={}\nupdate_told={}\n",
        cfg.host, cfg.more_hosts[0], cfg.more_hosts[1], cfg.interval_s, cfg.warn_ms, cfg.vpn_match, cfg.graph_min, cfg.bar_traffic as u8,
        cfg.alert_vpn as u8, cfg.alert_offline as u8, cfg.alert_slow as u8, cfg.alert_busy as u8, cfg.alert_leak as u8, cfg.alert_place as u8, cfg.hint_day, cfg.alert_newapp as u8, cfg.limit_mb, cfg.month_day, cfg.alert_hotspot as u8, cfg.alert_windows as u8, cfg.router,
        cfg.dns_name, cfg.alert_dns as u8, cfg.alert_weak as u8, cfg.alert_router as u8, cfg.alert_daily as u8, cfg.alert_weekly as u8, cfg.auto_check as u8, cfg.graph_view, cfg.position, cfg.screen, cfg.accent, cfg.see_through, cfg.theme, cfg.speed_single as u8, cfg.speed_quick as u8, cfg.kill_switch as u8, cfg.tooltips as u8, cfg.open_click as u8, cfg.set_w, cfg.set_h, cfg.ks_allow.join("|"), cfg.ks_block.join("|"), cfg.ks_keep as u8, cfg.admin_start, cfg.check_updates as u8, cfg.show_router as u8, cfg.welcome, cfg.update_told
    );
    let _ = files::write(&config_path(), text);
}

// ---- Network checks (run on a background thread) ----
/// The name in what was typed or pasted as a server: "https://google.com/maps" and
/// "google.com:443" are google.com.
fn host_name(text: &str) -> &str {
    let t = text.trim();
    let t = t.split_once("://").map_or(t, |(_, rest)| rest);
    let t = t.split(['/', '\\', '?', '#']).next().unwrap_or(t);
    let t = t.rsplit_once('@').map_or(t, |(_, name)| name);
    match t.split_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name.trim(),
        _ => t.trim(),
    }
}

fn resolve(host: &str) -> Option<Ipv4Addr> {
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return Some(ip);
    }
    (host, 0).to_socket_addrs().ok()?.find_map(|a| match a.ip() {
        std::net::IpAddr::V4(v4) => Some(v4),
        _ => None,
    })
}

fn ping_once(icmp: HANDLE, host: &str, timeout_ms: u32) -> i32 {
    let Some(ip) = resolve(host) else { return -1 };
    let data = *b"pingisland-probe";
    let mut reply = [0u64; 32]; // 256 bytes, enough for one reply + data
    unsafe {
        let n = IcmpSendEcho(
            icmp,
            u32::from_ne_bytes(ip.octets()),
            data.as_ptr() as *const c_void,
            data.len() as u16,
            null(),
            reply.as_mut_ptr() as *mut c_void,
            size_of::<[u64; 32]>() as u32,
            timeout_ms,
        );
        let r = &*(reply.as_ptr() as *const ICMP_ECHO_REPLY);
        if n == 0 || r.Status != 0 {
            return -1;
        }
        r.RoundTripTime as i32
    }
}

unsafe fn wstr(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0;
    while *p.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
}

/// Drops protocol words from an adapter name, since the protocol has its own label:
/// "WindscribeOpenVPN" -> "Windscribe". Keeps the name as it is if nothing would be left.
fn clean_vpn_name(name: &str) -> String {
    const WORDS: &[&str] = &["openvpn", "wireguard", "ikev2", "l2tp", "sstp", "pptp", "wintun"];
    let mut out = name.to_string();
    for w in WORDS {
        while let Some(i) = out.to_ascii_lowercase().find(w) {
            out.replace_range(i..i + w.len(), " ");
        }
    }
    let out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    let out = out.trim_matches(|c: char| " -_()".contains(c)).to_string();
    if out.is_empty() { name.to_string() } else { out }
}

/// Whether an adapter is the VPN's: the settings' name if given, else a VPN-like one.
unsafe fn vpn_hit(a: &IP_ADAPTER_ADDRESSES_LH, needle: &str) -> bool {
    let name = format!("{} {}", wstr(a.FriendlyName), wstr(a.Description)).to_lowercase();
    if needle.is_empty() {
        a.IfType == 23 /* PPP */ || a.IfType == 53 /* virtual */ || VPN_WORDS.iter().any(|w| name.contains(w))
    } else {
        name.contains(needle)
    }
}

/// Returns the connected VPN adapter, if any.
fn detect_vpn(matcher: &str) -> Option<Vpn> {
    let needle = matcher.trim().to_lowercase();
    let list = net::adapters(false);
    let a = list.up().find(|a| unsafe { vpn_hit(a, &needle) })?;
    let (friendly, desc) = unsafe { (wstr(a.FriendlyName), wstr(a.Description)) };
    let name = format!("{friendly} {desc}").to_lowercase();
    let mut protocol = PROTOCOLS.iter().find(|(k, _)| name.contains(k)).map(|(_, p)| *p);
    if protocol.is_none() && a.IfType == 23 {
        protocol = Some("Windows VPN"); // built-in VPN (PPP)
    }
    Some(Vpn { name: clean_vpn_name(&friendly), protocol })
}

// ---- VPN location (HTTPS lookup of the public IP, own thread) ----
fn http_get(host: &str, path: &str) -> Option<String> {
    unsafe {
        let session = WinHttpOpen(wide("PingIsland").as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0);
        if session.is_null() {
            return None;
        }
        WinHttpSetTimeouts(session, 5000, 5000, 5000, 5000);
        let conn = WinHttpConnect(session, wide(host).as_ptr(), 443, 0);
        let req = if conn.is_null() {
            null_mut()
        } else {
            WinHttpOpenRequest(conn, wide("GET").as_ptr(), wide(path).as_ptr(), null(), null(), null(), WINHTTP_FLAG_SECURE)
        };
        let ok = !req.is_null()
            && WinHttpSendRequest(req, null(), 0, null(), 0, 0, 0) != 0
            && WinHttpReceiveResponse(req, null_mut()) != 0;
        let mut body = Vec::new();
        if ok {
            let mut buf = [0u8; 4096];
            loop {
                let mut n = 0u32;
                if WinHttpReadData(req, buf.as_mut_ptr() as *mut c_void, buf.len() as u32, &mut n) == 0 || n == 0 {
                    break;
                }
                body.extend_from_slice(&buf[..n as usize]);
            }
        }
        for h in [req, conn, session] {
            if !h.is_null() {
                WinHttpCloseHandle(h);
            }
        }
        if ok { String::from_utf8(body).ok() } else { None }
    }
}

/// Reads a string value from flat JSON like {"city": "Amsterdam"}.
fn json_str(body: &str, key: &str) -> Option<String> {
    let rest = &body[body.find(&format!("\"{key}\""))? + key.len() + 2..];
    let rest = rest.trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let value = &rest[..rest.find('"')?];
    (!value.is_empty()).then(|| value.to_string())
}

fn lookup_location() -> Option<Location> {
    let body = http_get(LOCATION_HOST, LOCATION_PATH)?;
    let country = json_str(&body, "country");
    let city = json_str(&body, "city").or_else(|| json_str(&body, "region"));
    let place = match (city, country) {
        (Some(c), Some(k)) => format!("{c}, {k}"),
        (Some(c), None) => c,
        (None, Some(k)) => k,
        (None, None) => return None,
    };
    Some(Location { place, ip: json_str(&body, "ip").unwrap_or_default() })
}

fn location_loop() {
    let mut last: Option<String> = None; // VPN name we last looked up for
    let mut next: Option<Instant> = None;
    let mut since_change = 0;
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let current = VPN_NAME.lock().unwrap().as_ref().map(|v| v.name.clone());
        if current != last {
            // VPN connected, disconnected or switched: forget the old place.
            last = current.clone();
            *VPN_LOC.lock().unwrap() = None;
            vpnlog::moved();
            unsafe { PostMessageW(MAIN_HWND.load(Relaxed) as HWND, WM_APP_UPDATE, 0, 0) };
            next = current.map(|_| Instant::now() + Duration::from_secs(3)); // let the tunnel settle
            since_change = 0;
        }
        let Some(due) = next else { continue };
        if Instant::now() < due {
            continue;
        }
        let loc = lookup_location();
        let found = loc.is_some();
        if VPN_NAME.lock().unwrap().as_ref().map(|v| v.name.clone()) == last {
            if let (Some(l), Some(vpn)) = (&loc, &last) {
                let proto = VPN_NAME.lock().unwrap().as_ref().and_then(|v| v.protocol).unwrap_or_default();
                let net = LAN.lock().unwrap().as_ref().map_or(String::new(), |l| if l.name.is_empty() { l.kind.into() } else { l.name.clone() });
                vpnlog::seen_at(vpnlog::At { vpn: vpn.clone(), name: l.place.clone(), proto: proto.into(), net });
            }
            if found {
                *VPN_LOC.lock().unwrap() = loc;
            }
            unsafe { PostMessageW(MAIN_HWND.load(Relaxed) as HWND, WM_APP_UPDATE, 0, 0) };
        }
        since_change += 1;
        // Check again soon after a change (routes can lag), then every couple of minutes.
        let wait = if !found { 30 } else if since_change == 1 { 20 } else { LOCATION_REFRESH_S };
        next = Some(Instant::now() + Duration::from_secs(wait));
    }
}

// ---- Upload / download speed (own thread, once a second) ----
fn traffic_loop() {
    let mut meter = None;
    if let Some(list) = net::counters() {
        let (d, u) = net::total(&list);
        meter = Some(net::Meter::new(&list));
        usage::catch_up(d, u); // what Windows counted while the widget wasn't running
        usage::SINCE_START_DOWN.store(d, Relaxed);
        usage::SINCE_START_UP.store(u, Relaxed);
        usage::save();
    }
    let mut at = Instant::now();
    let mut ticks = 0u32;
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let now = net::counters();
        let secs = at.elapsed().as_secs_f64().max(0.1);
        at = Instant::now();
        if let Some(list) = &now {
            let (d1, u1) = net::total(list);
            let (moved_down, moved_up) = meter.get_or_insert_with(|| net::Meter::new(list)).step(list);
            usage::SINCE_START_DOWN.store(d1, Relaxed);
            usage::SINCE_START_UP.store(u1, Relaxed);
            let net = LAN.lock().unwrap().as_ref().map_or(String::new(), |l| if l.name.is_empty() { l.kind.into() } else { l.name.clone() });
            usage::add(&net, moved_down, moved_up, d1, u1);
            let down = (moved_down as f64 / secs) as u64;
            let up = (moved_up as f64 / secs) as u64;
            DOWN_BPS.store(down, Relaxed);
            UP_BPS.store(up, Relaxed);
            // Keep as much as the longest graph span, like the ping history.
            let mut h = TRAFFIC.lock().unwrap();
            let t = Instant::now();
            h.push_back((t, up, down));
            let keep = Duration::from_secs(GRAPH_MAX_MIN as u64 * 60);
            while h.front().is_some_and(|(w, _, _)| t.duration_since(*w) > keep) {
                h.pop_front();
            }
        }
        ticks += 1;
        if ticks % 60 == 0 {
            usage::save();
        }
        if ticks % 10 == 0 {
            if let Some(al) = usage::limit_alert() {
                usage::save(); // it was said
                push_alert(al);
            }
        }
        // A new day: yesterday's summary card (outages, data, average ping).
        if let Some((title, text)) = usage::take_summary() {
            usage::save();
            if CONFIG.lock().unwrap().alert_daily {
                push_alert(Alert { title, text, color: VPN_ON, button: None, sticky: false, lasting: true, step: 0, app: None });
            }
        }
        // A new week: a card about the last 7 days.
        if usage::take_week() {
            usage::save();
            if CONFIG.lock().unwrap().alert_weekly {
                if let Some(text) = week::card_text() {
                    push_alert(Alert { title: "Your week".into(), text, color: VPN_ON, button: None, sticky: false, lasting: true, step: 0, app: None });
                }
            }
        }
        unsafe { PostMessageW(MAIN_HWND.load(Relaxed) as HWND, WM_APP_TRAFFIC, 0, 0) };
    }
}

/// 200 KB, 1.4 MB (per second).
fn speed(bps: u64) -> String {
    let kb = bps as f64 / 1024.0;
    if kb < 1000.0 { format!("{kb:.0} KB") } else { format!("{:.1} MB", kb / 1024.0) }
}

/// Queues a Windows notification (shown from the tray icon by the UI thread).
fn alert(title: String, text: String, color: u32) {
    push_alert(Alert { title, text, color, button: None, sticky: false, lasting: false, step: 0, app: None });
}
fn push_alert(al: Alert) {
    ALERTS.lock().unwrap().push(al);
    unsafe { PostMessageW(MAIN_HWND.load(Relaxed) as HWND, WM_APP_ALERT, 0, 0) };
}

const OFFLINE_AFTER: u32 = 3; // failed pings in a row before "Internet is down"
const SLOW_FOR_S: u64 = 30; // pings must be above "Slow above" this long, or longer with few pings a minute
const WEAK_DBM: i32 = -75; // Wi-Fi signal below this is weak (one bar) ...
const WEAK_OK_DBM: i32 = -70; // ... and counts as fine again from this (so it doesn't flap)
const WEAK_FOR_S: u64 = 30; // weak this long before the alert
const ROUTER_DOWN_AFTER: u32 = 3; // missed router pings in a row before "Router isn't answering"

/// Jitter: average difference between back-to-back successful pings over the last `secs` seconds.
fn jitter_ms(h: &[(Instant, i32)], secs: u64) -> Option<i32> {
    let now = Instant::now();
    let ok: Vec<i32> =
        h.iter().filter(|(t, m)| *m >= 0 && now.duration_since(*t).as_secs() <= secs).map(|(_, m)| *m).collect();
    if ok.len() < 3 {
        return None;
    }
    let total: i32 = ok.windows(2).map(|p| (p[1] - p[0]).abs()).sum();
    Some(total / (ok.len() - 1) as i32)
}

/// Average ping over the last `secs` seconds, if there is that much history.
fn recent_avg(secs: u64) -> Option<i32> {
    average(&recent(secs)?)
}
fn average(ms: &[i32]) -> Option<i32> {
    (!ms.is_empty()).then(|| ms.iter().sum::<i32>() / ms.len() as i32)
}
/// Slow, and not just because of one or two very slow pings: most are above the limit.
fn mostly_above(ms: &[i32], limit: i32) -> bool {
    ms.len() >= 3 && average(ms).is_some_and(|avg| avg > limit) && ms.iter().filter(|m| **m > limit).count() * 2 > ms.len()
}
/// How long to look back for "slow": with few pings a minute it takes longer to tell.
fn slow_window(interval_s: u32) -> u64 {
    (interval_s as u64 * 3).clamp(SLOW_FOR_S, GRAPH_MAX_MIN as u64 * 30)
}
/// The answered pings of the last `secs`, once there are that many seconds to look at.
fn recent(secs: u64) -> Option<Vec<i32>> {
    let h = HISTORY.lock().unwrap();
    let now = Instant::now();
    if h.front().is_none_or(|(t, _)| now.duration_since(*t).as_secs() < secs) {
        return None;
    }
    Some(h.iter().filter(|(t, m)| *m >= 0 && now.duration_since(*t).as_secs() <= secs).map(|(_, m)| *m).collect())
}

const DNS_EVERY_S: u64 = 15; // seconds between DNS checks while it works
const DNS_RETRY_S: u64 = 5; // ... and while it's failing
const DNS_DOWN_AFTER: u32 = 2; // failed lookups in a row before "DNS down"

/// Looks the name up straight from the DNS server (not the cache or hosts file).
fn dns_works(name: &str) -> bool {
    use windows_sys::Win32::NetworkManagement::Dns::{
        DnsFree, DnsFreeRecordList, DnsQuery_W, DNS_QUERY_BYPASS_CACHE, DNS_QUERY_NO_HOSTS_FILE, DNS_TYPE_A,
    };
    let mut records = null_mut();
    let name = wide(name);
    let r = unsafe {
        DnsQuery_W(name.as_ptr(), DNS_TYPE_A, DNS_QUERY_BYPASS_CACHE | DNS_QUERY_NO_HOSTS_FILE, null_mut(), &mut records, null_mut())
    };
    if !records.is_null() {
        unsafe { DnsFree(records as *const c_void, DnsFreeRecordList) };
    }
    r == 0
}

fn dns_loop() {
    let mut fails = 0u32;
    loop {
        let cfg = CONFIG.lock().unwrap().clone();
        let ping_ok = PING_MS.load(Relaxed) >= 0;
        if dns_works(&cfg.dns_name) {
            fails = 0;
            if DNS_DOWN.swap(false, Relaxed) {
                outage::end(outage::Kind::Dns, None);
                if cfg.alert_dns {
                    alert("Websites load again".into(), "DNS lookups work again.".into(), GOOD);
                }
                unsafe { PostMessageW(MAIN_HWND.load(Relaxed) as HWND, WM_APP_UPDATE, 0, 0) };
            }
        } else if ping_ok && !speedtest::busy_within(5) {
            // Only counts while the ping works; otherwise it's just "offline".
            fails += 1;
            if fails >= DNS_DOWN_AFTER && !DNS_DOWN.swap(true, Relaxed) {
                let detail = format!("Ping worked, but {} couldn't be looked up", cfg.dns_name);
                outage::begin(outage::Kind::Dns, detail, (fails as u64 - 1) * DNS_RETRY_S);
                if cfg.alert_dns {
                    let text = "Ping works, but website names can't be looked up (DNS).";
                    alert("Websites won't load".into(), text.into(), BAD);
                }
                unsafe { PostMessageW(MAIN_HWND.load(Relaxed) as HWND, WM_APP_UPDATE, 0, 0) };
            }
        }
        let wait = if fails > 0 { DNS_RETRY_S } else { DNS_EVERY_S };
        std::thread::sleep(Duration::from_secs(wait));
    }
}

/// Pings the other servers. They never raise alerts or count as outages: a game
/// server that ignores pings says nothing about the internet.
fn more_loop() {
    let icmp = unsafe { IcmpCreateFile() };
    loop {
        let cfg = CONFIG.lock().unwrap().clone();
        for (i, host) in cfg.more_hosts.iter().enumerate() {
            let changed = MORE.lock().unwrap()[i].host != *host;
            if changed {
                MORE.lock().unwrap()[i] = More { host: host.clone(), ms: -2, history: VecDeque::new() };
            }
            if host.is_empty() || icmp == INVALID_HANDLE_VALUE {
                continue;
            }
            let ms = ping_once(icmp, host, PING_TIMEOUT_MS);
            let mut more = MORE.lock().unwrap();
            let now = Instant::now();
            let keep = Duration::from_secs(GRAPH_MAX_MIN as u64 * 60);
            more[i].ms = ms;
            more[i].history.push_back((now, ms));
            while more[i].history.front().is_some_and(|(t, _)| now.duration_since(*t) > keep) {
                more[i].history.pop_front();
            }
        }
        std::thread::sleep(Duration::from_secs(cfg.interval_s.max(1) as u64));
    }
}

fn ping_loop() {
    let icmp = unsafe { IcmpCreateFile() };
    lan::init_thread();
    let (mut fails, mut offline_alerted, mut slow_alerted) = (0u32, false, false);
    let mut offline_noted = false; // in the outage history
    let mut router_pingable = false; // the router has answered since it last ignored us
    let (mut router_fails, mut router_alerted) = (0u32, false);
    let (mut weak_since, mut weak_alerted): (Option<Instant>, bool) = (None, false);
    let mut round = 0u32;
    let _ = PING_THREAD.set(std::thread::current());
    loop {
        let cfg = CONFIG.lock().unwrap().clone();
        let ms = if icmp == INVALID_HANDLE_VALUE { -1 } else { ping_once(icmp, &cfg.host, PING_TIMEOUT_MS) };
        PING_MS.store(ms, Relaxed);
        usage::ping(ms); // for the day's average
        day::add(ms);
        if !speedtest::busy_within(5) {
            vpnlog::ping(ms);
        }
        {
            // Keep the longest span the graph can show, so changing the setting keeps old data.
            let mut h = HISTORY.lock().unwrap();
            let now = Instant::now();
            h.push_back((now, ms));
            let keep = Duration::from_secs(GRAPH_MAX_MIN as u64 * 60);
            while h.front().is_some_and(|(t, _)| now.duration_since(*t) > keep) {
                h.pop_front();
            }
        }
        // Wi-Fi name / signal / router address: every 5th round (they change rarely),
        // and every round while the ping fails (then it matters what changed).
        round = round.wrapping_add(1);
        if round % 5 == 1 || ms < 0 {
            *LAN.lock().unwrap() = lan::current();
        }
        // Router: the one we're told to use, else the Wi-Fi's gateway.
        let router = if cfg.router.is_empty() {
            LAN.lock().unwrap().as_ref().and_then(|l| l.gateway).map(|g| g.to_string())
        } else {
            Some(cfg.router.clone())
        };
        // A router that can't be pinged from here is only retried every 15th round,
        // unless the internet is down (then we want to know about the router).
        let skip_router = ROUTER_MS.load(Relaxed) == -3 && ms >= 0 && round % 15 != 1;
        let mut router_ms = match &router {
            _ if skip_router => -3,
            Some(r) => ping_once(icmp, r, 1000),
            None => -2,
        };
        // No reply from the router while the internet works means the router can't be pinged
        // from here (a VPN firewall blocking the local network, or a router that ignores pings).
        // Then its silence says nothing when the internet goes down either.
        if router_ms >= 0 {
            router_pingable = true;
        } else if router_ms == -1 && (ms >= 0 || !router_pingable) {
            router_pingable = false;
            router_ms = -3;
        }
        ROUTER_MS.store(router_ms, Relaxed);
        // Router down / back: only a router that answered before counts (-1 then means it
        // stopped; one that never answers is -3). Shown instead of "Internet is down".
        if router_ms == -1 {
            router_fails += 1;
            if router_fails >= ROUTER_DOWN_AFTER && !router_alerted && cfg.alert_router && !killswitch::blocking() {
                router_alerted = true;
                let r = router.clone().unwrap_or_default();
                alert("Router isn't answering".into(), format!("{r} stopped replying. Check the Wi-Fi or router."), BAD);
            }
        } else if router_ms >= 0 {
            router_fails = 0;
            if router_alerted {
                router_alerted = false;
                alert("Router is back".into(), format!("It answers again in {} ms.", router_ms.max(1)), GOOD);
            }
        }
        // Weak Wi-Fi: below WEAK_DBM for WEAK_FOR_S, until it's clearly fine again.
        let signal = LAN.lock().unwrap().as_ref().and_then(|l| l.signal);
        match signal {
            Some(dbm) if dbm < WEAK_DBM => {
                let since = *weak_since.get_or_insert_with(Instant::now);
                if since.elapsed().as_secs() >= WEAK_FOR_S && !weak_alerted && cfg.alert_weak {
                    weak_alerted = true;
                    alert("Weak Wi-Fi".into(), format!("Signal is {dbm} dBm. Moving closer to the router helps."), SLOW);
                }
            }
            Some(dbm) if dbm >= WEAK_OK_DBM => {
                weak_since = None;
                if weak_alerted {
                    weak_alerted = false;
                    alert("Wi-Fi is strong again".into(), format!("Signal is {dbm} dBm."), GOOD);
                }
            }
            Some(_) => {} // in between: keep the current state
            None => (weak_since, weak_alerted) = (None, false), // not on Wi-Fi
        }
        // Internet down / back.
        if ms < 0 {
            fails += 1;
            if fails >= OFFLINE_AFTER && !offline_noted && !speedtest::busy_within(5) {
                offline_noted = true;
                let why = match router_ms {
                    r if r >= 0 => "Router answered, so it was the internet provider or VPN".to_string(),
                    -1 => "Router didn't answer either: Wi-Fi or router".to_string(),
                    _ => format!("No reply from {}", cfg.host),
                };
                let ago = (fails - 1) as u64 * cfg.interval_s.max(1) as u64; // since the first failed ping
                outage::begin(outage::Kind::Offline, why, ago);
                check::explain(outage::Kind::Offline);
            }
            if fails >= OFFLINE_AFTER && !offline_alerted && !router_alerted && cfg.alert_offline && !speedtest::busy_within(5) && !killswitch::blocking() {
                let text = match router_ms {
                    r if r >= 0 => "Your router answers, so it's the internet provider or VPN.".to_string(),
                    -1 => "Your router isn't answering either. Check the Wi-Fi or router.".to_string(),
                    _ => format!("No reply from {} for {} pings in a row.", cfg.host, fails),
                };
                alert("Internet is down".into(), text, BAD);
                offline_alerted = true;
            }
        } else {
            fails = 0;
            if offline_noted {
                offline_noted = false;
                outage::end(outage::Kind::Offline, None);
            }
            if offline_alerted {
                offline_alerted = false;
                alert("Internet is back".into(), format!("{} ms to {}", ms, cfg.host), GOOD);
            }
        }
        // Slow for a while (once, until it has been fine for a while again).
        let slow_for = slow_window(cfg.interval_s);
        let pings = recent(slow_for).unwrap_or_default();
        if let Some(avg) = average(&pings) {
            if mostly_above(&pings, cfg.warn_ms as i32) && !slow_alerted && fails == 0 && !speedtest::busy_within(slow_for + 5) {
                slow_alerted = true;
                let detail = format!("Ping averaged {avg} ms (limit {} ms)", cfg.warn_ms);
                let new = outage::begin(outage::Kind::Slow, detail, slow_for);
                check::explain(outage::Kind::Slow);
                // (Unless it's the same slow spell going on, or a card just named the app behind it.)
                if new && cfg.alert_slow && !(cfg.alert_busy && busy::cause().is_some()) {
                    let text = format!("Ping averaged {avg} ms for {slow_for} seconds (limit {} ms).", cfg.warn_ms);
                    alert("Connection is slow".into(), text, SLOW);
                }
            } else if avg * 10 <= cfg.warn_ms as i32 * 9 && slow_alerted {
                // Clearly below the limit (10% under), so a ping hovering right at it doesn't flap.
                slow_alerted = false;
                outage::end(outage::Kind::Slow, None);
            }
        }
        let found = detect_vpn(&cfg.vpn_match);
        vpnlog::tick(found.is_some());
        {
            // A VPN that was up and is now gone counts as dropped until it is back
            // or the user clicks the bar (we can't tell a failure from switching it off).
            let mut current = VPN_NAME.lock().unwrap();
            match (&*current, &found) {
                (Some(old), None) => {
                    *VPN_LAST.lock().unwrap() = old.name.clone();
                    VPN_DROPPED.store(true, Relaxed);
                    outage::begin(outage::Kind::Vpn, old.name.clone(), 0);
                    if cfg.alert_vpn && !killswitch::active() {
                        let text = "The VPN dropped. Turned it off yourself? Click the bar.";
                        alert(format!("{} disconnected", old.name), text.into(), BAD);
                    }
                }
                (None, Some(new)) => {
                    outage::end(outage::Kind::Vpn, None);
                    if VPN_DROPPED.swap(false, Relaxed) && cfg.alert_vpn && !killswitch::active() {
                        alert(format!("{} reconnected", new.name), "The VPN is connected again.".into(), GOOD);
                    }
                }
                (_, Some(_)) => VPN_DROPPED.store(false, Relaxed),
                _ => {}
            }
            *current = found;
        }
        unsafe { PostMessageW(MAIN_HWND.load(Relaxed) as HWND, WM_APP_UPDATE, 0, 0) };

        // Sleep until the next round, or until new settings wake us (apply_config unparks).
        let next = Instant::now() + Duration::from_secs(cfg.interval_s as u64);
        while !KICK.swap(false, Relaxed) {
            let now = Instant::now();
            if now >= next {
                break;
            }
            std::thread::park_timeout(next - now);
        }
    }
}

// ---- Status helpers ----
struct Status {
    color: u32,
    short: String, // pill text, e.g. "23 ms"
    word: &'static str,
}

fn status() -> Status {
    let warn = CONFIG.lock().unwrap().warn_ms as i32;
    match PING_MS.load(Relaxed) {
        -2 => Status { color: WAITING, short: "...".into(), word: "Checking" },
        -1 => Status {
            color: BAD,
            short: "offline".into(),
            word: match ROUTER_MS.load(Relaxed) {
                r if r >= 0 => "No internet", // router fine, the problem is past it
                -1 => "No router",
                _ => "Offline",
            },
        },
        ms if ms >= 0 && DNS_DOWN.load(Relaxed) => {
            let short = if ms == 0 { "<1 ms".into() } else { format!("{ms} ms") };
            Status { color: BAD, short, word: "DNS down" }
        }
        0 => Status { color: GOOD, short: "<1 ms".into(), word: "Good" },
        ms if ms > warn => Status { color: SLOW, short: format!("{ms} ms"), word: "Slow" },
        ms => Status { color: GOOD, short: format!("{ms} ms"), word: "Good" },
    }
}

/// The same for one of the other servers.
fn more_status(i: usize) -> Status {
    let warn = CONFIG.lock().unwrap().warn_ms as i32;
    match MORE.lock().unwrap()[i].ms {
        -2 => Status { color: WAITING, short: "...".into(), word: "Checking" },
        ms if ms < 0 => Status { color: BAD, short: "no reply".into(), word: "No reply" },
        ms => {
            let short = if ms == 0 { "<1 ms".into() } else { format!("{ms} ms") };
            if ms > warn { Status { color: SLOW, short, word: "Slow" } } else { Status { color: GOOD, short, word: "Good" } }
        }
    }
}

fn tooltip() -> String {
    let host = CONFIG.lock().unwrap().host.clone();
    let ping = match PING_MS.load(Relaxed) {
        -2 => "checking...".to_string(),
        -1 => "no reply".to_string(),
        ms => format!("{ms} ms"),
    };
    let mut vpn = match VPN_NAME.lock().unwrap().as_ref() {
        Some(v) => v.name.clone(),
        None if VPN_DROPPED.load(Relaxed) => format!("{} dropped!", VPN_LAST.lock().unwrap()),
        None => "off".to_string(),
    };
    if let Some(loc) = VPN_LOC.lock().unwrap().as_ref() {
        vpn = format!("{vpn} ({})", loc.place);
    }
    let router = match ROUTER_MS.load(Relaxed) {
        -2 => "-".to_string(),
        -3 => "can't be pinged (VPN firewall?)".to_string(),
        -1 => "no reply".to_string(),
        ms => format!("{ms} ms"),
    };
    let dns = if DNS_DOWN.load(Relaxed) { "\nDNS: not working" } else { "" };
    format!("Ping {host}: {ping}\nRouter: {router}{dns}\nVPN: {vpn}")
}

// ---- GDI+ drawing ----
struct Res {
    pill: *mut GpFont,
    big: *mut GpFont,
    small: *mut GpFont,
    small_bold: *mut GpFont,
    pill_small: *mut GpFont,
    alert_title: *mut GpFont,
    alert_body: *mut GpFont,
    fmt: [*mut GpStringFormat; 4], // near, centre, far (vertically centred, one line); 3 = wrapped, from the top
}
unsafe impl Send for Res {}
unsafe impl Sync for Res {}
static RES: OnceLock<Res> = OnceLock::new();

unsafe fn init_gdiplus() {
    let mut token = 0usize;
    let mut input: GdiplusStartupInput = zeroed();
    input.GdiplusVersion = 1;
    GdiplusStartup(&mut token, &input, null_mut());

    let family = |name: &str| {
        let mut f = null_mut();
        if GdipCreateFontFamilyFromName(wide(name).as_ptr(), null_mut(), &mut f) != 0 {
            GdipCreateFontFamilyFromName(wide("Segoe UI").as_ptr(), null_mut(), &mut f);
        }
        f
    };
    let regular = family("Segoe UI");
    let semibold = family("Segoe UI Semibold");
    let font = |fam: *mut GpFontFamily, px: f32| {
        let mut f = null_mut();
        GdipCreateFont(fam, px * scale(), 0, 2 /* pixels */, &mut f);
        f
    };
    let fmt = |align: i32| {
        let mut f = null_mut();
        GdipCreateStringFormat(0x1000 /* no wrap */, 0, &mut f);
        GdipSetStringFormatAlign(f, align);
        GdipSetStringFormatLineAlign(f, 1);
        GdipSetStringFormatTrimming(f, 3 /* ellipsis */);
        f
    };
    let _ = RES.set(Res {
        pill: font(semibold, 12.5),
        big: font(semibold, 19.0),
        small: font(semibold, 11.0), // one step bolder than regular
        small_bold: font(semibold, 11.0),
        pill_small: font(semibold, 11.5),
        alert_title: font(semibold, 14.0),
        alert_body: font(regular, 12.0),
        fmt: [fmt(0), fmt(1), fmt(2), {
            let mut f = null_mut();
            GdipCreateStringFormat(0, 0, &mut f);
            GdipSetStringFormatTrimming(f, 4 /* word ellipsis */);
            f
        }],
    });
}

struct Gfx(*mut GpGraphics);

impl Gfx {
    unsafe fn brush(color: u32) -> *mut GpBrush {
        let mut b = null_mut();
        GdipCreateSolidFill(color, &mut b);
        b as *mut GpBrush
    }

    unsafe fn round_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> *mut GpPath {
        let d = (r * 2.0).min(w).min(h);
        let mut p = null_mut();
        GdipCreatePath(0, &mut p);
        GdipAddPathArc(p, x, y, d, d, 180.0, 90.0);
        GdipAddPathArc(p, x + w - d, y, d, d, 270.0, 90.0);
        GdipAddPathArc(p, x + w - d, y + h - d, d, d, 0.0, 90.0);
        GdipAddPathArc(p, x, y + h - d, d, d, 90.0, 90.0);
        GdipClosePathFigure(p);
        p
    }

    unsafe fn fill_round(&self, x: f32, y: f32, w: f32, h: f32, r: f32, color: u32) {
        let (p, b) = (Self::round_path(x, y, w, h, r), Self::brush(color));
        GdipFillPath(self.0, b, p);
        GdipDeleteBrush(b);
        GdipDeletePath(p);
    }

    unsafe fn stroke_round(&self, x: f32, y: f32, w: f32, h: f32, r: f32, color: u32) {
        let p = Self::round_path(x, y, w, h, r);
        let mut pen = null_mut();
        GdipCreatePen1(color, scale(), 2, &mut pen);
        GdipDrawPath(self.0, pen, p);
        GdipDeletePen(pen);
        GdipDeletePath(p);
    }

    /// A status dot with a soft glow around it.
    unsafe fn dot(&self, cx: f32, cy: f32, r: f32, color: u32, alpha: f32) {
        for (grow, a) in [(r * 1.9, 0.18), (r * 1.4, 0.30), (r, 1.0)] {
            let b = Self::brush(argb(color, a * alpha));
            GdipFillEllipse(self.0, b, cx - grow, cy - grow, grow * 2.0, grow * 2.0);
            GdipDeleteBrush(b);
        }
    }

    unsafe fn text(&self, t: &str, font: *mut GpFont, x: f32, y: f32, w: f32, h: f32, color: u32, align: usize) {
        let res = RES.get().unwrap();
        let t: Vec<u16> = t.encode_utf16().collect();
        let rect = RectF { X: x, Y: y, Width: w, Height: h };
        let b = Self::brush(color);
        GdipDrawString(self.0, t.as_ptr(), t.len() as i32, font, &rect, res.fmt[align], b);
        GdipDeleteBrush(b);
    }

    unsafe fn text_width(&self, t: &str, font: *mut GpFont) -> f32 {
        let res = RES.get().unwrap();
        let t: Vec<u16> = t.encode_utf16().collect();
        let layout = RectF { X: 0.0, Y: 0.0, Width: 1000.0, Height: 100.0 };
        let mut out: RectF = zeroed();
        GdipMeasureString(self.0, t.as_ptr(), t.len() as i32, font, &layout, res.fmt[0], &mut out, null_mut(), null_mut());
        out.Width
    }

    unsafe fn fill_poly(&self, pts: &[(f32, f32)], color: u32) {
        let b = Self::brush(color);
        let p: Vec<PointF> = pts.iter().map(|&(x, y)| PointF { X: x, Y: y }).collect();
        GdipFillPolygon(self.0, b, p.as_ptr(), p.len() as i32, 0);
        GdipDeleteBrush(b);
    }

    /// An arc with round ends. Angles in degrees, clockwise from 3 o'clock.
    unsafe fn arc(&self, cx: f32, cy: f32, r: f32, start: f32, sweep: f32, color: u32, width: f32) {
        if sweep.abs() < 0.5 {
            return;
        }
        let mut pen = null_mut();
        GdipCreatePen1(color, width, 2, &mut pen);
        GdipSetPenStartCap(pen, 2 /* round */);
        GdipSetPenEndCap(pen, 2);
        GdipDrawArc(self.0, pen, cx - r, cy - r, r * 2.0, r * 2.0, start, sweep);
        GdipDeletePen(pen);
    }

    /// Connected strokes with round ends and corners (for drawn icons).
    unsafe fn stroke(&self, pts: &[(f32, f32)], color: u32, width: f32) {
        let mut pen = null_mut();
        GdipCreatePen1(color, width, 2, &mut pen);
        GdipSetPenStartCap(pen, 2 /* round */);
        GdipSetPenEndCap(pen, 2);
        GdipSetPenLineJoin(pen, 2 /* round */);
        let p: Vec<PointF> = pts.iter().map(|&(x, y)| PointF { X: x, Y: y }).collect();
        GdipDrawLines(self.0, pen, p.as_ptr(), p.len() as i32);
        GdipDeletePen(pen);
    }

    unsafe fn line(&self, x1: f32, y1: f32, x2: f32, y2: f32, color: u32, width: f32) {
        let mut pen = null_mut();
        GdipCreatePen1(color, width, 2, &mut pen);
        GdipDrawLine(self.0, pen, x1, y1, x2, y2);
        GdipDeletePen(pen);
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

unsafe fn draw(g: &Gfx, w: f32, h: f32, e: f32) {
    let k = scale();
    let radius = lerp(PILL_H / 2.0, ISLAND_RADIUS, e) * k;
    g.fill_round(0.5, 0.5, w - 1.0, h - 1.0, radius, argb(GLASS, glass_alpha()));
    if PINNED.load(Relaxed) && e > 0.0 {
        // Pinned open: the edge glows in the accent colour.
        g.stroke_round(0.75, 0.75, w - 1.5, h - 1.5, radius, argb(accent(), 0.55 * e));
    } else {
        g.stroke_round(0.5, 0.5, w - 1.0, h - 1.0, radius, argb(EDGE, EDGE_ALPHA));
    }

    let st = status();
    let m = f32::from_bits(MODE.load(Relaxed));
    TIPS.lock().unwrap().clear();
    if e < 0.5 {
        draw_pill(g, w, h, &st, 1.0 - e * 2.0);
    } else if m >= 0.5 {
        draw_alert(g, w, (e * 2.0 - 1.0) * (m * 2.0 - 1.0));
    } else if speedtest::screen() {
        draw_speed(g, w, (e * 2.0 - 1.0) * (1.0 - m * 2.0));
    } else {
        draw_island(g, w, &st, (e * 2.0 - 1.0) * (1.0 - m * 2.0));
    }
    if e >= 0.99 && m == 0.0 {
        draw_tip(g, w, h);
    }
}

/// The tooltip: a small dark box under the area (above it near the bottom edge).
unsafe fn draw_tip(g: &Gfx, w: f32, h: f32) {
    let Some(r) = *TIP_SHOWN.lock().unwrap() else { return };
    let Some(text) = TIPS.lock().unwrap().iter().find(|t| t.0 == r).map(|t| t.1.clone()) else { return };
    let k = scale();
    let res = RES.get().unwrap();
    let (px, bh) = (7.0 * k, 19.0 * k);
    let bw = (g.text_width(&text, res.small) + px * 2.0).min(w - 12.0 * k);
    let mut y = r[1] + r[3] + 4.0 * k;
    if y + bh > h - 4.0 * k {
        y = r[1] - 4.0 * k - bh;
    }
    let x = (r[0] + r[2] / 2.0 - bw / 2.0).clamp(6.0 * k, w - 6.0 * k - bw);
    g.fill_round(x, y, bw, bh, 5.0 * k, argb(0x2A2A31, 0.98));
    g.stroke_round(x, y, bw, bh, 5.0 * k, argb(0xFFFFFF, 0.14));
    g.text(&text, res.small, x + px, y, bw - px * 2.0, bh, argb(TEXT, 1.0), 0);
}

/// Pointer moved (or left): a new area starts the delay; leaving one hides its tip.
unsafe fn tip_track(hwnd: HWND) {
    if !CONFIG.lock().unwrap().tooltips {
        tip_hide(hwnd);
        return;
    }
    let p = *MOUSE.lock().unwrap();
    let under = TIPS.lock().unwrap().iter().find(|t| inside(t.0, p)).map(|t| t.0);
    let shown = *TIP_SHOWN.lock().unwrap();
    if under.is_some() && under == shown {
        return; // still on the one showing
    }
    let waiting = *TIP_WAIT.lock().unwrap();
    if shown.is_some() {
        *TIP_SHOWN.lock().unwrap() = None;
        render(hwnd);
    }
    if under != waiting || shown.is_some() {
        *TIP_WAIT.lock().unwrap() = under;
        match under {
            Some(_) => SetTimer(hwnd, TIMER_TIP, windows_sys::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime(), None), // Windows' own tooltip delay
            None => KillTimer(hwnd, TIMER_TIP) as usize,
        };
    }
}

/// A click: tips go away, as everywhere in Windows.
unsafe fn tip_hide(hwnd: HWND) {
    KillTimer(hwnd, TIMER_TIP);
    *TIP_WAIT.lock().unwrap() = None;
    if TIP_SHOWN.lock().unwrap().take().is_some() {
        render(hwnd);
    }
}

/// A speed gauge: a 240° arc filled up to the value (log scale, 0 to 1000 Mbps),
/// the number in the middle, and a label and the ping under load below it.
unsafe fn draw_gauge(g: &Gfx, cx: f32, cy: f32, r: f32, bps: Option<f64>, color: u32, label: &str, sub: &str, a: f32) {
    let k = scale();
    let res = RES.get().unwrap();
    let (start, sweep) = (150.0, 240.0);
    g.arc(cx, cy, r, start, sweep, argb(0xFFFFFF, 0.08 * a), 5.0 * k);
    if let Some(v) = bps {
        let frac = ((1.0 + v / 1e6).log10() / 1001f64.log10()).clamp(0.0, 1.0) as f32;
        g.arc(cx, cy, r, start, sweep * frac, argb(color, a), 5.0 * k);
    }
    let num = bps.map_or("\u{2013}".to_string(), speedtest::mbps);
    let ink = if bps.is_some() { TEXT } else { MUTED };
    g.text(&num, res.big, cx - r, cy - 18.0 * k, r * 2.0, 22.0 * k, argb(ink, a), 1);
    g.text("Mbps", res.small, cx - r, cy + 1.0 * k, r * 2.0, 12.0 * k, argb(MUTED, a), 1);
    let lw = r * 2.0 + 30.0 * k;
    let label_ink = if bps.is_some() { color } else { MUTED };
    g.text(label, res.small_bold, cx - lw / 2.0, cy + r * 0.5 + 6.0 * k, lw, 14.0 * k, argb(label_ink, a), 1);
    let sw = r * 2.0 + 66.0 * k; // wider than the label: "loaded ping 3712 ms" must fit (half the island each)
    g.text(sub, res.small, cx - sw / 2.0, cy + r * 0.5 + 20.0 * k, sw, 13.0 * k, argb(MUTED, a), 1);
}

/// The island's speed test screen: before (Start), during (Stop) and after (Cancel).
unsafe fn draw_speed(g: &Gfx, w: f32, a: f32) {
    use speedtest::Phase;
    let Some(l) = speedtest::LIVE.lock().unwrap().clone() else { return };
    let k = scale();
    let res = RES.get().unwrap();
    let pad = 14.0 * k;
    let inner = w - pad * 2.0;

    // Header: title (and the VPN it goes through) on the left, test server on the right.
    let (hy, hh) = (11.0 * k, 17.0 * k);
    let title_w = g.text_width("Speed test", res.small_bold) + 4.0 * k;
    g.text("Speed test", res.small_bold, pad, hy, title_w, hh, argb(TEXT, a), 0);
    let server = match (l.phase, l.server.is_empty()) {
        (_, false) => format!("{}  \u{00B7}  {}  \u{00B7}  {}", l.server, speedtest::mode_name(l.single), speedtest::length_name(l.quick)),
        (Phase::Ready, true) => "Cloudflare".to_string(),
        (Phase::Ping, true) => "finding server\u{2026}".to_string(),
        _ => format!("server ?  \u{00B7}  {}", speedtest::mode_name(l.single)),
    };
    let server_w = (g.text_width(&server, res.small) + 4.0 * k).min(inner / 2.0);
    g.text(&server, res.small, w - pad - server_w, hy, server_w, hh, argb(MUTED, a), 2);
    if !l.vpn.is_empty() {
        let x = pad + title_w + 4.0 * k;
        let via = format!("via {}", l.vpn);
        g.text(&via, res.small, x, hy, (w - pad - server_w - 8.0 * k - x).max(0.0), hh, argb(VPN_ON, a), 0);
    }

    // Two gauges: download and upload, each with its ping under load below.
    let (r, cy) = (30.0 * k, 78.0 * k);
    let ping = |ms: Option<f64>, active: bool| match ms {
        Some(ms) => format!("loaded ping {ms:.0} ms"),
        None if active => "loaded ping \u{2026}".to_string(),
        None => String::new(),
    };
    let down = if l.phase == Phase::Download { Some(l.now_bps) } else { l.down };
    let up = if l.phase == Phase::Upload { Some(l.now_bps) } else { l.up };
    let down_sub = ping(l.load_down_ms, l.phase == Phase::Download);
    let up_sub = ping(l.load_up_ms, l.phase == Phase::Upload);
    draw_gauge(g, pad + inner * 0.25 + 4.0 * k, cy, r, down, VPN_INFO_BLUE, "\u{2193}  Download", &down_sub, a);
    draw_gauge(g, pad + inner * 0.75 - 4.0 * k, cy, r, up, UPLOAD_PURPLE, "\u{2191}  Upload", &up_sub, a);

    // Idle ping, jitter and packet loss: labels grey, values white, centred.
    let dash = || "\u{2013}".to_string();
    let loss = l.loss();
    let loss_color = match loss {
        Some(p) if p >= 5.0 => BAD,
        Some(p) if p > 0.0 => SLOW,
        _ => TEXT,
    };
    let items = [
        ("ping", l.idle_ms.map_or_else(dash, |v| format!("{v:.0} ms")), TEXT),
        ("jitter", l.jitter_ms.map_or_else(dash, |v| format!("{v:.0} ms")), TEXT),
        ("loss", loss.map_or_else(dash, speedtest::loss_text), loss_color),
    ];
    let (gap, sep_gap) = (4.0 * k, 9.0 * k);
    let sep_w = g.text_width("\u{00B7}", res.small);
    let sizes: Vec<(f32, f32)> = items.iter().map(|(lb, v, _)| (g.text_width(lb, res.small), g.text_width(v, res.small))).collect();
    let total: f32 = sizes.iter().map(|(lw, vw)| lw + gap + vw).sum::<f32>() + 2.0 * (sep_w + 2.0 * sep_gap);
    let (sy, sh) = (142.0 * k, 14.0 * k);
    if l.phase == Phase::Ready {
        // Like speedtest.net: Multi (several connections, the line's full speed) or
        // Single (one connection, like one download); and Quick or Full length.
        let names = [speedtest::mode_name(false), speedtest::mode_name(true), speedtest::length_name(true), speedtest::length_name(false)];
        let on_now = [!l.single, l.single, l.quick, !l.quick];
        let seg_w: Vec<f32> = names.iter().map(|n| g.text_width(n, res.small_bold) + 18.0 * k).collect();
        let (seg_h, seg_y, between) = (18.0 * k, sy - 2.0 * k, 12.0 * k);
        let total: f32 = seg_w.iter().sum::<f32>() + between;
        let mut x = (w - total) / 2.0;
        let mut rects = [[0.0f32; 4]; 4];
        for pair in 0..2 {
            let (a_i, b_i) = (pair * 2, pair * 2 + 1);
            g.fill_round(x, seg_y, seg_w[a_i] + seg_w[b_i], seg_h, seg_h / 2.0, argb(0xFFFFFF, 0.08 * a));
            for n in [a_i, b_i] {
                let r = [x, seg_y, seg_w[n], seg_h];
                if on_now[n] {
                    g.fill_round(r[0], r[1], r[2], r[3], seg_h / 2.0, argb(accent(), 0.35 * a));
                } else if mouse_over(r) {
                    g.fill_round(r[0], r[1], r[2], r[3], seg_h / 2.0, argb(0xFFFFFF, 0.08 * a));
                }
                g.text(names[n], res.small_bold, r[0], r[1], r[2], r[3], argb(if on_now[n] { TEXT } else { MUTED }, a), 1);
                rects[n] = r;
                x += seg_w[n];
            }
            x += between;
        }
        *SPEED_MODES.lock().unwrap() = rects;
        tip(rects[0], "Several connections at once, like most speed tests");
        tip(rects[1], "One connection, like a single download");
        tip(rects[2], format!("{:.0} s each for download and upload", speedtest::phase_s(true)));
        tip(rects[3], format!("{:.0} s each: steadier numbers", speedtest::phase_s(false)));
    } else {        *SPEED_MODES.lock().unwrap() = [[0.0; 4]; 4];
    }
    let mut x = (w - total) / 2.0;
    for (n, ((lb, v, color), (lw, vw))) in items.iter().zip(&sizes).enumerate() {
        if l.phase == Phase::Ready {
            break; // the mode switch is there instead
        }
        if n > 0 {
            x += sep_gap;
            g.text("\u{00B7}", res.small, x, sy, sep_w + 2.0 * k, sh, argb(MUTED, a), 0);
            x += sep_w + sep_gap;
        }
        g.text(lb, res.small, x, sy, lw + 2.0 * k, sh, argb(MUTED, a), 0);
        x += lw + gap;
        g.text(v, res.small, x, sy, vw + 2.0 * k, sh, argb(*color, a), 0);
        x += vw;
    }
    // Footer: what's happening on the left, the buttons on the right.
    let foot_y = FOOT_Y * k;
    let bh = 18.0 * k;
    let button = |label: &str, right: f32, primary: bool| -> [f32; 4] {
        let bw = g.text_width(label, res.small_bold) + 20.0 * k;
        let b = [right - bw, foot_y - 2.0 * k, bw, bh];
        let (fill, alpha) = match (primary, mouse_over(b)) {
            (true, hot) => (accent(), if hot { 0.45 } else { 0.30 }),
            (false, hot) => (0xFFFFFF, if hot { 0.20 } else { 0.10 }),
        };
        g.fill_round(b[0], b[1], bw, bh, bh / 2.0, argb(fill, alpha * a));
        g.text(label, res.small_bold, b[0], b[1], bw, bh, argb(TEXT, a), 1);
        b
    };
    let (main_label, primary) = match l.phase {
        Phase::Ready => ("Start", true),
        _ if speedtest::running() => ("Stop", false),
        _ => ("Cancel", false),
    };
    let b = button(main_label, w - pad, primary);
    *SPEED_BUTTON.lock().unwrap() = b;
    let mut left_edge = b[0];
    let close = if l.phase == Phase::Ready { button("Cancel", b[0] - 6.0 * k, false) } else { [0.0; 4] };
    if close[2] > 0.0 {
        left_edge = close[0];
    }
    *SPEED_CLOSE.lock().unwrap() = close;
    let secs_left = (speedtest::phase_s(l.quick) - l.phase_start.elapsed().as_secs_f64()).max(0.0).ceil();
    let (status, color) = match l.phase {
        Phase::Ready => (format!("Takes about {:.0} s", 2.0 * speedtest::phase_s(l.quick) + 4.0), MUTED), // ping, then both parts
        Phase::Ping => ("Measuring ping\u{2026}".to_string(), MUTED),
        Phase::Download => (format!("Testing download \u{00B7} {secs_left} s"), MUTED),
        Phase::Upload => (format!("Testing upload \u{00B7} {secs_left} s"), MUTED),
        Phase::Done => ("Done \u{00B7} saved".to_string(), GOOD),
        Phase::Stopped => ("Stopped \u{00B7} not saved".to_string(), MUTED),
        Phase::Failed => (l.error.clone(), BAD),
    };
    g.text(&status, res.small, pad, foot_y, (left_edge - 8.0 * k - pad).max(0.0), 14.0 * k, argb(color, a), 0);
}
/// The graph area's apps view: the apps with the most internet connections open.
unsafe fn draw_apps(g: &Gfx, x: f32, y: f32, w: f32, a: f32) {
    let k = scale();
    let res = RES.get().unwrap();
    let row_h = 16.0 * k;
    let top = apps::TOP.lock().unwrap().clone();
    let list = match top {
        None => {
            g.text("Looking for apps online\u{2026}", res.small, x, y, w, row_h, argb(MUTED, 0.75 * a), 0);
            return;
        }
        Some(l) if l.is_empty() => {
            let text = if apps::exact() { "No app has used the internet yet" } else { "No app is online right now" };
            g.text(text, res.small, x, y, w, row_h, argb(MUTED, 0.75 * a), 0);
            return;
        }
        Some(l) => l,
    };
    // Bars: each app's share of the traffic right now (exact mode; its total when
    // nothing is moving), or of the open connections.
    let exact = apps::exact();
    let busy = list.iter().any(|a| a.down_bps + a.up_bps > 0);
    let amount = |a: &apps::App| -> f32 {
        match (exact, busy) {
            (true, true) => (a.down_bps + a.up_bps) as f32,
            (true, false) => (a.total_down + a.total_up) as f32,
            _ => a.conns as f32,
        }
    };
    let most = list.iter().map(amount).fold(1.0f32, f32::max);
    // Three at a time; the mouse wheel scrolls (kept in range as the list changes).
    let max_first = list.len().saturating_sub(APPS_ROWS);
    let first = (APPS_SCROLL.load(Relaxed) as usize).min(max_first);
    APPS_SCROLL.store(first as u32, Relaxed);
    let gap = 4.0 * k;
    if list.len() > APPS_ROWS {
        // Scroll bar just right of the rows: where the three shown sit in the whole list.
        let track_h = APPS_ROWS as f32 * (row_h + gap) - gap;
        let (tx, tw) = (x + w + 5.0 * k, 2.0 * k);
        let thumb_h = (track_h * APPS_ROWS as f32 / list.len() as f32).max(6.0 * k);
        let thumb_y = y + (track_h - thumb_h) * first as f32 / max_first as f32;
        g.fill_round(tx, y, tw, track_h, tw / 2.0, argb(0xFFFFFF, 0.08 * a));
        g.fill_round(tx, thumb_y, tw, thumb_h, tw / 2.0, argb(0xFFFFFF, 0.35 * a));
    }
    for (i, app) in list.iter().skip(first).take(APPS_ROWS).enumerate() {
        let ry = y + i as f32 * (row_h + gap);
        let bar = (w * amount(app) / most).max(row_h);
        g.fill_round(x, ry + 0.5 * k, bar, row_h - 1.0 * k, 4.0 * k, argb(VPN_INFO_BLUE, 0.16 * a));
        let rate = if exact { apps::usage_text(app) } else { apps::conns_text(app.conns) };
        let rate_w = (g.text_width(&rate, res.small) + 4.0 * k).min(w * 0.64); // the name always keeps some room
        g.text(&app.name, res.small, x + 5.0 * k, ry, w - rate_w - 14.0 * k, row_h, argb(TEXT, a), 0);
        g.text(&rate, res.small, x + w - rate_w - 4.0 * k, ry, rate_w, row_h, argb(MUTED, a), 2);
    }
}

/// A small padlock, 7 x 10 logical px, its left edge at x and centred on cy.
/// Open: the shackle is lifted and its right side comes free of the body.
unsafe fn draw_lock(g: &Gfx, x: f32, cy: f32, open: bool, color: u32) {
    let k = scale();
    let (w, body_h) = (7.0 * k, 5.0 * k);
    let body_y = cy - 0.5 * k; // body: lower part
    g.fill_round(x, body_y, w, body_h, 1.2 * k, color);
    // Shackle: an arch over the body.
    let (cx, r, lw) = (x + w / 2.0, 2.2 * k, 1.3 * k);
    let lift = if open { 1.8 * k } else { 0.0 };
    let top = body_y - 2.0 * k - lift; // where the arch's legs start
    g.arc(cx, top, r, 180.0, 180.0, color, lw);
    g.line(cx - r, top, cx - r, body_y + 0.5 * k, color, lw); // left leg into the body
    if !open {
        g.line(cx + r, top, cx + r, body_y + 0.5 * k, color, lw);
    } else {
        g.line(cx + r, top, cx + r, top + 1.0 * k, color, lw); // right leg stops short: unlocked
    }
}

/// A small shield, 9 x 11 logical px, its left edge at x and centred on cy: the kill
/// switch. Arched top, straight sides that curve in to a point. `mark`: a check mark
/// cut out of a filled shield (in force), a bar (blocking), or none (an outline).
#[derive(Clone, Copy, PartialEq)]
enum ShieldMark { Check, Bar, Outline }
unsafe fn draw_shield(g: &Gfx, x: f32, cy: f32, mark: ShieldMark, color: u32) {
    let k = scale();
    let (w, h) = (9.0 * k, 11.0 * k);
    let (top, mid) = (cy - h / 2.0, x + w / 2.0);
    // Quadratic curve from a to b bent towards c, as points (a left out).
    let quad = |a: (f32, f32), c: (f32, f32), b: (f32, f32), out: &mut Vec<(f32, f32)>| {
        for i in 1..=8 {
            let t = i as f32 / 8.0;
            let u = 1.0 - t;
            out.push((u * u * a.0 + 2.0 * u * t * c.0 + t * t * b.0, u * u * a.1 + 2.0 * u * t * c.1 + t * t * b.1));
        }
    };
    let shoulder = top + 0.18 * h; // where the top meets the sides
    let waist = top + 0.52 * h; // where the sides start curving in
    let mut pts = vec![(x, shoulder)];
    quad((x, shoulder), (mid - 0.18 * w, shoulder), (mid, top), &mut pts); // top, left half
    quad((mid, top), (mid + 0.18 * w, shoulder), (x + w, shoulder), &mut pts); // top, right half
    pts.push((x + w, waist));
    quad((x + w, waist), (x + w, top + 0.84 * h), (mid, top + h), &mut pts); // right side to the point
    quad((mid, top + h), (x, top + 0.84 * h), (x, waist), &mut pts); // back up the left side
    pts.push((x, shoulder));
    if mark == ShieldMark::Outline {
        g.stroke(&pts, color, 1.15 * k);
        return;
    }
    g.fill_poly(&pts, color);
    let ink = argb(0x101014, 0.85); // dark, cut out of the shield
    match mark {
        ShieldMark::Check => {
            let c = [(mid - 2.2 * k, cy + 0.1 * k), (mid - 0.6 * k, cy + 1.7 * k), (mid + 2.3 * k, cy - 1.6 * k)];
            g.stroke(&c, ink, 1.3 * k);
        }
        _ => g.stroke(&[(mid - 2.0 * k, cy + 0.2 * k), (mid + 2.0 * k, cy + 0.2 * k)], ink, 1.4 * k),
    }
}
/// Kill switch look: (mark, colour) for the shield.
fn kill_look() -> (ShieldMark, u32) {
    match killswitch::state() {
        killswitch::State::Active | killswitch::State::Kept if killswitch::blocking() => (ShieldMark::Bar, BAD),
        killswitch::State::Active | killswitch::State::Kept => (ShieldMark::Check, VPN_ON),
        killswitch::State::Paused => (ShieldMark::Outline, SLOW),
        _ => (ShieldMark::Outline, MUTED),
    }
}

/// The small gauge icon in the island's footer that starts a speed test.
unsafe fn draw_gauge_icon(g: &Gfx, cx: f32, cy: f32, color: u32) {
    let k = scale();
    let r = 6.0 * k;
    g.arc(cx, cy, r, 180.0, 180.0, color, 1.5 * k);
    let (s, c) = (-50f32).to_radians().sin_cos();
    g.stroke(&[(cx, cy), (cx + c * r * 0.8, cy + s * r * 0.8)], color, 1.5 * k);
    g.fill_round(cx - 1.4 * k, cy - 1.4 * k, 2.8 * k, 2.8 * k, 1.4 * k, color);
}

/// The alert card: coloured badge, title, and up to two lines of text.
unsafe fn draw_alert(g: &Gfx, w: f32, a: f32) {
    let Some(al) = SHOWN_ALERT.lock().unwrap().clone() else { return };
    let k = scale();
    let res = RES.get().unwrap();
    let pad = 14.0 * k;
    let (cx, cy, r) = (pad + 17.0 * k, ALERT_H * k / 2.0, 17.0 * k);
    g.fill_round(cx - r, cy - r, r * 2.0, r * 2.0, r, argb(al.color, 0.22 * a));
    let ink = argb(al.color, a);
    if al.step > 0 {
        g.dot(cx, cy, 6.5 * k, al.color, a); // the app's own green dot
    } else if al.color == GOOD {
        // Drawn check mark: short stroke down, long stroke up.
        let pts = [(cx - 6.5 * k, cy + 0.5 * k), (cx - 2.0 * k, cy + 5.0 * k), (cx + 7.0 * k, cy - 5.0 * k)];
        g.stroke(&pts, ink, 2.6 * k);
    } else {
        // Drawn "!": a bar and a dot.
        g.stroke(&[(cx, cy - 7.5 * k), (cx, cy + 2.0 * k)], ink, 2.8 * k);
        let d = 1.7 * k;
        g.fill_round(cx - d, cy + 6.5 * k - d, d * 2.0, d * 2.0, d, ink);
    }
    let tx = cx + r + 12.0 * k;
    let tw = w - tx - pad;
    // A button at the bottom right, beside the text (the title keeps the full width).
    let mut b = [0.0; 4];
    let mut body_w = tw;
    if let Some(label) = al.button {
        let bh = 24.0 * k;
        let bw = g.text_width(label, res.small_bold) + 22.0 * k;
        b = [w - pad - bw, 38.0 * k, bw, bh];
        let alpha = if mouse_over(b) { 0.30 } else { 0.18 };
        g.fill_round(b[0], b[1], bw, bh, bh / 2.0, argb(0xFFFFFF, alpha * a));
        g.text(label, res.small_bold, b[0], b[1], bw, bh, argb(TEXT, a), 1);
        body_w = b[0] - tx - 10.0 * k;
    }
    // A welcome card: two buttons in a row below the text.
    let mut second = [0.0; 4];
    if al.step > 0 {
        let mut right = w - pad;
        for (i, label) in welcome::buttons(al.step).into_iter().enumerate() {
            let bw = g.text_width(label, res.small_bold) + 26.0 * k;
            let r = [right - bw, 76.0 * k, bw, 24.0 * k];
            let over = mouse_over(r);
            let (fill, ink) = if i == 0 {
                (argb(accent(), if over { a } else { 0.85 * a }), argb(0x101014, a))
            } else {
                (argb(0xFFFFFF, if over { 0.30 } else { 0.18 } * a), argb(TEXT, a))
            };
            g.fill_round(r[0], r[1], bw, r[3], r[3] / 2.0, fill);
            g.text(label, res.small_bold, r[0], r[1], bw, r[3], ink, 1);
            if i == 0 { b = r } else { second = r }
            right = r[0] - 8.0 * k;
        }
        g.text(&welcome::progress(al.step), res.small, tx, 76.0 * k, 60.0 * k, 24.0 * k, argb(MUTED, a), 0);
    }
    *ALERT_SECOND.lock().unwrap() = second;
    *ALERT_BUTTON.lock().unwrap() = b;
    g.text(&al.title, res.alert_title, tx, 10.0 * k, tw, 22.0 * k, argb(TEXT, a), 0);
    g.text(&al.text, res.alert_body, tx, 33.0 * k, body_w, 34.0 * k, argb(0xB4B4C0, a), 3);
}

fn alert_on() -> bool {
    SHOWN_ALERT.lock().unwrap().is_some()
}

unsafe fn draw_pill(g: &Gfx, w: f32, h: f32, st: &Status, a: f32) {
    let k = scale();
    let res = RES.get().unwrap();
    let pad = 12.0 * k;
    g.dot(pad + 3.5 * k, h / 2.0, 3.5 * k, st.color, a);
    let ping_x = pad + 11.0 * k;
    g.text(&st.short, res.pill, ping_x, 0.0, w - pad * 2.0, h, argb(TEXT, a), 0);
    if CONFIG.lock().unwrap().bar_traffic {
        // Fixed slots so the bar doesn't jiggle as the numbers change.
        let up_x = ping_x + PILL_PING_W * k;
        let down_x = up_x + PILL_SPEED_W * k;
        let up = format!("\u{2191} {}", speed(UP_BPS.load(Relaxed)));
        let down = format!("\u{2193} {}", speed(DOWN_BPS.load(Relaxed)));
        g.text(&up, res.pill_small, up_x, 0.0, PILL_SPEED_W * k, h, argb(MUTED, a), 0);
        g.text(&down, res.pill_small, down_x, 0.0, PILL_SPEED_W * k, h, argb(MUTED, a), 0);
    }
    // "VPN" at the right end, with a padlock before it: closed when on, open when off / dropped.
    let vpn_color = vpn_color();
    let vpn_w = g.text_width("VPN", res.pill_small);
    g.text("VPN", res.pill_small, 0.0, 0.0, w - pad, h, argb(vpn_color, a), 2);
    let lock_x = w - pad - vpn_w - 3.0 * k - 7.0 * k;
    draw_lock(g, lock_x, h / 2.0, vpn_state() != VpnState::On, argb(vpn_color, a));
    // The kill switch's shield before it: green with a check while it holds, red while
    // it blocks, amber outline while paused, grey outline when off.
    let (mark, color) = kill_look();
    draw_shield(g, lock_x - 6.0 * k - 9.0 * k, h / 2.0, mark, argb(color, a));
}

unsafe fn draw_island(g: &Gfx, w: f32, st: &Status, a: f32) {
    let k = scale();
    let res = RES.get().unwrap();
    let pad = 14.0 * k;
    let inner = w - pad * 2.0;
    let cfg = CONFIG.lock().unwrap().clone();
    let vpn = VPN_NAME.lock().unwrap().clone();
    // The ping, its graph and average are for the server picked by clicking the ping.
    // (The 24-hour graph is always the main server's.)
    let server = shown_server(&cfg);
    let other = server.map(more_status);
    let st = other.as_ref().unwrap_or(st);
    let host = server.map_or(cfg.host.clone(), |i| cfg.more_hosts[i].clone());
    let pings = history_of(server);
    let several = servers(&cfg).len() > 1;

    // Header: what we ping, and a VPN chip on the right.
    let state = vpn_state();
    let chip_text = match state {
        VpnState::On => "VPN on",
        VpnState::Off => "VPN off",
        VpnState::Dropped => "VPN dropped",
    };
    let lock_w = 7.0 * k; // padlock drawn before the text
    let chip_w = g.text_width(chip_text, res.small_bold) + 12.0 * k + lock_w + 4.0 * k;
    let (chip_y, chip_h) = (11.0 * k, 17.0 * k);
    let (chip_bg, chip_fg, chip_a) = match state {
        VpnState::On => (VPN_ON, VPN_ON, 0.22),
        VpnState::Off => (0xFFFFFF, MUTED, 0.08),
        VpnState::Dropped => (VPN_DROPPED_COLOR, VPN_DROPPED_COLOR, 0.22),
    };
    g.fill_round(w - pad - chip_w, chip_y, chip_w, chip_h, chip_h / 2.0, argb(chip_bg, chip_a * a));
    let chip_x = w - pad - chip_w;
    draw_lock(g, chip_x + 6.0 * k, chip_y + chip_h / 2.0, state != VpnState::On, argb(chip_fg, a));
    tip([chip_x, chip_y, chip_w, chip_h], match &vpn {
        Some(v) if state == VpnState::On => format!("Connected to {}", v.name),
        _ if state == VpnState::Dropped => "VPN dropped \u{00B7} click the bar to clear".to_string(),
        _ => "No VPN connected".to_string(),
    });
    g.text(chip_text, res.small_bold, chip_x + 6.0 * k + lock_w + 2.0 * k, chip_y, chip_w - lock_w - 10.0 * k, chip_h, argb(chip_fg, a), 1);
    // Kill switch button: a shield in a circle; click to switch it (after a confirm card).
    let ks = [chip_x - 5.0 * k - chip_h, chip_y, chip_h, chip_h];
    let (ks_mark, ks_color) = kill_look();
    let ks_bg = if ks_color == MUTED { 0xFFFFFF } else { ks_color };
    let ks_alpha = if mouse_over(ks) { 0.30 } else if ks_color == MUTED { 0.08 } else { 0.22 };
    g.fill_round(ks[0], ks[1], ks[2], ks[3], chip_h / 2.0, argb(ks_bg, ks_alpha * a));
    draw_shield(g, ks[0] + chip_h / 2.0 - 4.5 * k, chip_y + chip_h / 2.0, ks_mark, argb(ks_color, a));
    *KILL_ICON.lock().unwrap() = ks;
    tip(ks, match killswitch::state() {
        killswitch::State::Active | killswitch::State::Kept if killswitch::blocking() => "Kill switch is blocking: no VPN, no internet",
        killswitch::State::Active => "Kill switch on: only the VPN goes online",
        killswitch::State::Kept => "Kill switch still on from before the app closed",
        killswitch::State::Paused => "Kill switch paused until the VPN is back",
        killswitch::State::NeedsAdmin => "Kill switch needs admin \u{00B7} click to restart",
        killswitch::State::Failed => "Kill switch: Windows refused the block",
        killswitch::State::Off => "Kill switch off \u{00B7} click to turn on",
    });
    let chip_w = chip_w + chip_h + 5.0 * k; // the header makes room for both
    // (A copy: a lock taken in the `match` would be held through the whole block.)
    let lan_now = LAN.lock().unwrap().clone();
    let (header, name) = match &lan_now {
        Some(l) if !l.name.is_empty() => (format!("{}  \u{00B7}  {}", l.kind, l.name), l.name.clone()),
        Some(l) => (l.kind.to_string(), l.kind.to_string()),
        None => ("No network".to_string(), "No network".to_string()),
    };
    let (router_text, router_color) = match ROUTER_MS.load(Relaxed) {
        _ if !cfg.show_router => (String::new(), MUTED),
        -2 => (String::new(), MUTED),
        -3 => ("router \u{2013}".to_string(), MUTED), // can't be pinged from here
        -1 => ("router \u{2715}".to_string(), BAD),
        ms => (format!("router {} ms", ms.max(1)), MUTED),
    };
    // When it gets tight, the network's name matters most: "Wi-Fi" goes first (the signal bars
    // say it too), then "router" before its ping. Only then is the name cut.
    let width = |t: &str| if t.is_empty() { 0.0 } else { g.text_width(t, res.small) + 4.0 * k };
    let signal_w = if lan_now.as_ref().is_some_and(|l| l.signal.is_some()) { 26.0 * k } else { 0.0 };
    let room = inner - chip_w - 16.0 * k - signal_w;
    let short_router = match ROUTER_MS.load(Relaxed) {
        -3 => String::new(),        // nothing to tell
        -1 => router_text.clone(), // a problem: keep the word
        _ => router_text.trim_start_matches("router ").to_string(),
    };
    let (shown, router_text) = [(&header, &router_text), (&name, &router_text), (&name, &short_router)]
        .into_iter()
        .find(|(n, r)| width(n) + width(r) <= room)
        .unwrap_or((&name, &short_router));
    let router_w = width(router_text);
    let header_w = width(shown).min(room - router_w);
    let mut after_x = pad + header_w + 4.0 * k;
    g.text(shown, res.small, pad, chip_y, header_w, chip_h, argb(MUTED, a), 0);
    if *shown != header || header_w < width(shown) {
        tip([pad, chip_y, header_w, chip_h], header.clone());
    }
    // Wi-Fi signal: four small bars right after the name.
    if let Some(dbm) = lan_now.as_ref().and_then(|l| l.signal) {
        let (bars, _) = lan::signal_bars(dbm);
        let lit = match bars {
            0 | 1 => BAD,
            2 => SLOW,
            _ => TEXT,
        };
        let (bw, gap, bh) = (3.0 * k, 1.5 * k, 10.0 * k);
        let x0 = pad + header_w + 4.0 * k;
        let base = chip_y + chip_h / 2.0 + bh / 2.0;
        for i in 0..4u32 {
            let h = bh * (i + 1) as f32 / 4.0;
            let color = if i < bars.max(1) { argb(lit, 0.85 * a) } else { argb(0xFFFFFF, 0.18 * a) };
            g.fill_round(x0 + i as f32 * (bw + gap), base - h, bw, h, 1.0 * k, color);
        }
        after_x = x0 + 4.0 * (bw + gap) + 4.0 * k;
        let quality = match bars { 0 | 1 => "weak", 2 => "fair", 3 => "good", _ => "excellent" };
        // "Wi-Fi: good (-64 dBm) · 5 GHz, ch 36 · 721 Mbps", with what Windows tells.
        let mut text = format!("Wi-Fi: {quality} ({dbm} dBm)");
        if let Some(l) = &lan_now {
            if let (Some(band), Some(ch)) = (l.band(), l.channel) {
                text += &format!(" \u{00B7} {band}, ch {ch}");
            }
            if let Some(mbps) = l.link_mbps {
                text += &format!(" \u{00B7} {mbps} Mbps");
            }
        }
        tip([x0 - 2.0 * k, chip_y, 4.0 * (bw + gap) + 3.0 * k, chip_h], text);
    }
    if !router_text.is_empty() {
        g.text(router_text, res.small, after_x + 4.0 * k, chip_y, router_w, chip_h, argb(router_color, a), 0);
        tip([after_x + 4.0 * k, chip_y, router_w, chip_h], match ROUTER_MS.load(Relaxed) {
            -3 => "Your router doesn't answer pings",
            -1 => "Your router isn't answering",
            _ => "Ping to your router",
        });
    }

    // Big ping number with status dot and word.
    let (row_y, row_h) = (30.0 * k, 26.0 * k);
    if several && mouse_over(*SERVER_AREA.lock().unwrap()) {
        let r = *SERVER_AREA.lock().unwrap();
        g.fill_round(r[0], r[1], r[2], r[3], 7.0 * k, argb(0xFFFFFF, 0.07 * a));
    }
    g.dot(pad + 4.0 * k, row_y + row_h / 2.0, 4.0 * k, st.color, a);
    g.text(&st.short, res.big, pad + 13.0 * k, row_y, inner, row_h, argb(TEXT, a), 0);
    let word_tw = g.text_width(st.word, res.small_bold) + 2.0 * k;
    tip([w - pad - word_tw, row_y, word_tw, row_h], format!("Slow above {} ms (set in settings)", cfg.warn_ms));
    // Same 3 px drop as the jitter and server texts, so all three sit on one line next to the big number.
    g.text(st.word, res.small_bold, pad, row_y + 3.0 * k, inner, row_h, argb(st.color, a), 2);
    // Which server the ping goes to, small and grey right after the number.
    let host_x = pad + 13.0 * k + g.text_width(&st.short, res.big) + 2.0 * k;
    let mut word_w = g.text_width(st.word, res.small_bold) + 4.0 * k;
    if let Some(j) = jitter_ms(&pings, cfg.graph_min.max(1) as u64 * 60) {
        // How much the ping jumps around (average change between pings).
        let jt = format!("jitter {j} ms");
        let jw = g.text_width(&jt, res.small) + 2.0 * k;
        g.text(&jt, res.small, w - pad - word_w - jw, row_y + 3.0 * k, jw, row_h, argb(MUTED, a), 2);
        tip([w - pad - word_w - jw, row_y, jw, row_h], "Jitter: how much the ping jumps around");
        word_w += jw + 4.0 * k;
    }
    let host_w = (w - pad - word_w - host_x).max(0.0);
    let host_text = format!("to {host}");
    // Only when it fits whole: a cut-off "to..." says nothing. (With several servers it
    // has to say which one this is, so then even a cut-off name helps.)
    let host_tw = g.text_width(&host_text, res.small) + 2.0 * k;
    let mut ping_end = host_x;
    if host_tw <= host_w || (several && host_w > 40.0 * k) {
        g.text(&host_text, res.small, host_x, row_y + 3.0 * k, host_w, row_h, argb(MUTED, a), 0);
        ping_end += host_tw.min(host_w);
    }
    let area = [pad - 4.0 * k, row_y, ping_end - pad + 8.0 * k, row_h];
    if several {
        *SERVER_AREA.lock().unwrap() = area;
        tip(area, format!("Ping to {host} \u{00B7} click for the next server"));
    } else {
        *SERVER_AREA.lock().unwrap() = [0.0; 4];
        tip(area, format!("Ping to {host}, every {} s", cfg.interval_s));
    }

    // VPN row: connection name in green, then a small protocol label.
    let (vpn_y, vpn_h) = (58.0 * k, 16.0 * k);
    let label_w = g.text_width("Location", res.small_bold) + 10.0 * k;
    g.text("VPN", res.small_bold, pad, vpn_y, label_w, vpn_h, argb(MUTED, a), 0);
    let name_x = pad + label_w;
    match &vpn {
        Some(v) => {
            let tag_w = v.protocol.map_or(0.0, |p| g.text_width(p, res.small) + 12.0 * k);
            let room = w - pad - name_x - if tag_w > 0.0 { tag_w + 8.0 * k } else { 0.0 };
            let name_w = (g.text_width(&v.name, res.small_bold) + 4.0 * k).min(room);
            g.text(&v.name, res.small_bold, name_x, vpn_y, name_w, vpn_h, argb(VPN_ON, a), 0);
            if let Some(p) = v.protocol {
                let tag_x = w - pad - tag_w; // right-aligned, like the IP below it
                g.fill_round(tag_x, vpn_y, tag_w, vpn_h, vpn_h / 2.0, argb(0xFFFFFF, 0.08 * a));
                g.text(p, res.small, tag_x, vpn_y, tag_w, vpn_h, argb(MUTED, a), 1);
                tip([tag_x, vpn_y, tag_w, vpn_h], "How the VPN connects (its protocol)");
            }
        }
        None if state == VpnState::Dropped => {
            let hint = "click to clear";
            let hint_w = g.text_width(hint, res.small) + 4.0 * k;
            let text = format!("{} dropped", VPN_LAST.lock().unwrap());
            g.text(&text, res.small_bold, name_x, vpn_y, w - pad - name_x - hint_w - 8.0 * k, vpn_h, argb(VPN_DROPPED_COLOR, a), 0);
            g.text(hint, res.small, w - pad - hint_w, vpn_y, hint_w, vpn_h, argb(MUTED, a), 2);
        }
        None => g.text("Not connected", res.small, name_x, vpn_y, w - pad - name_x, vpn_h, argb(MUTED, a), 0),
    }

    // Location row: where the VPN exits to the internet, plus the public IP.
    let loc_y = 76.0 * k;
    g.text("Location", res.small_bold, pad, loc_y, label_w, vpn_h, argb(MUTED, a), 0);
    let loc = VPN_LOC.lock().unwrap().clone();
    match (&vpn, loc) {
        (Some(_), Some(l)) => {
            let place_w = (g.text_width(&l.place, res.small_bold) + 4.0 * k).min(w - pad - name_x);
            g.text(&l.place, res.small_bold, name_x, loc_y, place_w, vpn_h, argb(TEXT, a), 0);
            let ip_x = name_x + place_w + 8.0 * k;
            g.text(&l.ip, res.small, ip_x, loc_y, (w - pad - ip_x).max(0.0), vpn_h, argb(MUTED, a), 2);
            let ip_w = g.text_width(&l.ip, res.small) + 2.0 * k;
            tip([w - pad - ip_w, loc_y, ip_w, vpn_h], "Your public IP: what websites see");
            tip([name_x, loc_y, place_w, vpn_h], "Where the VPN takes you online");
        }
        (Some(_), None) => g.text("Locating...", res.small, name_x, loc_y, w - pad - name_x, vpn_h, argb(MUTED, a), 0),
        (None, _) => g.text("-", res.small, name_x, loc_y, w - pad - name_x, vpn_h, argb(MUTED, a), 0),
    }

    // Ping history graph.
    let (gx, gy, gh) = (pad, GRAPH_Y * k, GRAPH_H * k);
    let label_y = GRAPH_LABEL_Y * k; // own line above the graph, so the lines never cross the text
    // Pings from the last `graph_min` minutes, grouped into buckets so long spans
    // still draw quickly. Each bucket keeps its worst ping; any failure marks it failed.
    let span = cfg.graph_min.max(1) as f32 * 60.0;
    let now = Instant::now();
    let history: Vec<i32>;
    let mut buckets: Vec<Option<i32>> = vec![None; GRAPH_BUCKETS];
    let day_view = cfg.graph_view == 4;
    if day_view {
        // The last 24 hours: each part's average, so the slow times of day stand out;
        // red where most pings were lost.
        buckets = day::parts(GRAPH_BUCKETS)
            .iter()
            .map(|p| if p.empty() { None } else if p.loss() > 50 { Some(-1) } else { p.avg() })
            .collect();
        history = buckets.iter().flatten().copied().collect();
    } else {
        let recent: Vec<(f32, i32)> = pings
            .iter()
            .map(|&(t, ms)| (now.duration_since(t).as_secs_f32(), ms))
            .filter(|&(age, _)| age <= span)
            .collect();
        history = recent.iter().map(|&(_, ms)| ms).collect();
        for &(age, ms) in &recent {
            let b = (((1.0 - age / span) * (GRAPH_BUCKETS - 1) as f32).round() as usize).min(GRAPH_BUCKETS - 1);
            buckets[b] = Some(match buckets[b] {
                None => ms,
                Some(old) if old < 0 || ms < 0 => -1,
                Some(old) => old.max(ms),
            });
        }
    }
    let apps_view = cfg.graph_view == 3;
    tip([gx, label_y - 2.0 * k, inner, gy + gh - label_y + 4.0 * k], match cfg.graph_view {
        3 => "Scroll for more apps \u{00B7} click to switch view",
        4 => "Ping over 24 hours \u{00B7} click to switch view",
        1 => "Ping only \u{00B7} click to switch view",
        2 => "Speeds only \u{00B7} click to switch view",
        _ => "Ping and speeds \u{00B7} click to switch view",
    });
    if !apps_view {
        g.line(gx, gy + gh, gx + inner, gy + gh, argb(0xFFFFFF, 0.10 * a), k);
    }
    let top = history.iter().copied().max().unwrap_or(0).max(cfg.warn_ms as i32) as f32 * 1.15;
    let step = inner / (GRAPH_BUCKETS - 1) as f32;
    let (show_ping, show_traffic) = match cfg.graph_view {
        1 | 4 => (true, false),
        2 => (false, true),
        3 => (false, false),
        _ => (true, true),
    };

    // Which view, top-left; traffic scale, top-right. Drawn first so the lines go over them.
    if apps_view {
        draw_apps(g, gx, label_y, inner, a);
    } else {
        let used = usage::SINCE_START_DOWN.load(Relaxed) + usage::SINCE_START_UP.load(Relaxed);
        let used_text = format!("Since PC start  {}", usage::size(used));
        g.text(&used_text, res.small, gx, label_y, inner / 2.0 + 10.0 * k, 12.0 * k, argb(MUTED, 0.75 * a), 0);
        if !show_traffic {
            g.text(if day_view { "last 24 hours" } else { "ping only" }, res.small, gx + inner / 2.0, label_y, inner / 2.0, 12.0 * k, argb(MUTED, 0.55 * a), 2);
        }
    }

    if show_traffic {
        // Average speed per bucket, scaled to the busiest moment in view.
        let mut sums = vec![(0u64, 0u64, 0u32); GRAPH_BUCKETS];
        for &(t, up, down) in TRAFFIC.lock().unwrap().iter() {
            let age = now.duration_since(t).as_secs_f32();
            if age > span {
                continue;
            }
            let b = (((1.0 - age / span) * (GRAPH_BUCKETS - 1) as f32).round() as usize).min(GRAPH_BUCKETS - 1);
            sums[b] = (sums[b].0 + up, sums[b].1 + down, sums[b].2 + 1);
        }
        let pts: Vec<(f32, u64, u64)> = sums
            .iter()
            .enumerate()
            .filter(|(_, s)| s.2 > 0)
            .map(|(i, s)| (gx + i as f32 * step, s.0 / s.2 as u64, s.1 / s.2 as u64))
            .collect();
        let peak = pts.iter().map(|p| p.1.max(p.2)).max().unwrap_or(0).max(10 * 1024); // at least 10 KB/s
        let tt = peak as f32 * 1.15;
        let y_of = |v: u64| gy + gh - (v as f32 / tt).min(1.0) * gh;
        let strong = if show_ping { 1.0 } else { 1.6 }; // bolder when it's the only thing shown
        if pts.len() >= 2 {
            // Download: soft filled area with a thin top edge.
            let mut area: Vec<(f32, f32)> = vec![(pts[0].0, gy + gh)];
            area.extend(pts.iter().map(|p| (p.0, y_of(p.2))));
            area.push((pts[pts.len() - 1].0, gy + gh));
            g.fill_poly(&area, argb(VPN_INFO_BLUE, 0.16 * strong * a));
            let edge: Vec<(f32, f32)> = pts.iter().map(|p| (p.0, y_of(p.2))).collect();
            g.stroke(&edge, argb(VPN_INFO_BLUE, 0.45 * strong * a), 1.0 * k);
            // Upload: thin line.
            let up: Vec<(f32, f32)> = pts.iter().map(|p| (p.0, y_of(p.1))).collect();
            g.stroke(&up, argb(UPLOAD_PURPLE, 0.5 * strong * a), 1.0 * k);
        }
        // Legend + scale, right-aligned: "↓ ↑  top 1.8 MB/s" with the arrows in their line colours.
        let (ly, lh) = (label_y, 12.0 * k);
        let scale = format!("top {}/s", speed(peak));
        let sw = g.text_width(&scale, res.small) + 2.0 * k;
        let aw = g.text_width("\u{2193}", res.small_bold) + 2.0 * k;
        let mut x = gx + inner - sw;
        g.text(&scale, res.small, x, ly, sw, lh, argb(MUTED, 0.75 * a), 0);
        x -= aw + 4.0 * k;
        g.text("\u{2191}", res.small_bold, x, ly, aw, lh, argb(UPLOAD_PURPLE, a), 0);
        x -= aw;
        g.text("\u{2193}", res.small_bold, x, ly, aw, lh, argb(VPN_INFO_BLUE, a), 0);
    }

    let mut prev: Option<(f32, f32)> = None;
    for (i, bucket) in buckets.iter().enumerate() {
        if !show_ping {
            break;
        }
        let Some(ms) = *bucket else { continue }; // no ping in this slice: the line carries on
        let x = gx + i as f32 * step;
        if ms < 0 {
            g.line(x, gy + gh * 0.35, x, gy + gh, argb(BAD, 0.8 * a), 2.0 * k);
            prev = None;
            continue;
        }
        let y = gy + gh - (ms as f32 / top).min(1.0) * gh;
        let color = if ms > cfg.warn_ms as i32 { SLOW } else { GOOD };
        if let Some((px, py)) = prev {
            g.line(px, py, x, y, argb(color, a), 1.6 * k);
        }
        prev = Some((x, y));
    }

    // Footer: average and loss over the graph's span on the left, traffic on the right.
    let ok: Vec<i32> = history.iter().copied().filter(|&m| m >= 0).collect();
    let mut footer = String::new();
    if !history.is_empty() {
        let loss = (history.len() - ok.len()) * 100 / history.len();
        let avg = if ok.is_empty() { "-".into() } else { format!("{} ms", ok.iter().sum::<i32>() / ok.len() as i32) };
        footer = format!("avg {avg} \u{00B7} loss {loss}%");
    }
    if day_view {
        let t = day::total();
        footer = format!("avg {} \u{00B7} loss {}%", t.avg().map_or("-".into(), |a| format!("{a} ms")), t.loss());
    }
    let foot_y = FOOT_Y * k;
    let left_w = g.text_width(&footer, res.small) + 4.0 * k;
    g.text(&footer, res.small, pad, foot_y, left_w, 14.0 * k, argb(MUTED, a), 0);
    if !footer.is_empty() {
        tip([pad, foot_y - 2.0 * k, left_w, 18.0 * k], if day_view { "Average ping and lost pings, last 24 hours".into() } else { format!("Average ping and lost pings, last {} min", cfg.graph_min) });
    }
    let (up, down) = (speed(UP_BPS.load(Relaxed)), speed(DOWN_BPS.load(Relaxed)));
    let right_x = pad + left_w + 6.0 * k;
    let icon_w = 16.0 * k;
    let right_end = w - pad - icon_w - 6.0 * k;
    // "↑ 3 KB · ↓ 2 KB"
    let right = format!("\u{2191} {up} \u{00B7} \u{2193} {down}");
    g.text(&right, res.small, right_x, foot_y, (right_end - right_x).max(0.0), 14.0 * k, argb(MUTED, a), 2);
    let right_w = g.text_width(&right, res.small) + 2.0 * k;
    tip([right_end - right_w, foot_y - 2.0 * k, right_w, 18.0 * k], "Upload and download right now");

    // Speed test: a small gauge icon at the right end (a bit bigger area to click).
    let icon = [w - pad - icon_w - 3.0 * k, foot_y - 4.0 * k, icon_w + 6.0 * k, 22.0 * k];
    *SPEED_ICON.lock().unwrap() = icon;
    tip(icon, "Speed test");
    let hot = mouse_over(icon);
    if hot {
        g.fill_round(icon[0], icon[1] + 1.0 * k, icon[2], icon[3] - 2.0 * k, 7.0 * k, argb(0xFFFFFF, 0.10 * a));
    }
    draw_gauge_icon(g, icon[0] + icon[2] / 2.0, foot_y + 10.0 * k, argb(if hot { TEXT } else { MUTED }, a));
}

/// A screen's work area (without the taskbar), and whether it's the main one.
unsafe fn screen_info(mon: HMONITOR) -> Option<(RECT, bool)> {
    let mut info: MONITORINFO = zeroed();
    info.cbSize = size_of::<MONITORINFO>() as u32;
    (GetMonitorInfoW(mon, &mut info) != 0).then_some((info.rcWork, info.dwFlags & 1 /* MONITORINFOF_PRIMARY */ != 0))
}

/// The work areas of all screens: the main one, then the others from left to right.
pub fn screens() -> Vec<RECT> {
    unsafe extern "system" fn each(mon: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        if let Some(s) = screen_info(mon) {
            (*(data as *mut Vec<(RECT, bool)>)).push(s);
        }
        1
    }
    let mut list: Vec<(RECT, bool)> = Vec::new();
    unsafe { EnumDisplayMonitors(null_mut(), null(), Some(each), &mut list as *mut Vec<(RECT, bool)> as LPARAM) };
    list.sort_by_key(|(r, main)| (!main, r.left, r.top));
    list.into_iter().map(|(r, _)| r).collect()
}

/// "Follow mouse": the screen the pointer was last seen on (see follow_mouse).
static MOUSE_SCREEN: AtomicIsize = AtomicIsize::new(0);

/// Where the bar goes. A screen that isn't there (any more) falls back to the main one.
fn work_area(screen: u32) -> RECT {
    let picked = match screen {
        0 => None,
        FOLLOW_MOUSE => unsafe { screen_info(MOUSE_SCREEN.load(Relaxed) as HMONITOR) }.map(|s| s.0),
        n => screens().get(n as usize).copied(),
    };
    if let Some(r) = picked {
        return r;
    }
    let mut wa: RECT = unsafe { zeroed() };
    unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut wa as *mut RECT as *mut c_void, 0) };
    wa
}

/// Moves the bar along when the pointer has gone to another screen.
unsafe fn follow_mouse(hwnd: HWND) {
    if CONFIG.lock().unwrap().screen != FOLLOW_MOUSE {
        return;
    }
    let mut pt: POINT = zeroed();
    if GetCursorPos(&mut pt) == 0 {
        return;
    }
    let now = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) as isize;
    if MOUSE_SCREEN.swap(now, Relaxed) != now {
        render(hwnd);
    }
}
/// Draws the widget into a per-pixel-alpha bitmap and puts it on screen,
/// anchored to the bottom-right corner above the clock.
unsafe fn render(hwnd: HWND) {
    let k = scale();
    let t = f32::from_bits(ANIM.load(Relaxed));
    let e = t * t * (3.0 - 2.0 * t); // ease in-out
    let pill_w = if CONFIG.lock().unwrap().bar_traffic {
        PILL_W + PILL_TRAFFIC_W
    } else if PING_MS.load(Relaxed) >= 1000 {
        PILL_W + PILL_LONG_W
    } else {
        PILL_W
    };
    let m = f32::from_bits(MODE.load(Relaxed));
    let m = m * m * (3.0 - 2.0 * m);
    let open_h = lerp(ISLAND_H, f32::from_bits(CARD_H.load(Relaxed)), m);
    let w = lerp(pill_w, ISLAND_W, e) * k;
    let h = lerp(PILL_H, open_h, e) * k;
    let (wi, hi) = (w.ceil() as i32, h.ceil() as i32);

    let wa = work_area(CONFIG.lock().unwrap().screen);
    let m = (MARGIN * k) as i32;
    let (_, side, top) = POSITIONS[(CONFIG.lock().unwrap().position as usize).min(POSITIONS.len() - 1)];
    let x = match side {
        -1 => wa.left + m,
        0 => (wa.left + wa.right - wi) / 2,
        _ => wa.right - m - wi,
    };
    let pos = POINT { x, y: if top { wa.top + m } else { wa.bottom - m - hi } };
    let screen = GetDC(null_mut());
    let mem = CreateCompatibleDC(screen);
    let mut bi: BITMAPINFO = zeroed();
    bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    bi.bmiHeader.biWidth = wi;
    bi.bmiHeader.biHeight = -hi; // top-down
    bi.bmiHeader.biPlanes = 1;
    bi.bmiHeader.biBitCount = 32;
    let mut bits = null_mut();
    let dib = CreateDIBSection(mem, &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    let old = SelectObject(mem, dib);

    let mut bmp = null_mut();
    GdipCreateBitmapFromScan0(wi, hi, wi * 4, 0xE200B /* 32bpp PARGB */, bits as *mut u8, &mut bmp);
    let mut g = null_mut();
    GdipGetImageGraphicsContext(bmp as *mut GpImage, &mut g);
    GdipSetSmoothingMode(g, 4); // anti-alias
    GdipSetTextRenderingHint(g, 4); // anti-alias
    draw(&Gfx(g), w, h, e);
    GdipDeleteGraphics(g);
    GdipDisposeImage(bmp as *mut GpImage);

    let size = SIZE { cx: wi, cy: hi };
    let src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION { BlendOp: 0, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: 1 };
    UpdateLayeredWindow(hwnd, screen, &pos, &size, mem, &src, 0, &blend, ULW_ALPHA);

    SelectObject(mem, old);
    DeleteObject(dib);
    DeleteDC(mem);
    ReleaseDC(null_mut(), screen);
}

/// What the closed bar shows; when this is unchanged, redrawing it changes nothing.
fn bar_look() -> String {
    let st = status();
    let traffic = if CONFIG.lock().unwrap().bar_traffic {
        format!("{}|{}", speed(UP_BPS.load(Relaxed)), speed(DOWN_BPS.load(Relaxed)))
    } else {
        String::new()
    };
    format!("{}|{:x}|{:x}|{}", st.short, st.color, vpn_color(), traffic)
}

/// Redraws, except when only the closed bar is on screen and it would look the same.
/// (The open island has a graph and more, so it always redraws.)
unsafe fn render_if_changed(hwnd: HWND) {
    static LAST: Mutex<String> = Mutex::new(String::new());
    let closed = f32::from_bits(ANIM.load(Relaxed)) == 0.0;
    let look = bar_look();
    let mut last = LAST.lock().unwrap();
    if closed && *last == look {
        return;
    }
    *last = if closed { look } else { String::new() }; // after the island, draw the bar fresh once
    drop(last);
    render(hwnd);
}

unsafe fn anim_step(hwnd: HWND) {
    let alert = alert_on();
    // Hovering opens it, or (when set to open by click) hovering after a click on the bar.
    let hovered = HOVER.load(Relaxed) && (!CONFIG.lock().unwrap().open_click || CLICK_OPEN.load(Relaxed));
    let target = if hovered || alert || PINNED.load(Relaxed) || speedtest::screen() { 1.0 } else { 0.0 };
    let m_target = if alert { 1.0 } else { 0.0 };
    let t = f32::from_bits(ANIM.load(Relaxed));
    let m = f32::from_bits(MODE.load(Relaxed));
    let step = 15.0 / ANIM_MS;
    // (Already there: stay. Stepping down from 1.0 here made the open island hiccup.)
    let next = if target > t { (t + step).min(1.0) } else if target < t { (t - step).max(0.0) } else { t };
    // Island <-> alert card morphs while open; from the bar it just opens as the right one.
    let m_next = if t == 0.0 {
        m_target
    } else if target == 1.0 {
        // (Same as above: already the alert card, stay; stepping down made it hiccup on hover.)
        if m_target > m { (m + step).min(1.0) } else if m_target < m { (m - step).max(0.0) } else { m }
    } else {
        m
    };
    ANIM.store(next.to_bits(), Relaxed);
    MODE.store(m_next.to_bits(), Relaxed);
    if next == target && (m_next == m_target || next == 0.0) {
        KillTimer(hwnd, TIMER_ANIM);
    }
    render(hwnd);
}

unsafe fn show_alert(hwnd: HWND, al: Alert) {
    CARD_H.store(if al.step > 0 { welcome::H } else { ALERT_H }.to_bits(), Relaxed);
    let sticky = al.sticky;
    *SHOWN_ALERT.lock().unwrap() = Some(al);
    if sticky {
        KillTimer(hwnd, TIMER_ALERT);
    } else {
        SetTimer(hwnd, TIMER_ALERT, ALERT_SHOW_MS, None);
    }
    SetTimer(hwnd, TIMER_ANIM, 15, None);
}

/// The card is done: the next one waiting takes its place.
unsafe fn dismiss_alert(hwnd: HWND) {
    *SHOWN_ALERT.lock().unwrap() = None;
    clear(hwnd);
    cards::next(hwnd);
}

/// No card on screen any more.
unsafe fn clear(hwnd: HWND) {
    *ALERT_BUTTON.lock().unwrap() = [0.0; 4];
    *ALERT_SECOND.lock().unwrap() = [0.0; 4];
    KillTimer(hwnd, TIMER_ALERT);
    SetTimer(hwnd, TIMER_ANIM, 15, None);
}

/// Redraws when the pointer moved onto or off the gauge icon or the speed test button.
unsafe fn redraw_if_hot_changed(hwnd: HWND) {
    let open = f32::from_bits(ANIM.load(Relaxed)) >= 0.99;
    let hot = if !open {
        0
    } else if alert_on() {
        if mouse_over(*ALERT_BUTTON.lock().unwrap()) { 9 } else if mouse_over(*ALERT_SECOND.lock().unwrap()) { 12 } else { 0 }
    } else if speedtest::screen() {
        if mouse_over(*SPEED_BUTTON.lock().unwrap()) {
            2
        } else if mouse_over(*SPEED_CLOSE.lock().unwrap()) {
            3
        } else if let Some(n) = SPEED_MODES.lock().unwrap().iter().position(|r| mouse_over(*r)) {
            4 + n as u32
        } else {
            0
        }
    } else if mouse_over(*SPEED_ICON.lock().unwrap()) {
        1
    } else if mouse_over(*KILL_ICON.lock().unwrap()) {
        10
    } else if mouse_over(*SERVER_AREA.lock().unwrap()) {
        11
    } else {
        0
    };
    if HOT.swap(hot, Relaxed) != hot {
        render(hwnd);
    }
}

// Close the island once the cursor has been outside its box for a moment.
// (Checks the whole box, so the see-through rounded corners don't count as "left".)
unsafe fn hover_check(hwnd: HWND) {
    if MENU_OPEN.load(Relaxed) {
        return; // the pointer is on its way to the menu
    }
    let mut pt: POINT = zeroed();
    let mut rc: RECT = zeroed();
    GetCursorPos(&mut pt);
    GetWindowRect(hwnd, &mut rc);
    let inside = pt.x >= rc.left && pt.x < rc.right && pt.y >= rc.top && pt.y < rc.bottom;
    if inside {
        OUTSIDE_MS.store(0, Relaxed);
    } else {
        *MOUSE.lock().unwrap() = (-1.0, -1.0);
        redraw_if_hot_changed(hwnd);
        tip_track(hwnd);
    }
    if inside {
    } else if OUTSIDE_MS.fetch_add(50, Relaxed) + 50 >= CLOSE_DELAY_MS {
        HOVER.store(false, Relaxed);
        CLICK_OPEN.store(false, Relaxed); // left: next time it takes a click again
        KillTimer(hwnd, TIMER_HOVER);
        SetTimer(hwnd, TIMER_ANIM, 15, None);
    }
}

// Hide while a full-screen app, game or presentation is running.
fn fullscreen_app_running() -> bool {
    let mut state = 0;
    unsafe { SHQueryUserNotificationState(&mut state) };
    matches!(state, 2 | 3 | 4) // busy, D3D full screen, presentation mode
}

unsafe fn watch(hwnd: HWND) {
    follow_mouse(hwnd);
    let show = WANT_VISIBLE.load(Relaxed) && !fullscreen_app_running();
    let visible = IsWindowVisible(hwnd) != 0;
    if show && !visible {
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        cards::next(hwnd); // what came in the meantime
    } else if !show && visible {
        ShowWindow(hwnd, SW_HIDE);
        cards::hold(hwnd);
    }
    if show && !MENU_OPEN.load(Relaxed) {
        // The taskbar sometimes pushes itself above us; stay on top.
        SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
    welcome::tick(hwnd);
}

// ---- Tray icon (lives in the taskbar's hidden icons) ----
/// The app's own icon (assets/icon.ico, put into the exe by build.rs), for a window.
unsafe fn app_icon(size: SYSTEM_METRICS_INDEX) -> HICON {
    let sz = GetSystemMetrics(size);
    LoadImageW(hinst(), 1 as *const u16, IMAGE_ICON, sz, sz, LR_SHARED) as HICON
}

unsafe fn make_icon(color: u32) -> HICON {
    let sz = GetSystemMetrics(SM_CXSMICON);
    let pad = sz / 8;
    let screen = GetDC(null_mut());
    let dc = CreateCompatibleDC(screen);
    let mask = CreateBitmap(sz, sz, 1, 1, null());
    let colr = CreateCompatibleBitmap(screen, sz, sz);
    let brush = CreateSolidBrush((color >> 16 & 0xFF) | (color & 0xFF00) | (color & 0xFF) << 16); // not themed: it's on the taskbar

    let old_bmp = SelectObject(dc, mask);
    let old_pen = SelectObject(dc, GetStockObject(NULL_PEN));
    let old_brush = SelectObject(dc, GetStockObject(BLACK_BRUSH));
    PatBlt(dc, 0, 0, sz, sz, WHITENESS); // white = transparent
    Ellipse(dc, pad, pad, sz - pad + 1, sz - pad + 1);
    SelectObject(dc, colr);
    SelectObject(dc, brush);
    PatBlt(dc, 0, 0, sz, sz, BLACKNESS);
    Ellipse(dc, pad, pad, sz - pad + 1, sz - pad + 1);
    SelectObject(dc, old_brush);
    SelectObject(dc, old_pen);
    SelectObject(dc, old_bmp);

    let info = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: colr };
    let icon = CreateIconIndirect(&info);
    DeleteObject(brush);
    DeleteObject(mask);
    DeleteObject(colr);
    DeleteDC(dc);
    ReleaseDC(null_mut(), screen);
    icon
}

unsafe fn tray_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut n: NOTIFYICONDATAW = zeroed();
    n.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    n.hWnd = hwnd;
    n.uID = 1;
    n.uCallbackMessage = WM_APP_TRAY;
    let tip: Vec<u16> = tooltip().encode_utf16().take(127).collect();
    n.szTip[..tip.len()].copy_from_slice(&tip);
    n
}

unsafe fn add_tray(hwnd: HWND) {
    let color = status().color;
    let old = TRAY_ICON.swap(make_icon(color), Relaxed);
    if !old.is_null() {
        DestroyIcon(old);
    }
    TRAY_COLOR.store(color, Relaxed);
    let mut n = tray_data(hwnd);
    n.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    n.hIcon = TRAY_ICON.load(Relaxed);
    Shell_NotifyIconW(NIM_ADD, &n);
}

unsafe fn update_tray(hwnd: HWND) {
    // Skip when nothing on the tray icon changed.
    static LAST: Mutex<(String, u32)> = Mutex::new((String::new(), 0));
    let now = (tooltip(), status().color);
    {
        let mut last = LAST.lock().unwrap();
        if *last == now {
            return;
        }
        *last = now;
    }
    let mut n = tray_data(hwnd);
    n.uFlags = NIF_TIP;
    let color = status().color;
    let mut old = null_mut();
    if TRAY_COLOR.swap(color, Relaxed) != color {
        old = TRAY_ICON.swap(make_icon(color), Relaxed);
        n.uFlags |= NIF_ICON;
        n.hIcon = TRAY_ICON.load(Relaxed);
    }
    Shell_NotifyIconW(NIM_MODIFY, &n);
    if !old.is_null() {
        DestroyIcon(old);
    }
}

unsafe fn show_menu(hwnd: HWND) {
    let menu = CreatePopupMenu();
    AppendMenuW(menu, MF_STRING, ID_SETTINGS, wide("Settings...").as_ptr());
    let check = if WANT_VISIBLE.load(Relaxed) { MF_CHECKED } else { MF_UNCHECKED };
    AppendMenuW(menu, MF_STRING | check, ID_TOGGLE, wide("Show Ping Island").as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    AppendMenuW(menu, MF_STRING, ID_EXIT, wide("Exit").as_ptr());
    let mut pt: POINT = zeroed();
    GetCursorPos(&mut pt);
    SetForegroundWindow(hwnd);
    tip_hide(hwnd);
    MENU_OPEN.store(true, Relaxed);
    TrackPopupMenu(menu, TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, null());
    MENU_OPEN.store(false, Relaxed);
    PostMessageW(hwnd, WM_NULL, 0, 0);
    DestroyMenu(menu);
}

unsafe extern "system" fn widget_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if wp == TIMER_WATCH => watch(hwnd),
        WM_TIMER if wp == TIMER_ANIM => anim_step(hwnd),
        WM_TIMER if wp == TIMER_TIP => {
            KillTimer(hwnd, TIMER_TIP);
            let p = *MOUSE.lock().unwrap();
            let waiting = TIP_WAIT.lock().unwrap().take();
            if let Some(r) = waiting.filter(|r| inside(*r, p)) {
                *TIP_SHOWN.lock().unwrap() = Some(r);
                render(hwnd);
            }
        }
        WM_APP_ALERT => {
            cards::arrived(hwnd);
        }
        WM_TIMER if wp == TIMER_ALERT => {
            // Keep it up while the mouse is on it.
            if HOVER.load(Relaxed) {
                SetTimer(hwnd, TIMER_ALERT, 1000, None);
            } else {
                dismiss_alert(hwnd);
            }
        }
        WM_APP_UPDATE => {
            update_tray(hwnd);
            render_if_changed(hwnd);
            settings::refresh();
        }
        WM_TIMER if wp == TIMER_HOVER => hover_check(hwnd),
        WM_APP_TRAFFIC => {
            if f32::from_bits(ANIM.load(Relaxed)) > 0.0 || CONFIG.lock().unwrap().bar_traffic {
                render_if_changed(hwnd); // only when the speeds are on screen, and changed
            }
        }
        WM_MOUSEWHEEL => {
            // Wheel positions are screen coordinates.
            let mut pt = POINT { x: (lp & 0xFFFF) as i16 as i32, y: ((lp >> 16) & 0xFFFF) as i16 as i32 };
            ScreenToClient(hwnd, &mut pt);
            let k = scale();
            let over_graph = pt.y as f32 >= (GRAPH_LABEL_Y - 2.0) * k && pt.y as f32 <= (GRAPH_Y + GRAPH_H + 2.0) * k;
            let open = f32::from_bits(ANIM.load(Relaxed)) >= 0.99;
            if open && over_graph && !speedtest::screen() && !alert_on() && CONFIG.lock().unwrap().graph_view == 3 {
                let notches = ((wp >> 16) & 0xFFFF) as i16 as i32 / 120; // + away from you = up the list
                let step = if notches == 0 { if ((wp >> 16) & 0xFFFF) as i16 > 0 { 1 } else { -1 } } else { notches };
                let first = (APPS_SCROLL.load(Relaxed) as i32 - step).max(0);
                APPS_SCROLL.store(first as u32, Relaxed); // the top end is kept in range when drawn
                render(hwnd);
            }
        }
        WM_APP_QUIT => {
            DestroyWindow(hwnd); // a new copy is taking over (or the build wants the exe)
        }
        WM_APP_SPEED => {
            SetTimer(hwnd, TIMER_ANIM, 15, None); // opens / closes the island if the screen changed
            render(hwnd);
        }
        WM_MOUSEMOVE => {
            OUTSIDE_MS.store(0, Relaxed);
            *MOUSE.lock().unwrap() = ((lp & 0xFFFF) as i16 as f32, ((lp >> 16) & 0xFFFF) as i16 as f32);
            redraw_if_hot_changed(hwnd);
            tip_track(hwnd);
            if !HOVER.swap(true, Relaxed) {
                SetTimer(hwnd, TIMER_HOVER, 50, None);
                SetTimer(hwnd, TIMER_ANIM, 15, None);
            }
        }
        WM_APP_TRAY => match (lp as u32) & 0xFFFF {
            WM_LBUTTONUP => settings::open(),
            WM_RBUTTONUP => show_menu(hwnd),
            _ => {}
        },
        WM_LBUTTONUP => {
            // The release that ends a double-click: the double-click already did its job.
            if SKIP_UP.swap(false, Relaxed) {
                return 0;
            }
            let p = ((lp & 0xFFFF) as i16 as f32, ((lp >> 16) & 0xFFFF) as i16 as f32);
            tip_hide(hwnd);
            // A click on an alert card closes it; its button (if any) does its job first.
            // (A welcome card only listens to its buttons.)
            let step = SHOWN_ALERT.lock().unwrap().as_ref().map_or(0, |al| al.step);
            if step > 0 {
                let first = inside(*ALERT_BUTTON.lock().unwrap(), p);
                if first || inside(*ALERT_SECOND.lock().unwrap(), p) {
                    welcome::press(hwnd, step, first);
                }
                return 0;
            }
            if alert_on() {
                if inside(*ALERT_BUTTON.lock().unwrap(), p) {
                    let (label, app) = SHOWN_ALERT.lock().unwrap().as_ref().map_or((None, None), |al| (al.button, al.app.clone()));
                    match label {
                        Some("Allow internet") => killswitch::allow_anyway(),
                        Some("Turn on") => killswitch::set(true),
                        Some("Turn off") => killswitch::set(false),
                        Some("Show") => settings::open_at(2), // VPN: the leak checks
                        Some("Compare") => settings::open_at(11), // VPN locations
                        Some("Block") => app.into_iter().for_each(|a| settings::block(a)),
                        Some("Details") => settings::open_at(4), // Data
                        Some("Settings") => settings::open_at(0),
                        Some("Find out") => settings::open_at(4), // Data: exact app usage
                        Some("Update now") => update::install(),
                        Some("Open page") => update::open_page("/releases/latest"),
                        _ => {}
                    }
                }
                dismiss_alert(hwnd);
                return 0;
            }
            // Set to open by click: a click on the bar opens the island.
            if CONFIG.lock().unwrap().open_click && f32::from_bits(ANIM.load(Relaxed)) < 0.5 && !CLICK_OPEN.swap(true, Relaxed) {
                SetTimer(hwnd, TIMER_ANIM, 15, None);
            }
            // Speed test: the gauge icon starts one; on its screen the button cancels / goes back.
            let open = f32::from_bits(ANIM.load(Relaxed)) >= 0.99;
            if open && !speedtest::screen() && inside(*KILL_ICON.lock().unwrap(), p) {
                killswitch::confirm();
                return 0;
            }
            if open && !speedtest::screen() && inside(*SERVER_AREA.lock().unwrap(), p) {
                step_server(false);
                render(hwnd);
                return 0;
            }
            if open && speedtest::screen() {
                if inside(*SPEED_BUTTON.lock().unwrap(), p) {
                    speedtest::press();
                } else if inside(*SPEED_CLOSE.lock().unwrap(), p) {
                    speedtest::close();
                } else if let Some(n) = SPEED_MODES.lock().unwrap().iter().position(|r| inside(*r, p)) {
                    match n {
                        0 | 1 => speedtest::set_single(n == 1),
                        _ => speedtest::set_quick(n == 2),
                    }
                }
                return 0;
            }
            if open && inside(*SPEED_ICON.lock().unwrap(), p) {
                speedtest::open();
                return 0;
            }
            // A click on the island's graph switches ping + traffic / ping / traffic / apps.
            let k = scale();
            let (cx, cy) = ((lp & 0xFFFF) as i16 as f32, ((lp >> 16) & 0xFFFF) as i16 as f32);
            if f32::from_bits(ANIM.load(Relaxed)) >= 0.99 && cy >= (GRAPH_LABEL_Y - 2.0) * k && cy <= (GRAPH_Y + GRAPH_H + 2.0) * k && cx >= 0.0 {
                let mut cfg = CONFIG.lock().unwrap().clone();
                cfg.graph_view = (cfg.graph_view + 1) % GRAPH_VIEWS;
                apply_config(cfg);
                render(hwnd);
                return 0;
            }
            // One click says "I turned the VPN off on purpose": red goes gray.
            if VPN_DROPPED.swap(false, Relaxed) {
                outage::end(outage::Kind::Vpn, Some("cleared on the bar: turned off on purpose?"));
                update_tray(hwnd);
                render(hwnd);
                settings::refresh();
            }
        }
        WM_LBUTTONDBLCLK => {
            // On a welcome card: the first click did it, don't press the next card's button too.
            if SHOWN_ALERT.lock().unwrap().as_ref().is_some_and(|al| al.step > 0) {
                SKIP_UP.store(true, Relaxed);
                return 0;
            }
            // Double-click pins / unpins the island. The first click of it already
            // switched the graph if it landed there, so switch that back.
            let k = scale();
            let cy = ((lp >> 16) & 0xFFFF) as i16 as f32;
            if f32::from_bits(ANIM.load(Relaxed)) >= 0.99 && !alert_on() && !speedtest::screen() && cy >= (GRAPH_LABEL_Y - 2.0) * k && cy <= (GRAPH_Y + GRAPH_H + 2.0) * k {
                let mut cfg = CONFIG.lock().unwrap().clone();
                cfg.graph_view = (cfg.graph_view + GRAPH_VIEWS - 1) % GRAPH_VIEWS;
                apply_config(cfg);
            }
            // ... or the server.
            let p = ((lp & 0xFFFF) as i16 as f32, cy);
            if f32::from_bits(ANIM.load(Relaxed)) >= 0.99 && !alert_on() && !speedtest::screen() && inside(*SERVER_AREA.lock().unwrap(), p) {
                step_server(true);
            }
            SKIP_UP.store(true, Relaxed);
            PINNED.fetch_xor(true, Relaxed);
            SetTimer(hwnd, TIMER_ANIM, 15, None);
            render(hwnd);
        }
        WM_RBUTTONUP => show_menu(hwnd),
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
        WM_COMMAND => match wp & 0xFFFF {
            ID_SETTINGS => settings::open(),
            ID_TOGGLE => {
                WANT_VISIBLE.store(!WANT_VISIBLE.load(Relaxed), Relaxed);
                watch(hwnd);
            }
            ID_EXIT => {
                // The kill switch is set to outlive the widget: say so before it does.
                let text = "The kill switch keeps blocking after the app closes: without the VPN there is no internet.\n\nTo stop it, open Ping Island again and turn the kill switch off, or restart the PC.\n\nExit now?";
                if !killswitch::stays_on_exit()
                    || MessageBoxW(hwnd, wide(text).as_ptr(), wide("Ping Island").as_ptr(), MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES
                {
                    DestroyWindow(hwnd);
                }
            }
            _ => {}
        },
        WM_DISPLAYCHANGE => render(hwnd),
        WM_SETTINGCHANGE => {
            // Windows' light / dark switch arrives as "ImmersiveColorSet".
            LIGHT.store(want_light(), Relaxed);
            settings::retheme();
            render(hwnd);
        }
        WM_ENDSESSION if wp != 0 => {
            // Windows is shutting down / signing out (0: it was going to, but that was cancelled)
            usage::save();
            apps::save_today();
            day::save();
            vpnlog::save();
            outage::close_all();
        }
        WM_DESTROY => {
            usage::save();
            apps::save_today();
            day::save();
            vpnlog::save();
            outage::close_all();
            Shell_NotifyIconW(NIM_DELETE, &tray_data(hwnd));
            PostQuitMessage(0);
        }
        m if m == TASKBAR_CREATED.load(Relaxed) => add_tray(hwnd), // Explorer restarted
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    0
}

// ---- Start-up ----
unsafe fn register_class(name: &str, proc_: WNDPROC, style: u32, bg: HBRUSH) {
    let mut wc: WNDCLASSW = zeroed();
    wc.style = style;
    wc.lpfnWndProc = proc_;
    wc.hInstance = hinst();
    wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
    wc.hbrBackground = bg;
    let name = wide(name);
    wc.lpszClassName = name.as_ptr();
    RegisterClassW(&wc);
}

fn main() {
    // Started for one small job as administrator, not to show the widget.
    if let Some(code) = signin::helper_job() {
        std::process::exit(code);
    }
    unsafe {
        // Only one copy at a time. Started by "Exact app usage" (as administrator):
        // the old copy is closing, so wait a few seconds for it to go.
        let restarted = std::env::args().any(|a| a == "--restarted");
        let name = wide("Local\\PingIslandSingleInstance");
        let mut _mutex = CreateMutexW(null(), 1, name.as_ptr());
        let mut tries = 0;
        while GetLastError() == ERROR_ALREADY_EXISTS {
            tries += 1;
            if !restarted || tries > 50 {
                return;
            }
            CloseHandle(_mutex);
            std::thread::sleep(Duration::from_millis(200));
            _mutex = CreateMutexW(null(), 1, name.as_ptr());
        }
        files::bring_over();
        // An internal error closes the widget (panic = abort): note what and where first.
        std::panic::set_hook(Box::new(|info| {
            let path = files::path("pingisland-crash.txt");
            let admin = if apps::exact() { "admin" } else { "normal" };
            let line = format!("{} ({admin}): {info}\n", outage::stamp(outage::now()));
            use std::io::Write as _;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = f.write_all(line.as_bytes());
            }
        }));
        SetProcessDPIAware();
        load_config();
        LIGHT.store(want_light(), Relaxed);
        autostart_follow_exe();

        let screen = GetDC(null_mut());
        DPI.store(GetDeviceCaps(screen, LOGPIXELSY as _), Relaxed);
        ReleaseDC(null_mut(), screen);
        init_gdiplus();

        TASKBAR_CREATED.store(RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()), Relaxed);

        register_class("PingIsland", Some(widget_proc), CS_DBLCLKS, null_mut());
        register_class("PingIslandSettings", Some(settings::proc_), 0, null_mut());

        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            wide("PingIsland").as_ptr(),
            wide("Ping Island").as_ptr(),
            WS_POPUP,
            0,
            0,
            10,
            10,
            null_mut(),
            null_mut(),
            hinst(),
            null(),
        );
        MAIN_HWND.store(hwnd as isize, Relaxed);
        // As administrator, Windows drops messages from normal programs: let the close one through.
        ChangeWindowMessageFilterEx(hwnd, WM_APP_QUIT, MSGFLT_ALLOW, null_mut());
        render(hwnd);
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        add_tray(hwnd);
        SetTimer(hwnd, TIMER_WATCH, 1000, None);
        day::load();
        vpnlog::load();
        std::thread::spawn(ping_loop);
        std::thread::spawn(more_loop);
        std::thread::spawn(location_loop);
        usage::load();
    speedtest::load();
    outage::load();
        std::thread::spawn(traffic_loop);
        std::thread::spawn(dns_loop);
    std::thread::spawn(apps::apps_loop);
    std::thread::spawn(leak::leak_loop);
    std::thread::spawn(hotspot::hotspot_loop);
    std::thread::spawn(newapp::newapp_loop);
    std::thread::spawn(leakcheck::leakcheck_loop);
    std::thread::spawn(busy::busy_loop);
    std::thread::spawn(killswitch::killswitch_loop);
    std::thread::spawn(update::update_loop);
        if SETTINGS_LOST.load(Relaxed) {
            push_alert(Alert {
                title: "Settings were reset".into(),
                text: "The settings file was damaged.".into(),
                color: SLOW,
                button: Some("Settings"),
                sticky: true,
                lasting: false,
                step: 0,
                app: None,
            });
        }
        // Restarted from settings: back to the same tab, showing it's on.
        if let Some(page) = std::env::args().find_map(|a| a.strip_prefix("--page=")?.parse().ok()) {
            settings::open_at(page);
        }

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            let settings = SETTINGS_HWND.load(Relaxed);
            if !settings.is_null() && IsDialogMessageW(settings, &msg) != 0 {
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod slow_tests {
    use super::*;

    #[test]
    fn one_slow_ping_is_not_slow() {
        assert_eq!((slow_window(1), slow_window(10), slow_window(30)), (30, 30, 90));
        assert!(!mostly_above(&[40, 900, 45], 150)); // the average alone would say slow
        assert!(!mostly_above(&[900], 150)); // the others weren't answered
        assert!(!mostly_above(&[], 150));
        assert!(mostly_above(&[200, 300, 40], 150));
        assert!(mostly_above(&[151, 152, 151], 150));
    }
}

#[cfg(test)]
mod host_tests {
    use super::host_name;

    #[test]
    fn name_out_of_a_link() {
        for text in ["google.com", " google.com ", "https://google.com/", "HTTPS://google.com/maps?q=1#x", "google.com:443", "google.com/", "http://me:pw@google.com:80/a@b"] {
            assert_eq!(host_name(text), "google.com", "{text}");
        }
        assert_eq!((host_name("192.168.1.1"), host_name("http://192.168.1.1:8080/")), ("192.168.1.1", "192.168.1.1"));
        assert_eq!((host_name(""), host_name("https://"), host_name("/")), ("", "", ""));
    }
}

#[cfg(test)]
mod settings_tests {
    use super::has_settings;

    #[test]
    fn knows_a_damaged_file() {
        assert!(has_settings("host=8.8.8.8\ninterval=2"));
        assert!(has_settings("\u{1}\u{2}junk\nwarn=90")); // what can be read is kept
        assert!(!has_settings(""));
        assert!(!has_settings("\0\0\0\0\0\0"));
        assert!(!has_settings("hello"));
    }
}
