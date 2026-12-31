// Speed test against Cloudflare's speed test servers (speed.cloudflare.com):
// idle ping, then about 8 s of download and 8 s of upload over a few parallel
// connections, with the ping measured again while the line is busy.
// Results are kept in pingisland-speed.txt.

use super::*;
use windows_sys::Win32::NetworkManagement::IpHelper::IcmpCloseHandle;
use windows_sys::Win32::Networking::WinHttp::{WinHttpQueryHeaders, WinHttpWriteData, WINHTTP_QUERY_CUSTOM};
use windows_sys::Win32::System::SystemInformation::GetLocalTime;

// ---- Tuning ----
const HOST: &str = "speed.cloudflare.com";
const FULL_S: f64 = 8.0; // length of the download and of the upload part: Full ...
const QUICK_S: f64 = 4.0; // ... and Quick
const WARMUP_S: f64 = 1.5; // the first part of each is left out (connections speeding up): Full ...
const QUICK_WARMUP_S: f64 = 1.0; // ... and Quick

/// Seconds each part (download, upload) runs: Quick or Full.
pub fn phase_s(quick: bool) -> f64 {
    if quick { QUICK_S } else { FULL_S }
}
const STREAMS: usize = 4; // parallel connections in Multi mode (Single uses one)
const DOWN_REQUEST_BYTES: u64 = 25_000_000; // asked for per download request
const UP_REQUEST_BYTES: u32 = 8_000_000; // sent per upload request
const CHUNK: usize = 64 * 1024;
const LOADED_PROBE_MS: u64 = 300; // ping under load: one probe this often
const FRAME_MS: u64 = 66; // how often the island is redrawn during a test
const KEEP: usize = 30; // results kept in the file
const IDLE_PROBES: usize = 11; // idle ping / jitter: requests (the first only sets up the connection)
const LOSS_EVERY_MS: u64 = 250; // packet loss: one ping packet this often ...
const LOSS_TIMEOUT_MS: u32 = 1500; // ... counted lost after this long

#[derive(Clone, Copy, PartialEq)]
pub enum Phase {
    Ready, // screen open, waiting for Start
    Ping,
    Download,
    Upload,
    Done,
    Stopped, // Stop pressed: what was measured so far stays on screen (not saved)
    Failed,
}

/// What the island shows before, during and after a test.
#[derive(Clone)]
pub struct Live {
    pub phase: Phase,
    pub phase_start: Instant,
    pub idle_ms: Option<f64>,
    pub jitter_ms: Option<f64>,
    pub sent: u32, // ping packets sent to the server during the test ...
    pub lost: u32, // ... and how many got no reply
    pub down: Option<f64>, // final speeds, bits per second
    pub up: Option<f64>,
    pub now_bps: f64, // live speed of the running part
    pub load_down_ms: Option<f64>,
    pub load_up_ms: Option<f64>,
    pub server: String, // "London", or the airport code when the city isn't known
    pub vpn: String,    // VPN name, or empty
    pub error: String,
    pub single: bool, // one connection instead of several (like a single download)
    pub quick: bool,  // shorter parts (Quick) instead of the full length
}

impl Live {
    /// Packet loss in %, once enough packets went out (none answered at all = pings
    /// are blocked on the way, which says nothing about loss).
    pub fn loss(&self) -> Option<f64> {
        (self.sent >= 5 && self.lost < self.sent).then(|| self.lost as f64 * 100.0 / self.sent as f64)
    }
}

/// One saved result.
#[derive(Clone)]
pub struct Entry {
    pub when: String, // local time, "2026-12-24 08:31"
    pub down: f64,
    pub up: f64,
    pub idle_ms: f64,
    pub load_down_ms: Option<f64>,
    pub load_up_ms: Option<f64>,
    pub server: String,
    pub vpn: String,
    pub jitter_ms: Option<f64>,
    pub loss: Option<f64>,
    pub single: bool,
    pub quick: bool,
}

static RUNNING: AtomicBool = AtomicBool::new(false);
static SCREEN: AtomicBool = AtomicBool::new(false); // the island shows the speed test screen
static CANCEL: AtomicBool = AtomicBool::new(false);
static BYTES: AtomicU64 = AtomicU64::new(0);
static ENDED: Mutex<Option<Instant>> = Mutex::new(None);
pub static LIVE: Mutex<Option<Live>> = Mutex::new(None);
pub static RESULTS: Mutex<Vec<Entry>> = Mutex::new(Vec::new()); // newest first

pub fn running() -> bool {
    RUNNING.load(Relaxed)
}
/// The island shows the speed test screen.
pub fn screen() -> bool {
    SCREEN.load(Relaxed)
}
/// Within `secs` of a test (or during one): the line was busy on purpose, so
/// slow pings and failed lookups then say nothing about the connection.
pub fn busy_within(secs: u64) -> bool {
    running() || ENDED.lock().unwrap().is_some_and(|t| t.elapsed().as_secs() < secs)
}

/// The gauge icon: show the speed test screen, ready to start (nothing runs yet).
pub fn open() {
    if running() {
        return;
    }
    let vpn = VPN_NAME.lock().unwrap().as_ref().map(|v| v.name.clone()).unwrap_or_default();
    // Read once: two config locks in one statement would wait on each other.
    let (single, quick) = { let c = CONFIG.lock().unwrap(); (c.speed_single, c.speed_quick) };
    *LIVE.lock().unwrap() = Some(Live {
        phase: Phase::Ready,
        phase_start: Instant::now(),
        idle_ms: None,
        jitter_ms: None,
        sent: 0,
        lost: 0,
        down: None,
        up: None,
        now_bps: 0.0,
        load_down_ms: None,
        load_up_ms: None,
        server: String::new(),
        vpn,
        error: String::new(),
        single,
        quick,
    });
    SCREEN.store(true, Relaxed);
    redraw();
}

/// The screen's main button: Start when ready, Stop while running, Cancel (back to
/// the island) once it's over.
pub fn press() {
    let phase = LIVE.lock().unwrap().as_ref().map(|l| l.phase);
    match phase {
        Some(Phase::Ready) => begin(),
        Some(_) if running() => {
            CANCEL.store(true, Relaxed);
            abort_requests();
        }
        _ => close(),
    }
    redraw();
}

/// Multi / Single, picked on the ready screen; remembered for next time.
pub fn set_single(single: bool) {
    if running() {
        return;
    }
    set(|l| l.single = single);
    let mut cfg = CONFIG.lock().unwrap().clone();
    if cfg.speed_single != single {
        cfg.speed_single = single;
        apply_config(cfg);
    }
    redraw();
}

/// Quick / Full, picked on the ready screen; remembered for next time.
pub fn set_quick(quick: bool) {
    if running() {
        return;
    }
    set(|l| l.quick = quick);
    let mut cfg = CONFIG.lock().unwrap().clone();
    if cfg.speed_quick != quick {
        cfg.speed_quick = quick;
        apply_config(cfg);
    }
    redraw();
}

/// "Quick" / "Full"
pub fn length_name(quick: bool) -> &'static str {
    if quick { "Quick" } else { "Full" }
}

/// "Multi" / "Single"
pub fn mode_name(single: bool) -> &'static str {
    if single { "Single" } else { "Multi" }
}

/// Back to the island without testing.
pub fn close() {
    if running() {
        CANCEL.store(true, Relaxed);
        abort_requests();
    }
    SCREEN.store(false, Relaxed);
    redraw();
}

fn begin() {
    if RUNNING.swap(true, Relaxed) {
        return;
    }
    CANCEL.store(false, Relaxed);
    ABORTING.store(false, Relaxed);
    set(|l| {
        l.phase = Phase::Ping;
        l.phase_start = Instant::now();
    });
    std::thread::spawn(|| {
        let result = measure();
        let stopped = CANCEL.load(Relaxed);
        if let Some(l) = LIVE.lock().unwrap().as_mut() {
            match result {
                _ if stopped => l.phase = Phase::Stopped,
                Ok(()) => {
                    l.phase = Phase::Done;
                    save_result(l);
                }
                Err(e) => {
                    l.phase = Phase::Failed;
                    l.error = e;
                }
            }
        }
        *ENDED.lock().unwrap() = Some(Instant::now());
        RUNNING.store(false, Relaxed);
        redraw();
        unsafe { PostMessageW(MAIN_HWND.load(Relaxed) as HWND, WM_APP_UPDATE, 0, 0) }; // settings, tray
    });
}

fn redraw() {
    unsafe { PostMessageW(MAIN_HWND.load(Relaxed) as HWND, WM_APP_SPEED, 0, 0) };
}

fn set(f: impl FnOnce(&mut Live)) {
    if let Some(l) = LIVE.lock().unwrap().as_mut() {
        f(l);
    }
}

// ---- Measuring ----
fn measure() -> Result<(), String> {
    let done = AtomicBool::new(false);
    std::thread::scope(|s| {
        // Packet loss: real ping packets to the test server all through the test.
        s.spawn(|| {
            let Some(ip) = resolve(HOST) else { return };
            let ip = ip.to_string();
            let icmp = unsafe { IcmpCreateFile() };
            if icmp == INVALID_HANDLE_VALUE {
                return;
            }
            while !done.load(Relaxed) {
                let t = Instant::now();
                let ms = ping_once(icmp, &ip, LOSS_TIMEOUT_MS);
                if done.load(Relaxed) {
                    break; // a ping cut short by the end of the test doesn't count
                }
                set(|l| {
                    l.sent += 1;
                    l.lost += (ms < 0) as u32;
                });
                std::thread::sleep(Duration::from_millis(LOSS_EVERY_MS).saturating_sub(t.elapsed()));
            }
            unsafe { IcmpCloseHandle(icmp) };
        });
        let result = measure_speeds();
        done.store(true, Relaxed);
        result
    })
}

fn measure_speeds() -> Result<(), String> {
    // Idle ping and jitter: tiny requests on one kept-open connection (the first also sets it up).
    let probe = Http::open().ok_or("Can't reach the test server")?;
    let mut pings = Vec::new();
    for i in 0..IDLE_PROBES {
        if CANCEL.load(Relaxed) {
            return Ok(());
        }
        let want_server = i == 0 || pings.is_empty();
        if let Some((ms, ray)) = probe.ping(want_server) {
            if let Some(code) = ray {
                set(|l| l.server = city(&code));
            }
            if i > 0 {
                pings.push(ms);
            }
        }
    }
    // Jitter: the average change between one ping and the next.
    let jitter = (pings.len() >= 2).then(|| pings.windows(2).map(|p| (p[1] - p[0]).abs()).sum::<f64>() / (pings.len() - 1) as f64);
    let idle = median(&mut pings).ok_or("Can't reach the test server")?;
    set(|l| {
        l.idle_ms = Some(idle);
        l.jitter_ms = jitter;
    });

    let down = run_phase(Phase::Download)?;
    set(|l| {
        l.down = Some(down.0);
        l.load_down_ms = down.1;
    });
    if CANCEL.load(Relaxed) {
        return Ok(());
    }
    let up = run_phase(Phase::Upload)?;
    set(|l| {
        l.up = Some(up.0);
        l.load_up_ms = up.1;
    });
    Ok(())
}
/// One part of the test: (speed in bits/s, median ping while it ran).
fn run_phase(phase: Phase) -> Result<(f64, Option<f64>), String> {
    set(|l| {
        l.phase = phase;
        l.phase_start = Instant::now();
        l.now_bps = 0.0;
    });
    BYTES.store(0, Relaxed);
    ABORTING.store(false, Relaxed);
    let stop = AtomicBool::new(false);
    let loaded: Mutex<Vec<f64>> = Mutex::new(Vec::new());
    let start = Instant::now();
    let mut samples: Vec<(f64, u64)> = vec![(0.0, 0)];
    let mut warm: Option<(f64, u64)> = None;
    let streams = if LIVE.lock().unwrap().as_ref().is_some_and(|l| l.single) { 1 } else { STREAMS };
    let quick = LIVE.lock().unwrap().as_ref().is_some_and(|l| l.quick);
    let (length, warmup) = if quick { (QUICK_S, QUICK_WARMUP_S) } else { (FULL_S, WARMUP_S) };

    std::thread::scope(|s| {
        for _ in 0..streams {
            s.spawn(|| {
                if let Some(http) = Http::open() {
                    while !stop.load(Relaxed) {
                        let ok = if phase == Phase::Download { http.download(&stop) } else { http.upload(&stop) };
                        if !ok && !stop.load(Relaxed) {
                            std::thread::sleep(Duration::from_millis(200));
                        }
                    }
                }
            });
        }
        s.spawn(|| {
            if let Some(http) = Http::open() {
                while !stop.load(Relaxed) {
                    let t = Instant::now();
                    if let Some((ms, _)) = http.ping(false) {
                        if !stop.load(Relaxed) {
                            loaded.lock().unwrap().push(ms);
                        }
                    }
                    let wait = Duration::from_millis(LOADED_PROBE_MS).saturating_sub(t.elapsed());
                    std::thread::sleep(wait);
                }
            }
        });
        // Watch the byte count and show the live speed until the time is up.
        loop {
            std::thread::sleep(Duration::from_millis(FRAME_MS));
            let t = start.elapsed().as_secs_f64();
            let b = BYTES.load(Relaxed);
            samples.push((t, b));
            if warm.is_none() && t >= warmup {
                warm = Some((t, b));
            }
            // Live speed over the last second.
            let (t0, b0) = *samples.iter().rev().find(|(st, _)| t - st >= 1.0).unwrap_or(&samples[0]);
            if t > t0 {
                let bps = (b - b0) as f64 * 8.0 / (t - t0);
                set(|l| l.now_bps = bps);
            }
            redraw();
            if t >= length || CANCEL.load(Relaxed) {
                break;
            }
        }
        stop.store(true, Relaxed);
        // Requests still waiting on a slow line would hold the test here for seconds
        // (up to the 5 s timeouts): cut them off so the next part starts on time.
        abort_requests();
    });

    let (t_end, b_end) = *samples.last().unwrap();
    if b_end == 0 && !CANCEL.load(Relaxed) {
        return Err(if phase == Phase::Download { "The download didn't start".into() } else { "The upload didn't start".into() });
    }
    let (t0, b0) = warm.filter(|w| t_end - w.0 > 1.0).unwrap_or((0.0, 0));
    let bps = if t_end > t0 { (b_end - b0) as f64 * 8.0 / (t_end - t0) } else { 0.0 };
    let ping = median(&mut loaded.into_inner().unwrap());
    Ok((bps, ping))
}

fn median(v: &mut [f64]) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    Some(v[v.len() / 2])
}

// ---- Cutting requests off ----
// WinHTTP calls here block until data comes or a 5 s timeout. Closing a request's
// handle from another thread makes its blocked call return at once, so every
// request is listed while open: whoever takes it off the list closes it.
static OPEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());
static ABORTING: AtomicBool = AtomicBool::new(false); // no new requests until the next part starts

/// Lists a new request; false (and closed) when the part is already over.
unsafe fn track(req: *mut c_void) -> bool {
    let mut open = OPEN.lock().unwrap();
    if ABORTING.load(Relaxed) {
        WinHttpCloseHandle(req);
        return false;
    }
    open.push(req as usize);
    true
}

/// Done with a request: close it, unless it was already cut off (and closed).
unsafe fn finish(req: *mut c_void) {
    let mut open = OPEN.lock().unwrap();
    if let Some(i) = open.iter().position(|&r| r == req as usize) {
        open.swap_remove(i);
        WinHttpCloseHandle(req);
    }
}

/// Cuts off every open request (their blocked calls fail straight away).
fn abort_requests() {
    let mut open = OPEN.lock().unwrap();
    ABORTING.store(true, Relaxed);
    for req in open.drain(..) {
        unsafe { WinHttpCloseHandle(req as *mut c_void) };
    }
}

// ---- HTTPS ----
struct Http {
    session: *mut c_void,
    conn: *mut c_void,
}

impl Drop for Http {
    fn drop(&mut self) {
        unsafe {
            WinHttpCloseHandle(self.conn);
            WinHttpCloseHandle(self.session);
        }
    }
}

impl Http {
    fn open() -> Option<Http> {
        unsafe {
            let session = WinHttpOpen(wide("PingIsland").as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0);
            if session.is_null() {
                return None;
            }
            WinHttpSetTimeouts(session, 5000, 5000, 5000, 5000);
            let conn = WinHttpConnect(session, wide(HOST).as_ptr(), 443, 0);
            if conn.is_null() {
                WinHttpCloseHandle(session);
                return None;
            }
            Some(Http { session, conn })
        }
    }

    /// A new request, listed so it can be cut off; null if it can't be made (or the part is over).
    unsafe fn request(&self, verb: &str, path: &str) -> *mut c_void {
        let req = WinHttpOpenRequest(self.conn, wide(verb).as_ptr(), wide(path).as_ptr(), null(), null(), null(), WINHTTP_FLAG_SECURE);
        if req.is_null() || !track(req) {
            return null_mut();
        }
        req
    }

    /// Time for a tiny request on this (kept-open) connection, in ms;
    /// with `server`, also the server's code from the CF-RAY header ("…-LHR").
    fn ping(&self, server: bool) -> Option<(f64, Option<String>)> {
        unsafe {
            let req = self.request("GET", "/__down?bytes=0");
            if req.is_null() {
                return None;
            }
            let t = Instant::now();
            let ok = WinHttpSendRequest(req, null(), 0, null(), 0, 0, 0) != 0 && WinHttpReceiveResponse(req, null_mut()) != 0;
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            let mut ray = None;
            if ok {
                let mut buf = [0u8; 1];
                let mut n = 0u32;
                WinHttpReadData(req, buf.as_mut_ptr() as *mut c_void, 1, &mut n); // finish the (empty) body
                if server {
                    let mut text = [0u16; 128];
                    let mut len = (text.len() * 2) as u32;
                    let name = wide("CF-RAY");
                    if WinHttpQueryHeaders(req, WINHTTP_QUERY_CUSTOM, name.as_ptr(), text.as_mut_ptr() as *mut c_void, &mut len, null_mut()) != 0 {
                        let value = String::from_utf16_lossy(&text[..len as usize / 2]);
                        ray = value.rsplit('-').next().map(|c| c.trim().to_string()).filter(|c| !c.is_empty());
                    }
                }
            }
            finish(req);
            ok.then_some((ms, ray))
        }
    }

    /// One download request, counting bytes as they arrive. False if it failed.
    fn download(&self, stop: &AtomicBool) -> bool {
        unsafe {
            let req = self.request("GET", &format!("/__down?bytes={DOWN_REQUEST_BYTES}"));
            if req.is_null() {
                return false;
            }
            let ok = WinHttpSendRequest(req, null(), 0, null(), 0, 0, 0) != 0 && WinHttpReceiveResponse(req, null_mut()) != 0;
            if ok {
                let mut buf = vec![0u8; CHUNK];
                while !stop.load(Relaxed) {
                    let mut n = 0u32;
                    if WinHttpReadData(req, buf.as_mut_ptr() as *mut c_void, CHUNK as u32, &mut n) == 0 || n == 0 {
                        break;
                    }
                    BYTES.fetch_add(n as u64, Relaxed);
                }
            }
            finish(req);
            ok
        }
    }

    /// One upload request, counting bytes as they are sent. False if it failed.
    fn upload(&self, stop: &AtomicBool) -> bool {
        unsafe {
            let req = self.request("POST", "/__up");
            if req.is_null() {
                return false;
            }
            let headers = wide("Content-Type: application/octet-stream");
            let mut ok = WinHttpSendRequest(req, headers.as_ptr(), u32::MAX, null(), 0, UP_REQUEST_BYTES, 0) != 0;
            let buf = vec![0x55u8; CHUNK];
            let mut sent = 0u32;
            while ok && sent < UP_REQUEST_BYTES && !stop.load(Relaxed) {
                let n = (UP_REQUEST_BYTES - sent).min(CHUNK as u32);
                let mut written = 0u32;
                ok = WinHttpWriteData(req, buf.as_ptr() as *const c_void, n, &mut written) != 0;
                sent += written;
                BYTES.fetch_add(written as u64, Relaxed);
            }
            if ok && sent == UP_REQUEST_BYTES {
                WinHttpReceiveResponse(req, null_mut());
            }
            finish(req);
            ok
        }
    }
}

/// City for Cloudflare's airport code (common ones); the code itself otherwise.
fn city(code: &str) -> String {
    const CITIES: &[(&str, &str)] = &[
        ("LHR", "London"), ("MAN", "Manchester"), ("EDI", "Edinburgh"), ("DUB", "Dublin"), ("AMS", "Amsterdam"),
        ("FRA", "Frankfurt"), ("CDG", "Paris"), ("MRS", "Marseille"), ("MAD", "Madrid"), ("BCN", "Barcelona"),
        ("LIS", "Lisbon"), ("MXP", "Milan"), ("FCO", "Rome"), ("ZRH", "Zurich"), ("GVA", "Geneva"), ("VIE", "Vienna"),
        ("PRG", "Prague"), ("WAW", "Warsaw"), ("BER", "Berlin"), ("TXL", "Berlin"), ("HAM", "Hamburg"),
        ("DUS", "Düsseldorf"), ("MUC", "Munich"), ("CPH", "Copenhagen"), ("OSL", "Oslo"), ("ARN", "Stockholm"),
        ("HEL", "Helsinki"), ("BRU", "Brussels"), ("ATH", "Athens"), ("IST", "Istanbul"), ("OTP", "Bucharest"),
        ("SOF", "Sofia"), ("BUD", "Budapest"), ("KBP", "Kyiv"), ("EVN", "Yerevan"), ("TBS", "Tbilisi"), ("GYD", "Baku"),
        ("DXB", "Dubai"), ("AUH", "Abu Dhabi"), ("DOH", "Doha"), ("BAH", "Bahrain"), ("KWI", "Kuwait"),
        ("MCT", "Muscat"), ("RUH", "Riyadh"), ("JED", "Jeddah"), ("AMM", "Amman"), ("BEY", "Beirut"),
        ("TLV", "Tel Aviv"), ("CAI", "Cairo"), ("BGW", "Baghdad"), ("EBL", "Erbil"), ("ISU", "Sulaymaniyah"),
        ("KHI", "Karachi"), ("LHE", "Lahore"), ("ISB", "Islamabad"), ("BOM", "Mumbai"), ("DEL", "Delhi"),
        ("BLR", "Bangalore"), ("MAA", "Chennai"), ("CCU", "Kolkata"), ("HYD", "Hyderabad"), ("SIN", "Singapore"),
        ("KUL", "Kuala Lumpur"), ("BKK", "Bangkok"), ("HKG", "Hong Kong"), ("NRT", "Tokyo"), ("KIX", "Osaka"),
        ("ICN", "Seoul"), ("TPE", "Taipei"), ("MNL", "Manila"), ("CGK", "Jakarta"), ("SYD", "Sydney"),
        ("MEL", "Melbourne"), ("BNE", "Brisbane"), ("PER", "Perth"), ("AKL", "Auckland"), ("JNB", "Johannesburg"),
        ("CPT", "Cape Town"), ("LOS", "Lagos"), ("NBO", "Nairobi"), ("EWR", "Newark"), ("JFK", "New York"),
        ("IAD", "Ashburn"), ("ATL", "Atlanta"), ("ORD", "Chicago"), ("DFW", "Dallas"), ("IAH", "Houston"),
        ("DEN", "Denver"), ("LAX", "Los Angeles"), ("SJC", "San Jose"), ("SFO", "San Francisco"), ("SEA", "Seattle"),
        ("MIA", "Miami"), ("BOS", "Boston"), ("PHX", "Phoenix"), ("YYZ", "Toronto"), ("YUL", "Montreal"),
        ("YVR", "Vancouver"), ("GRU", "São Paulo"), ("GIG", "Rio de Janeiro"), ("EZE", "Buenos Aires"),
        ("SCL", "Santiago"), ("BOG", "Bogotá"), ("LIM", "Lima"), ("MEX", "Mexico City"),
    ];
    CITIES.iter().find(|(c, _)| *c == code).map_or_else(|| code.to_string(), |(_, name)| name.to_string())
}

// ---- Formatting ----
/// "94.3" / "943" / "0.8" (megabits per second, no unit)
pub fn mbps(bps: f64) -> String {
    let m = bps / 1e6;
    if m >= 100.0 { format!("{m:.0}") } else { format!("{m:.1}") }
}

/// "Today 8:31" or "Dec 24, 8:31"
pub fn when_text(when: &str) -> String {
    let parse = || -> Option<(u16, u16, u16, u16, u16)> {
        let (date, time) = when.split_once(' ')?;
        let mut d = date.split('-').map(|p| p.parse::<u16>().ok());
        let mut t = time.split(':').map(|p| p.parse::<u16>().ok());
        Some((d.next()??, d.next()??, d.next()??, t.next()??, t.next()??))
    };
    let Some((y, mo, d, h, mi)) = parse() else { return when.to_string() };
    let mut now = unsafe { zeroed::<SYSTEMTIME>() };
    unsafe { GetLocalTime(&mut now) };
    if (now.wYear, now.wMonth, now.wDay) == (y, mo, d) {
        return format!("Today {h}:{mi:02}");
    }
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let month = MONTHS.get(mo as usize - 1).copied().unwrap_or("?");
    format!("{month} {d}, {h}:{mi:02}")
}

/// Card title in settings: "Today 8:31 · London · via Windscribe"
pub fn entry_title(e: &Entry) -> String {
    let mut s = format!("{}  \u{00B7}  {}", when_text(&e.when), e.server);
    if !e.vpn.is_empty() {
        s += &format!("  \u{00B7}  via {}", e.vpn);
    }
    let s = s + "  \u{00B7}  " + mode_name(e.single);
    if e.quick { s + "  \u{00B7}  Quick" } else { s }
}

/// Card text in settings: "↓ 94.3  ↑ 18.2 Mbps · ping 23 ms (loaded 180/95) · jitter 4 ms · loss 0%"
pub fn entry_line(e: &Entry) -> String {
    let ms = |v: Option<f64>| v.map_or("-".to_string(), |v| format!("{v:.0}"));
    format!(
        "\u{2193} {}  \u{2191} {} Mbps \u{00B7} ping {:.0} ms (loaded {}/{}) \u{00B7} jitter {} ms \u{00B7} loss {}",
        mbps(e.down),
        mbps(e.up),
        e.idle_ms,
        ms(e.load_down_ms),
        ms(e.load_up_ms),
        ms(e.jitter_ms),
        e.loss.map_or("-".to_string(), loss_text)
    )
}

/// "0%", "1.3%", "12%"
pub fn loss_text(pct: f64) -> String {
    if pct == 0.0 || pct >= 10.0 { format!("{pct:.0}%") } else { format!("{pct:.1}%") }
}

// ---- Saved results ----
fn path() -> std::path::PathBuf {
    files::path("pingisland-speed.txt")
}

pub fn load() {
    let text = files::read(&path()).unwrap_or_default();
    let opt = |s: &str| s.parse::<f64>().ok().filter(|v| *v >= 0.0);
    let list: Vec<Entry> = text
        .lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() < 8 {
                return None;
            }
            Some(Entry {
                when: f[0].trim_start_matches('\u{FEFF}').to_string(),
                down: f[1].parse().ok()?,
                up: f[2].parse().ok()?,
                idle_ms: f[3].parse().ok()?,
                load_down_ms: opt(f[4]),
                load_up_ms: opt(f[5]),
                server: f[6].to_string(),
                vpn: f[7].to_string(),
                jitter_ms: f.get(8).and_then(|s| opt(s)),
                loss: f.get(9).and_then(|s| opt(s)),
                single: f.get(10) == Some(&"single"), // older results were all Multi
                quick: f.get(11) == Some(&"quick"), // ... and Full
            })
        })
        .collect();
    *RESULTS.lock().unwrap() = list;
}

fn save_result(l: &Live) {
    let mut t = unsafe { zeroed::<SYSTEMTIME>() };
    unsafe { GetLocalTime(&mut t) };
    let entry = Entry {
        when: format!("{}-{:02}-{:02} {:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute),
        down: l.down.unwrap_or(0.0),
        up: l.up.unwrap_or(0.0),
        idle_ms: l.idle_ms.unwrap_or(0.0),
        load_down_ms: l.load_down_ms,
        load_up_ms: l.load_up_ms,
        server: if l.server.is_empty() { "?".into() } else { l.server.clone() },
        vpn: l.vpn.clone(),
        jitter_ms: l.jitter_ms,
        loss: l.loss(),
        single: l.single,
        quick: l.quick,
    };
    if !entry.single {
        vpnlog::speed(entry.down, entry.up); // Single is slower by design: not comparable
    }
    let mut list = RESULTS.lock().unwrap();
    list.insert(0, entry);
    list.truncate(KEEP);
    let n = |v: Option<f64>| v.map_or("-1".to_string(), |v| format!("{v:.1}"));
    let text: String = list
        .iter()
        .map(|e| {
            format!(
                "{}\t{:.0}\t{:.0}\t{:.1}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                e.when, e.down, e.up, e.idle_ms, n(e.load_down_ms), n(e.load_up_ms), e.server, e.vpn, n(e.jitter_ms), n(e.loss), if e.single { "single" } else { "multi" }, if e.quick { "quick" } else { "full" }
            )
        })
        .collect();
    let _ = files::write(&path(), text);
}
