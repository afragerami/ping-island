// Kill switch: while it's on, only the VPN may reach the internet.
//
// Nothing waits for the VPN to drop: Windows' own packet filter (the Windows
// Filtering Platform, which Windows Firewall is built on) is told to block every
// connection that doesn't go through the VPN adapter, all the time. While the VPN is
// up that changes nothing (everything goes through it anyway); the moment it drops,
// traffic has nowhere to go, so nothing leaks, not even for a moment.
//
// It works with any VPN that has a network adapter. Let through: that adapter; the VPN
// app and its server, so it can reconnect (known by name, or learned while it was
// connected: see learn());
// the programs the user allowed in settings (they may go online without the VPN);
// the local network (router, printer, DNS on the router); this PC itself.
//
// Blocked apps are the opposite: they never get online, VPN or not, whether the kill
// switch is on or off, as long as the widget runs as administrator.
//
// Safety: the filters normally belong to this program's session with the filter
// engine (a "dynamic" session): when the widget closes or crashes, Windows removes
// them by itself, so the internet can never stay blocked by mistake.
//
// "Keep blocking if it closes" (off unless chosen) uses filters that stay instead.
// They are never marked persistent, so restarting the PC always clears them. The
// next copy running as administrator takes them over, or removes them. A note
// (pingisland-block.txt) says they're there, for copies that can't look.
//
// Needs administrator.

use super::*;
use std::collections::HashSet;
use std::net::IpAddr;
use windows_sys::core::GUID;
use windows_sys::Win32::NetworkManagement::WindowsFilteringPlatform::*;

const CHECK_MS: u64 = 1000;
const CHECK_OFF_MS: u64 = 3000; // while it's off and no app is blocked
const RPC_C_AUTHN_WINNT: u32 = 10;
/// Our group of filters in the filter engine.
const SUBLAYER: GUID = GUID::from_u128(0x7c1f5a2e_3b6d_4e8f_9a10_5d2c8e4b7f31);
/// ... and the group for filters that stay when the widget closes.
const SUBLAYER_KEPT: GUID = GUID::from_u128(0x7c1f5a2e_3b6d_4e8f_9a10_5d2c8e4b7f32);
const ALREADY_EXISTS: u32 = 0x80320009;
const LAYERS_V4: [GUID; 2] = [FWPM_LAYER_ALE_AUTH_CONNECT_V4, FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V4];
const LAYERS_V6: [GUID; 2] = [FWPM_LAYER_ALE_AUTH_CONNECT_V6, FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V6];
const SERVERS_MAX: usize = 16; // VPN servers remembered, the latest used first
const LEARN_EVERY: u32 = 10; // checks between looks at the connected VPN
/// Local network and special addresses: always let through.
const NEARBY_V4: &[(u32, u32)] = &[
    (0x0A000000, 8),  // 10.0.0.0/8
    (0xAC100000, 12), // 172.16.0.0/12
    (0xC0A80000, 16), // 192.168.0.0/16
    (0xA9FE0000, 16), // 169.254.0.0/16 (link-local)
    (0xE0000000, 4),  // 224.0.0.0/4 (multicast: device discovery)
    (0xFFFFFFFF, 32), // broadcast (getting an address from the router)
];
const NEARBY_V6: &[(u128, u8)] = &[
    (0xfe80 << 112, 10), // link-local
    (0xfc00 << 112, 7),  // unique local
    (0xff00 << 112, 8),  // multicast
];

/// What the kill switch is doing now.
#[derive(Clone, Copy, PartialEq)]
pub enum State {
    Off,
    NeedsAdmin, // switched on, but this copy isn't administrator
    Failed,     // Windows refused the filters
    Active,     // blocking everything outside the VPN
    Paused,     // "Allow internet" was clicked: open until the VPN is back
    Kept,       // an earlier copy's block is still in place, and this one isn't administrator
}
static STATE: Mutex<State> = Mutex::new(State::Off);
/// "Allow internet" on the alert: lift the block until the VPN is back.
static PAUSED: AtomicBool = AtomicBool::new(false);
/// Set to look again at once rather than at the next check.
static WAKE: (Mutex<bool>, std::sync::Condvar) = (Mutex::new(false), std::sync::Condvar::new());
/// The VPN is up (as the kill switch last saw it).
static VPN_UP: AtomicBool = AtomicBool::new(false);
/// The blocked apps' filters are in place.
static APPS_BLOCKED: AtomicBool = AtomicBool::new(false);

/// What it's doing now, as a copy: matching on the lock itself would hold it, and
/// blocking() below would then wait for it forever.
pub fn state() -> State {
    *STATE.lock().unwrap()
}
/// The kill switch is in force (blocking, or ready to block the moment the VPN drops).
pub fn active() -> bool {
    *STATE.lock().unwrap() == State::Active
}
/// The kill switch is keeping the internet out right now: in force with no VPN.
pub fn blocking() -> bool {
    matches!(state(), State::Active | State::Kept) && !VPN_UP.load(Relaxed)
}
/// The apps on the blocked list really are blocked now.
pub fn apps_blocked() -> bool {
    APPS_BLOCKED.load(Relaxed)
}
/// The block will stay when the widget closes now.
pub fn stays_on_exit() -> bool {
    active() && CONFIG.lock().unwrap().ks_keep
}
/// Look again now (the allowed apps changed).
pub fn wake() {
    *WAKE.0.lock().unwrap() = true;
    WAKE.1.notify_all();
}

/// The alert's "Allow internet" button: lifts the block until the VPN is back.
pub fn allow_anyway() {
    PAUSED.store(true, Relaxed);
    wake();
}

/// The island's shield was clicked: ask first, on a card with the button that does it.
pub fn confirm() {
    let on = CONFIG.lock().unwrap().kill_switch || kept();
    let al = if on {
        Alert {
            title: "Turn off kill switch?".into(),
            text: "Apps can go online without the VPN.".into(),
            color: SLOW,
            button: Some("Turn off"),
            sticky: true, lasting: false,
            step: 0,
            app: None,
        }
    } else {
        let text = if !apps::exact() {
            "Restarts as admin. Only the VPN goes online."
        } else if VPN_NAME.lock().unwrap().is_none() {
            "No VPN now, so the internet stops."
        } else {
            "Only the VPN goes online."
        };
        Alert { title: "Turn on kill switch?".into(), text: text.into(), color: SLOW, button: Some("Turn on"), sticky: true, lasting: false, step: 0, app: None }
    };
    push_alert(al);
}

/// Switches the kill switch on or off (saved). On needs administrator: a normal copy
/// restarts as administrator (Windows asks first); said no, it stays off.
pub fn set(on: bool) {
    // A block left by an earlier copy: only an administrator can lift it. Said no, it stays on.
    if !on && !lift_kept() {
        return;
    }
    let mut cfg = CONFIG.lock().unwrap().clone();
    cfg.kill_switch = on;
    *CONFIG.lock().unwrap() = cfg.clone();
    save_config(&cfg);
    settings::sync_kill_switch();
    if on && !apps::exact() && !apps::restart_as_admin() {
        cfg.kill_switch = false;
        *CONFIG.lock().unwrap() = cfg.clone();
        save_config(&cfg);
        settings::sync_kill_switch();
    }
    wake();
}

// ---- The block that stays when the widget closes ----
fn note_path() -> std::path::PathBuf {
    files::path("pingisland-block.txt")
}
/// When the PC started (seconds since 1970).
fn boot_time() -> u64 {
    outage::now().saturating_sub(unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() } / 1000)
}
/// There are filters that stay, as far as the note says. One from before the PC last
/// started doesn't count: the restart cleared them.
pub fn kept() -> bool {
    std::fs::read_to_string(note_path())
        .ok()
        .and_then(|t| t.lines().next()?.trim().parse::<u64>().ok())
        .is_some_and(|boot| boot.abs_diff(boot_time()) < 120)
}
fn write_note() -> bool {
    let text = format!(
        "{}\r\nPing Island's kill switch is on and set to keep blocking when the widget closes.\r\nTo get the internet back: open Ping Island and turn the kill switch off, or restart the PC.\r\n",
        boot_time()
    );
    std::fs::write(note_path(), text).is_ok()
}

/// Turning off in a normal copy while an earlier copy's block is still there: lift it
/// as administrator (Windows asks). True when there's nothing left in the way.
pub fn lift_kept() -> bool {
    // As administrator the loop does it.
    apps::exact() || !kept() || signin::helper("--unblock")
}

/// Removes the filters that stay, whoever made them (needs administrator).
pub fn remove_kept() -> bool {
    unsafe {
        let mut engine: HANDLE = null_mut();
        if FwpmEngineOpen0(null(), RPC_C_AUTHN_WINNT, null(), null(), &mut engine) != 0 {
            return false;
        }
        let mut ok = false;
        if let Some(ids) = kept_filters(engine) {
            if FwpmTransactionBegin0(engine, 0) == 0 {
                ok = ids.iter().all(|&id| FwpmFilterDeleteById0(engine, id) == 0);
                if ok {
                    FwpmSubLayerDeleteByKey0(engine, &SUBLAYER_KEPT); // not there is fine too
                    ok = FwpmTransactionCommit0(engine) == 0;
                } else {
                    FwpmTransactionAbort0(engine);
                }
            }
        }
        FwpmEngineClose0(engine);
        if ok {
            let _ = std::fs::remove_file(note_path());
        }
        ok
    }
}

/// The ids of all filters in the group that stays.
unsafe fn kept_filters(engine: HANDLE) -> Option<Vec<u64>> {
    const BATCH: u32 = 256;
    let mut handle: HANDLE = null_mut();
    if FwpmFilterCreateEnumHandle0(engine, null(), &mut handle) != 0 {
        return None;
    }
    let mut ids = Some(Vec::new());
    loop {
        let mut list: *mut *mut FWPM_FILTER0 = null_mut();
        let mut n = 0u32;
        if FwpmFilterEnum0(engine, handle, BATCH, &mut list, &mut n) != 0 {
            ids = None;
            break;
        }
        for i in 0..n as usize {
            let f = &**list.add(i);
            if same(&f.subLayerKey, &SUBLAYER_KEPT) {
                ids.as_mut().unwrap().push(f.filterId);
            }
        }
        if !list.is_null() {
            FwpmFreeMemory0(&mut list as *mut _ as *mut *mut c_void);
        }
        if n < BATCH {
            break;
        }
    }
    FwpmFilterDestroyEnumHandle0(engine, handle);
    ids
}

fn same(a: &GUID, b: &GUID) -> bool {
    (a.data1, a.data2, a.data3, a.data4) == (b.data1, b.data2, b.data3, b.data4)
}

/// Waits for the next check, or less if something asked to look again.
fn nap(ms: u64) {
    let asked = WAKE.0.lock().unwrap();
    let (mut asked, _) = WAKE.1.wait_timeout_while(asked, Duration::from_millis(ms), |asked| !*asked).unwrap();
    *asked = false;
}

fn blocked_alert() {
    push_alert(Alert {
        title: "Internet blocked".into(),
        text: "The VPN dropped. Kill switch is on.".into(),
        color: BAD,
        button: Some("Allow internet"),
        sticky: true, lasting: false,
            step: 0,
            app: None,
    });
}

/// What the filters were last built from; rebuilt when it changes.
#[derive(PartialEq, Default)]
struct Plan {
    limit: bool,            // the kill switch: block everything outside the VPN
    keep: bool,             // ... with filters that stay when the widget closes
    vpn: Option<u64>,       // the VPN adapter (LUID); the last one seen while it's down
    servers: Vec<IpAddr>,   // the VPN's servers
    apps: Vec<String>,      // programs let through: the VPN app's, and the ones the user allowed
    blocked: Vec<String>,   // programs that never get online
}

/// Our open session with the filter engine, and the filters made in it.
struct Engine {
    handle: HANDLE,
    ids: Vec<u64>,
    keep: bool,
}

impl Engine {
    unsafe fn open(keep: bool) -> Option<Engine> {
        let mut session: FWPM_SESSION0 = zeroed();
        if !keep {
            session.flags = FWPM_SESSION_FLAG_DYNAMIC; // removed when the widget closes
        }
        let mut handle: HANDLE = null_mut();
        if FwpmEngineOpen0(null(), RPC_C_AUTHN_WINNT, null(), &session, &mut handle) != 0 {
            return None;
        }
        let mut name = wide("Ping Island kill switch");
        let mut sub: FWPM_SUBLAYER0 = zeroed();
        sub.subLayerKey = group(keep);
        sub.displayData.name = name.as_mut_ptr();
        sub.weight = 0xFFFF; // looked at first
        let r = FwpmSubLayerAdd0(handle, &sub, null_mut());
        // Filters an earlier copy left are taken over: the first rebuild replaces them.
        let ids = if keep { kept_filters(handle) } else { Some(Vec::new()) };
        match ids {
            Some(ids) if r == 0 || r == ALREADY_EXISTS => Some(Engine { handle, ids, keep }),
            _ => {
                FwpmEngineClose0(handle);
                None
            }
        }
    }
    /// Closes the session; the filters go with it, except the ones that stay.
    unsafe fn close(self) {
        FwpmEngineClose0(self.handle);
    }
}

fn group(keep: bool) -> GUID {
    if keep { SUBLAYER_KEPT } else { SUBLAYER }
}

/// Puts `plan` in force. Going between filters that stay and ones that don't, the new
/// ones are in place before the old ones go.
unsafe fn enforce(engine: &mut Option<Engine>, plan: &Plan) -> bool {
    if let Some(e) = engine.as_mut().filter(|e| e.keep == plan.keep) {
        return rebuild(e, plan);
    }
    let Some(mut new) = Engine::open(plan.keep) else { return false };
    if !rebuild(&mut new, plan) {
        new.close();
        return false;
    }
    if let Some(old) = engine.replace(new) {
        old.close();
    }
    true
}

pub fn killswitch_loop() {
    let mut engine: Option<Engine> = None;
    let mut plan = Plan::default();
    let mut programs: HashSet<String> = HashSet::new();
    let mut known = Known::load();
    let mut round = 0u32;
    let mut last_vpn = None;
    let mut check_kept = true; // look once for filters an earlier copy left, note or no note
    loop {
        let (want, keep, needle, allowed, blocked) = {
            let c = CONFIG.lock().unwrap();
            (c.kill_switch, c.ks_keep, c.vpn_match.trim().to_lowercase(), c.ks_allow.clone(), c.ks_block.clone())
        };
        // (Off, a shared look at the adapters will do. On, it always looks for itself.)
        let vpn = vpn_luid(&needle, want);
        let was_up = VPN_UP.swap(vpn.is_some(), Relaxed);
        if vpn.is_some() {
            last_vpn = vpn;
            PAUSED.store(false, Relaxed); // the VPN is back: the pause is over
        }
        // Get to know the VPN while it's up, whether or not the kill switch is on yet.
        if vpn.is_some() && (!was_up || round % LEARN_EVERY == 0) {
            learn(&mut known);
        }
        round = round.wrapping_add(1);
        if !apps::exact() {
            *STATE.lock().unwrap() = match (kept(), want) {
                (true, _) => State::Kept,
                (false, true) => State::NeedsAdmin,
                (false, false) => State::Off,
            };
            nap(if want || state() == State::Kept { CHECK_MS } else { CHECK_OFF_MS });
            continue;
        }
        if !want {
            PAUSED.store(false, Relaxed);
        }
        let limit = want && !PAUSED.load(Relaxed);
        let idle = if want { State::Paused } else { State::Off };
        let was_active = active();
        if limit || !blocked.is_empty() {
            let mut next = Plan { limit, keep: limit && keep, blocked, ..Plan::default() };
            if limit {
                next.vpn = vpn.or(last_vpn);
                next.servers = vpn_servers();
                next.servers.extend(&known.servers);
                next.servers.extend(phonebook_servers());
                next.servers.sort();
                next.servers.dedup();
                next.apps = vpn_programs(&mut programs);
                next.apps.extend(known.apps.iter().cloned());
                next.apps.extend(allowed);
                next.apps.sort();
                next.apps.dedup();
            }
            if !limit {
                *STATE.lock().unwrap() = idle;
            }
            if engine.is_none() || next != plan {
                let ok = unsafe { enforce(&mut engine, &next) };
                *STATE.lock().unwrap() = match (limit, ok) {
                    (false, _) => idle,
                    (true, true) => State::Active,
                    (true, false) => State::Failed,
                };
                APPS_BLOCKED.store(ok && !next.blocked.is_empty(), Relaxed);
                if ok {
                    plan = next;
                }
            }
        } else {
            if let Some(e) = engine.take() {
                unsafe { e.close() };
                plan = Plan::default();
            }
            APPS_BLOCKED.store(false, Relaxed);
            *STATE.lock().unwrap() = idle;
        }
        // Filters that stay, but aren't wanted (any more): take them out. Tried again
        // each time round until it works. (Not while a new block couldn't be put in.)
        let failed = *STATE.lock().unwrap() == State::Failed;
        if engine.as_ref().is_some_and(|e| e.keep) {
            check_kept = true; // once it's no longer wanted, even if the note was deleted
        } else if !failed && (check_kept || kept()) {
            check_kept = !remove_kept();
        }
        // Tell what happened: the VPN dropped while the block holds, or came back.
        if active() && was_active {
            match (was_up, vpn.is_some()) {
                (true, false) => blocked_alert(),
                (false, true) => {
                    let name = VPN_NAME.lock().unwrap().as_ref().map(|v| v.name.clone()).unwrap_or_else(|| "The VPN".into());
                    alert(format!("{name} is back"), "Internet works again, through the VPN.".into(), GOOD);
                }
                _ => {}
            }
        }
        nap(if want || engine.is_some() { CHECK_MS } else { CHECK_OFF_MS });
    }
}

/// Replaces our filters with ones for `plan`, all at once (in one transaction, so
/// there's never a moment with no block in place, nor one with only half the
/// exceptions).
unsafe fn rebuild(e: &mut Engine, plan: &Plan) -> bool {
    let (engine, ids, group) = (&e.handle, &mut e.ids, group(e.keep));
    // The note goes first: a block must never be there without it.
    if e.keep && !write_note() {
        return false;
    }
    if FwpmTransactionBegin0(*engine, 0) != 0 {
        return false;
    }
    for &id in ids.iter() {
        FwpmFilterDeleteById0(*engine, id);
    }
    let mut new_ids = Vec::new();
    let mut ok = true;
    let mut add = |layer: GUID, weight: u8, action: u32, conds: &mut [FWPM_FILTER_CONDITION0]| {
        if ok {
            match add_filter(*engine, group, layer, weight, action, conds) {
                Some(id) => new_ids.push(id),
                None => ok = false,
            }
        }
    };
    let layers = LAYERS_V4.iter().map(|&l| (l, true)).chain(LAYERS_V6.iter().map(|&l| (l, false)));
    for (layer, v4) in layers {
        // This PC talking to itself.
        let mut c = [cond_flags(FWP_CONDITION_FLAG_IS_LOOPBACK)];
        add(layer, 15, FWP_ACTION_PERMIT, &mut c);
        // The apps that never get online: above every permit but the one above.
        for path in &plan.blocked {
            with_app(path, |c| add(layer, 14, FWP_ACTION_BLOCK, c));
        }
        if !plan.limit {
            continue;
        }
        // Everything else: blocked (lowest weight, so any permit below wins).
        add(layer, 0, FWP_ACTION_BLOCK, &mut []);
        // The VPN tunnel.
        if let Some(luid) = plan.vpn {
            let mut luid = luid;
            let mut c = [FWPM_FILTER_CONDITION0 {
                fieldKey: FWPM_CONDITION_IP_LOCAL_INTERFACE,
                matchType: FWP_MATCH_EQUAL,
                conditionValue: FWP_CONDITION_VALUE0 { r#type: FWP_UINT64, Anonymous: FWP_CONDITION_VALUE0_0 { uint64: &mut luid } },
            }];
            add(layer, 13, FWP_ACTION_PERMIT, &mut c);
        }
        // The VPN app's programs (so it can reconnect), and the ones the user allowed.
        for path in &plan.apps {
            with_app(path, |c| add(layer, 12, FWP_ACTION_PERMIT, c));
        }
        // The local network, and the VPN's servers (the tunnel runs over those).
        if v4 {
            let servers = plan.servers.iter().filter_map(|ip| match ip {
                IpAddr::V4(a) => Some((u32::from(*a), 32)),
                _ => None,
            });
            for (addr, bits) in NEARBY_V4.iter().copied().chain(servers) {
                let mut m = FWP_V4_ADDR_AND_MASK { addr, mask: if bits == 0 { 0 } else { u32::MAX << (32 - bits) } };
                let mut c = [FWPM_FILTER_CONDITION0 {
                    fieldKey: FWPM_CONDITION_IP_REMOTE_ADDRESS,
                    matchType: FWP_MATCH_EQUAL,
                    conditionValue: FWP_CONDITION_VALUE0 { r#type: FWP_V4_ADDR_MASK, Anonymous: FWP_CONDITION_VALUE0_0 { v4AddrMask: &mut m } },
                }];
                add(layer, 11, FWP_ACTION_PERMIT, &mut c);
            }
        } else {
            let servers = plan.servers.iter().filter_map(|ip| match ip {
                IpAddr::V6(a) => Some((u128::from(*a), 128)),
                _ => None,
            });
            for (addr, bits) in NEARBY_V6.iter().copied().chain(servers) {
                let mut m = FWP_V6_ADDR_AND_MASK { addr: addr.to_be_bytes(), prefixLength: bits };
                let mut c = [FWPM_FILTER_CONDITION0 {
                    fieldKey: FWPM_CONDITION_IP_REMOTE_ADDRESS,
                    matchType: FWP_MATCH_EQUAL,
                    conditionValue: FWP_CONDITION_VALUE0 { r#type: FWP_V6_ADDR_MASK, Anonymous: FWP_CONDITION_VALUE0_0 { v6AddrMask: &mut m } },
                }];
                add(layer, 11, FWP_ACTION_PERMIT, &mut c);
            }
        }
    }
    if ok && FwpmTransactionCommit0(*engine) == 0 {
        *ids = new_ids;
        true
    } else {
        // Something was refused: undo it all, so the old filters (if any) stay as they were.
        FwpmTransactionAbort0(*engine);
        false
    }
}

/// Calls `f` with the condition "this program"; not at all if its file is gone.
unsafe fn with_app(path: &str, mut f: impl FnMut(&mut [FWPM_FILTER_CONDITION0])) {
    let mut blob: *mut FWP_BYTE_BLOB = null_mut();
    if FwpmGetAppIdFromFileName0(wide(path).as_ptr(), &mut blob) != 0 || blob.is_null() {
        return;
    }
    f(&mut [FWPM_FILTER_CONDITION0 {
        fieldKey: FWPM_CONDITION_ALE_APP_ID,
        matchType: FWP_MATCH_EQUAL,
        conditionValue: FWP_CONDITION_VALUE0 { r#type: FWP_BYTE_BLOB_TYPE, Anonymous: FWP_CONDITION_VALUE0_0 { byteBlob: blob } },
    }]);
    FwpmFreeMemory0(&mut blob as *mut _ as *mut *mut c_void);
}

unsafe fn add_filter(engine: HANDLE, group: GUID, layer: GUID, weight: u8, action: u32, conds: &mut [FWPM_FILTER_CONDITION0]) -> Option<u64> {
    let mut name = wide("Ping Island kill switch");
    let mut f: FWPM_FILTER0 = zeroed();
    f.displayData.name = name.as_mut_ptr();
    f.layerKey = layer;
    f.subLayerKey = group;
    f.weight = FWP_VALUE0 { r#type: FWP_UINT8, Anonymous: FWP_VALUE0_0 { uint8: weight } };
    f.numFilterConditions = conds.len() as u32;
    f.filterCondition = if conds.is_empty() { null_mut() } else { conds.as_mut_ptr() };
    f.action.r#type = action;
    let mut id = 0u64;
    (FwpmFilterAdd0(engine, &f, null_mut(), &mut id) == 0).then_some(id)
}

fn cond_flags(flags: u32) -> FWPM_FILTER_CONDITION0 {
    FWPM_FILTER_CONDITION0 {
        fieldKey: FWPM_CONDITION_FLAGS,
        matchType: FWP_MATCH_FLAGS_ALL_SET,
        conditionValue: FWP_CONDITION_VALUE0 { r#type: FWP_UINT32, Anonymous: FWP_CONDITION_VALUE0_0 { uint32: flags } },
    }
}

/// The VPN adapter's LUID, while it's up.
fn vpn_luid(needle: &str, fresh: bool) -> Option<u64> {
    net::adapters(fresh).up().find(|a| unsafe { vpn_hit(a, needle) }).map(|a| unsafe { a.Luid.Value })
}

/// The VPN's servers: internet addresses with a route of their own, which VPN apps
/// add so the tunnel keeps going over Wi-Fi. Sorted, so a plan compares equal.
fn vpn_servers() -> Vec<IpAddr> {
    let mut list: Vec<IpAddr> = leak::host_routes().into_iter().filter(|ip| !leak::nearby(ip)).collect();
    list.sort();
    list
}

/// The VPN app's programs, by name: the running ones, and for one under Program Files
/// everything next to it (its helpers and service). Seen once, it stays in for this run,
/// so the app can still reconnect after it restarts. Sorted, so a plan compares equal.
fn vpn_programs(seen: &mut HashSet<String>) -> Vec<String> {
    seen.extend(running_programs().into_iter().filter(|p| leak::is_vpn_app(p)));
    let mut list: Vec<String> = seen.iter().cloned().collect();
    let dirs: HashSet<&std::path::Path> = seen.iter().filter(|p| own_folder(p)).filter_map(|p| std::path::Path::new(p).parent()).collect();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        list.extend(
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe")))
                .map(|p| p.to_string_lossy().into_owned()),
        );
    }
    list.sort();
    list.dedup();
    list
}

/// In an app's own folder under Program Files. Anywhere else (Downloads, say) the
/// programs next to it may have nothing to do with the VPN.
fn own_folder(path: &str) -> bool {
    let low = path.to_lowercase();
    ["\\program files\\", "\\program files (x86)\\"].iter().any(|d| low.split_once(d).is_some_and(|(_, rest)| rest.contains('\\')))
}

// ---- Getting to know the VPN ----
/// The servers and programs of the VPNs used so far, so that any VPN can reconnect
/// through the block, whatever it's called. Kept in pingisland-known-vpn.txt.
#[derive(Default)]
struct Known {
    servers: Vec<IpAddr>, // latest first
    apps: Vec<String>,
}

impl Known {
    fn path() -> std::path::PathBuf {
        files::path("pingisland-known-vpn.txt")
    }
    fn load() -> Known {
        Known::parse(&std::fs::read_to_string(Known::path()).unwrap_or_default())
    }
    fn parse(text: &str) -> Known {
        let mut k = Known::default();
        for (what, v) in text.lines().filter_map(|l| l.split_once('=')) {
            match what {
                "server" => k.servers.extend(v.parse::<IpAddr>().ok()),
                "app" => k.apps.push(v.into()),
                _ => {}
            }
        }
        k
    }
    fn text(&self) -> String {
        let servers = self.servers.iter().map(|s| format!("server={s}\n"));
        servers.chain(self.apps.iter().map(|a| format!("app={a}\n"))).collect()
    }
    /// Adds what's in use now; true if any of it is new.
    fn add(&mut self, servers: Vec<IpAddr>, apps: Vec<String>) -> bool {
        let mut new = false;
        for s in servers {
            let was = self.servers.iter().position(|k| *k == s);
            new |= was.is_none();
            if let Some(i) = was {
                self.servers.remove(i);
            }
            self.servers.insert(0, s);
        }
        self.servers.truncate(SERVERS_MAX);
        for a in apps {
            if !self.apps.iter().any(|k| k.eq_ignore_ascii_case(&a)) {
                self.apps.push(a);
                new = true;
            }
        }
        new
    }
}

/// The VPN is up: note its servers (addresses with a route of their own) and the
/// programs connected to them. Windows' own programs are left out: they serve the
/// built-in VPN but everything else too, and that VPN gets by with its server alone.
fn learn(known: &mut Known) {
    let servers = vpn_servers();
    if servers.is_empty() {
        return;
    }
    let mut pids: Vec<u32> = apps::connections().iter().filter(|c| servers.contains(&leak::ends(c).1)).map(|c| c.pid).collect();
    pids.sort();
    pids.dedup();
    let me = std::process::id();
    let found = pids.into_iter().filter(|&p| p != me).filter_map(|p| unsafe { apps::exe_path(p) });
    let found = found.filter(|p| !p.to_lowercase().contains("\\windows\\")).collect();
    if known.add(servers, found) {
        let _ = std::fs::write(Known::path(), known.text());
    }
}

/// Servers of the VPNs set up in Windows itself, where they're given as an address.
/// (One given by name is learned the first time it connects.)
fn phonebook_servers() -> Vec<IpAddr> {
    ["APPDATA", "ProgramData"]
        .iter()
        .filter_map(|v| std::env::var_os(v))
        .filter_map(|d| std::fs::read(std::path::Path::new(&d).join("Microsoft\\Network\\Connections\\Pbk\\rasphone.pbk")).ok())
        .flat_map(|b| phonebook(&String::from_utf8_lossy(&b)))
        .collect()
}
fn phonebook(text: &str) -> Vec<IpAddr> {
    text.lines().filter_map(|l| l.trim().strip_prefix("PhoneNumber=")?.trim().parse().ok()).collect()
}
/// The files of all running programs Windows lets us see.
fn running_programs() -> Vec<String> {
    use windows_sys::Win32::System::ProcessStatus::EnumProcesses;
    let mut pids = vec![0u32; 4096];
    let mut bytes = 0u32;
    if unsafe { EnumProcesses(pids.as_mut_ptr(), (pids.len() * 4) as u32, &mut bytes) } == 0 {
        return Vec::new();
    }
    pids.truncate(bytes as usize / 4);
    pids.into_iter().filter_map(|pid| unsafe { apps::exe_path(pid) }).collect()
}

/// For settings.
pub fn status_text() -> &'static str {
    match state() {
        State::Off => "Off: apps aren't protected",
        State::NeedsAdmin => "Needs admin: switch off and on",
        State::Failed => "Windows refused the block",
        State::Active if !VPN_UP.load(Relaxed) => "Blocking: no VPN now",
        State::Active => "On: only the VPN goes online",
        State::Paused => "Paused until VPN is back",
        State::Kept => "On since before it closed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wake_ends_the_nap() {
        let start = Instant::now();
        let other = std::thread::spawn(|| nap(20_000));
        std::thread::sleep(Duration::from_millis(100));
        wake();
        other.join().unwrap();
        assert!(start.elapsed().as_secs() < 5);
        wake(); // asked before the nap: it isn't lost
        nap(20_000);
        assert!(start.elapsed().as_secs() < 5);
        nap(50); // and counts only once
        assert!(start.elapsed().as_millis() >= 150);
    }

    #[test]
    fn vpn_apps_by_name() {
        for p in ["C:\\Program Files\\NordVPN\\NordVPN.exe", "C:\\Program Files\\Mullvad\\x.exe", "D:\\CyberGhost 8\\Dashboard.exe", "C:\\Program Files\\WireGuard\\wireguard.exe"] {
            assert!(leak::is_vpn_app(p), "{p}");
        }
        for p in ["C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe", "C:\\Games\\Clash Royale\\game.exe", "C:\\Windows\\System32\\svchost.exe"] {
            assert!(!leak::is_vpn_app(p), "{p}");
        }
    }

    #[test]
    fn neighbours_only_in_an_apps_own_folder() {
        assert!(own_folder("C:\\Program Files\\Windscribe\\Windscribe.exe"));
        assert!(!own_folder("C:\\Program Files\\vpn.exe"));
        assert!(!own_folder("C:\\Users\\me\\Downloads\\vpn-portable.exe"));
    }

    #[test]
    fn learned_vpns() {
        let ip = |n: u8| IpAddr::from([203, 0, 113, n]);
        let mut k = Known::default();
        assert!(k.add(vec![ip(1)], vec!["C:\\X\\tunnel.exe".into()]));
        assert!(!k.add(vec![ip(1)], vec!["c:\\x\\Tunnel.exe".into()]));
        for n in 2..40 {
            k.add(vec![ip(n)], vec![]);
        }
        assert_eq!((k.servers.len(), k.servers[0]), (SERVERS_MAX, ip(39)));
        let back = Known::parse(&k.text());
        assert_eq!((back.servers, back.apps), (k.servers, k.apps));
    }

    #[test]
    fn windows_phonebook() {
        let t = "[Work]\r\nPhoneNumber=203.0.113.7\r\nAreaCode=\r\n[Home]\r\nPhoneNumber=vpn.example.com\r\n";
        assert_eq!(phonebook(t), vec![IpAddr::from([203, 0, 113, 7])]);
    }
}
