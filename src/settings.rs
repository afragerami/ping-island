// Settings window in the style of a modern Windows 11 app: a dark window with
// a sidebar of tabs on the left and a page of setting cards on the right.
// Changes apply straight away (no OK button).
//
// To add a tab: add a Page to PAGES. To add a setting: add a Row to ROWS
// (with page = the tab's index) and, if it needs a new kind of control, a
// new Ctl variant with its drawing in draw_control and input in proc_.

use super::*;
use std::cell::RefCell;
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};

// ---- Look (logical pixels, colours 0xRRGGBB) ----
pub const WIN_W: f32 = 760.0; // size to start with ...
pub const WIN_H: f32 = 736.0; // ... (room for eight cards)
const MIN_W: f32 = WIN_W; // and the smallest it can be made (narrower would cut the texts)
const MIN_H: f32 = 420.0;
const MAX_CONTENT_W: f32 = 1000.0; // cards get no wider than this
const HEADER_H: f32 = 104.0; // the page title: cards scroll under it
const CARD_STEP: f32 = 76.0; // from one card to the next
const SIDEBAR_W: f32 = 232.0;
const BG: u32 = 0x202020;
const CARD: u32 = 0x2B2B2B;
const CARD_EDGE: u32 = 0x353535;
const NAV_SELECTED: u32 = 0x2E2E2E;
const NAV_HOVER: u32 = 0x282828;
const FIELD: u32 = 0x1C1C1C;
const FIELD_EDGE: u32 = 0x414141;
const TRACK: u32 = 0x5A5A5A;
const THUMB: u32 = 0x454545;
const SWITCH_OFF: u32 = 0x9A9A9A;
const KNOB_ON: u32 = 0x101010;

const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_CTLCOLOREDIT: u32 = 0x0133;
const EN_SETFOCUS: usize = 0x0100;
const EN_KILLFOCUS: usize = 0x0200;
const EDIT_ID_BASE: usize = 100;

// ---- Tabs and settings ----
struct Page {
    name: &'static str,
    icon: u32, // glyph in Segoe Fluent Icons / MDL2 Assets
    color: u32,
    subtitle: &'static str,
}

const PAGES: &[Page] = &[
    Page { name: "Ping", icon: 0xE701, color: GOOD, subtitle: "What to ping and when it counts as slow" },
    Page { name: "Bar", icon: 0xE7C4, color: 0xB48CFF, subtitle: "The small bar, where it sits and when it starts" },
    Page { name: "VPN", icon: 0xE72E, color: 0x6FA8FF, subtitle: "How the VPN is found" },
    Page { name: "Alerts", icon: 0xEA8F, color: SLOW, subtitle: "Pop up from the bar when something goes wrong" },
    Page { name: "Data", icon: 0xE896, color: 0x6FA8FF, subtitle: "Data used over Wi-Fi and Ethernet" },
    Page { name: "Speed test", icon: 0xEC4A, color: 0x3BDDE6, subtitle: "Newest first. Start one from the gauge in the island" },
    Page { name: "Outages", icon: 0xE81C, color: BAD, subtitle: "Drops and slow spells, newest first" },
    Page { name: "Appearance", icon: 0xE790, color: 0xFF7AC6, subtitle: "Colours and glass" },
    Page { name: "Kill switch", icon: 0xEA18, color: VPN_ON, subtitle: "No internet without the VPN" },
    Page { name: "App access", icon: 0xE71D, color: 0x6FA8FF, subtitle: "Apps the kill switch lets through, and apps kept offline" },
    Page { name: "Find problems", icon: 0xE9D9, color: 0x3BDDE6, subtitle: "Find out where and when the internet is slow" },
    Page { name: "VPN locations", icon: 0xE774, color: VPN_ON, subtitle: "Compares the locations you use, best first" },
    Page { name: "About", icon: 0xE946, color: 0x6FA8FF, subtitle: "Version, updates and where to find more" },
];

#[derive(Clone, Copy)]
enum Ctl {
    Text(usize),   // index into State::edits
    Slider(usize), // index into SLIDERS / State::value
    Toggle(usize), // index into State::toggles
    Info(usize),   // read-only text from info_text(): 0 = VPN found now, 1-3 = data used, 4-9 = speed tests, 10-14 = outages
    Button(&'static str), // a push button with this label (see press())
    App(usize),           // a program the kill switch lets through: index into ks_allow, with a Remove button
    Blocked(usize),       // a program that never gets online: index into ks_block, likewise
    Day,                  // the last 24 hours of pings as small bars
    Chart,                // the speed test results as small bars, oldest to newest
    Choice(usize),        // one of a few options, ‹ › to step through them: index into CHOICES / State::choice
}

struct Row {
    page: usize,
    title: &'static str,
    desc: &'static str,
    ctl: Ctl,
}

const ROWS: &[Row] = &[
    Row { page: 0, title: "Server", desc: "IP address or name to ping", ctl: Ctl::Text(0) },
    Row { page: 0, title: "Second server", desc: "Click the ping to switch", ctl: Ctl::Text(4) },
    Row { page: 0, title: "Third server", desc: "Empty if not needed", ctl: Ctl::Text(5) },
    Row { page: 0, title: "Router", desc: "Empty finds it automatically", ctl: Ctl::Text(2) },
    Row { page: 0, title: "Router ping", desc: "Show it in the island", ctl: Ctl::Toggle(17) },
    Row { page: 0, title: "DNS test name", desc: "Checks that websites load", ctl: Ctl::Text(3) },
    Row { page: 0, title: "Check every", desc: "How often a ping is sent", ctl: Ctl::Slider(0) },
    Row { page: 0, title: "Slow above", desc: "Slower pings turn the dot amber", ctl: Ctl::Slider(1) },
    Row { page: 0, title: "Graph shows", desc: "How far back the graph goes", ctl: Ctl::Slider(2) },
    Row { page: 1, title: "Position", desc: "Where the bar sits on the screen", ctl: Ctl::Choice(0) },
    Row { page: 1, title: "Screen", desc: "For more than one monitor", ctl: Ctl::Choice(4) },
    Row { page: 1, title: "Open the island", desc: "Point at the bar, or click it", ctl: Ctl::Choice(3) },
    Row { page: 1, title: "Tooltips", desc: "Describe items you point at", ctl: Ctl::Toggle(8) },
    Row { page: 1, title: "Upload and download", desc: "Show the speeds in the bar", ctl: Ctl::Toggle(0) },
    Row { page: 1, title: "Start with Windows", desc: "Opens when you sign in", ctl: Ctl::Toggle(6) },
    Row { page: 3, title: "VPN dropped", desc: "Drops, and reconnects", ctl: Ctl::Toggle(1) },
    Row { page: 3, title: "VPN leaks", desc: "DNS or IPv6 goes around it", ctl: Ctl::Toggle(19) },
    Row { page: 3, title: "Faster location", desc: "A VPN location that suits better", ctl: Ctl::Toggle(20) },
    Row { page: 3, title: "Internet down", desc: "Offline, and back online", ctl: Ctl::Toggle(2) },
    Row { page: 3, title: "Websites not loading", desc: "DNS fails, and works again", ctl: Ctl::Toggle(5) },
    Row { page: 3, title: "Slow connection", desc: "Slow for 30 seconds in a row", ctl: Ctl::Toggle(3) },
    Row { page: 3, title: "Who is using it", desc: "Names the app if ping jumps", ctl: Ctl::Toggle(18) },
    Row { page: 3, title: "New app online", desc: "Its first time, and can block it", ctl: Ctl::Toggle(21) },
    Row { page: 3, title: "Hotspot data", desc: "", ctl: Ctl::Toggle(22) },
    Row { page: 3, title: "Router down", desc: "Stops answering, and is back", ctl: Ctl::Toggle(10) },
    Row { page: 3, title: "Weak Wi-Fi", desc: "Signal weak for 30 seconds", ctl: Ctl::Toggle(9) },
    Row { page: 3, title: "Windows notification too", desc: "Hidden by Do not disturb", ctl: Ctl::Toggle(4) },
    Row { page: 3, title: "Test alert", desc: "Send a sample notification now", ctl: Ctl::Button("Send test") },
    Row { page: 2, title: "VPN adapter", desc: "Empty finds it automatically", ctl: Ctl::Text(1) },
    Row { page: 2, title: "Found now", desc: "", ctl: Ctl::Info(0) },

    Row { page: 2, title: "Time connected", desc: "", ctl: Ctl::Info(19) },
    Row { page: 2, title: "", desc: "", ctl: Ctl::Info(38) },
    Row { page: 2, title: "", desc: "", ctl: Ctl::Info(39) },
    Row { page: 2, title: "", desc: "", ctl: Ctl::Info(17) },
    Row { page: 2, title: "Leak log", desc: "Each app that skipped the VPN", ctl: Ctl::Button("Open leak log") },
    Row { page: 4, title: "Since the PC started", desc: "", ctl: Ctl::Info(1) },
    Row { page: 4, title: "Today", desc: "", ctl: Ctl::Info(2) },
    Row { page: 4, title: "", desc: "", ctl: Ctl::Info(3) },
    Row { page: 4, title: "Monthly limit used", desc: "", ctl: Ctl::Info(40) },
    Row { page: 4, title: "Monthly limit in GB", desc: "Tells you at 80% and 100%", ctl: Ctl::Text(6) },
    Row { page: 4, title: "Month starts on", desc: "The day your plan starts again", ctl: Ctl::Slider(4) },
    // This month per network, the most used first.
    Row { page: 4, title: "", desc: "", ctl: Ctl::Info(41) },
    Row { page: 4, title: "", desc: "", ctl: Ctl::Info(42) },
    Row { page: 4, title: "", desc: "", ctl: Ctl::Info(43) },
    Row { page: 4, title: "", desc: "", ctl: Ctl::Info(44) },
    Row { page: 4, title: "Daily summary", desc: "Yesterday's outages, data, ping", ctl: Ctl::Toggle(11) },
    Row { page: 4, title: "Weekly summary", desc: "The last 7 days, on Mondays", ctl: Ctl::Toggle(14) },
    Row { page: 4, title: "", desc: "", ctl: Ctl::Info(15) },
    // What each app used today, the most first (exact app usage only).
    Row { page: 4, title: "", desc: "", ctl: Ctl::Info(45) },
    Row { page: 4, title: "", desc: "", ctl: Ctl::Info(46) },
    Row { page: 4, title: "", desc: "", ctl: Ctl::Info(47) },
    Row { page: 4, title: "", desc: "", ctl: Ctl::Info(48) },
    Row { page: 4, title: "", desc: "", ctl: Ctl::Info(49) },
    Row { page: 4, title: "Exact app usage", desc: "Restarts it as admin", ctl: Ctl::Button("Turn on") },
    Row { page: 4, title: "Exact app usage", desc: "", ctl: Ctl::Info(16) },
    // Speed test results: the title comes from the result too (empty title = info_title()).
    Row { page: 5, title: "", desc: "", ctl: Ctl::Chart },
    Row { page: 5, title: "", desc: "", ctl: Ctl::Info(4) },
    Row { page: 5, title: "", desc: "", ctl: Ctl::Info(5) },
    Row { page: 5, title: "", desc: "", ctl: Ctl::Info(6) },
    Row { page: 5, title: "", desc: "", ctl: Ctl::Info(7) },
    Row { page: 5, title: "", desc: "", ctl: Ctl::Info(8) },
    Row { page: 5, title: "", desc: "", ctl: Ctl::Info(9) },
    // Outages: a 7-day summary, the latest four, and the full log.
    Row { page: 6, title: "", desc: "", ctl: Ctl::Info(10) },
    Row { page: 6, title: "", desc: "", ctl: Ctl::Info(25) },
    Row { page: 6, title: "", desc: "", ctl: Ctl::Info(11) },
    Row { page: 6, title: "", desc: "", ctl: Ctl::Info(12) },
    Row { page: 6, title: "", desc: "", ctl: Ctl::Info(13) },
    Row { page: 6, title: "", desc: "", ctl: Ctl::Info(14) },
    Row { page: 6, title: "Find the cause", desc: "Checks each step when it's bad", ctl: Ctl::Toggle(15) },
    Row { page: 6, title: "Full log", desc: "Every outage, with exact times", ctl: Ctl::Button("Open log") },
    Row { page: 7, title: "Light or dark", desc: "Follows Windows by default", ctl: Ctl::Choice(2) },
    Row { page: 7, title: "Accent colour", desc: "Island edge, buttons, switches", ctl: Ctl::Choice(1) },
    Row { page: 7, title: "See-through", desc: "Desktop showing through", ctl: Ctl::Slider(3) },
    // Kill switch: the switch (its description says what it's doing) and how it behaves.
    Row { page: 8, title: "Kill switch", desc: "", ctl: Ctl::Toggle(7) },
    Row { page: 8, title: "Keep blocking if it closes", desc: "Until turned off or a restart", ctl: Ctl::Toggle(12) },
    Row { page: 8, title: "Start as admin at sign-in", desc: "Needed to work after a restart", ctl: Ctl::Toggle(13) },
    // App access: two lists, RULES_MAX apps in all (that's what fits the page).
    Row { page: 9, title: "Allowed without the VPN", desc: "", ctl: Ctl::Button("Add app") },
    Row { page: 9, title: "", desc: "", ctl: Ctl::App(0) },
    Row { page: 9, title: "", desc: "", ctl: Ctl::App(1) },
    Row { page: 9, title: "", desc: "", ctl: Ctl::App(2) },
    Row { page: 9, title: "", desc: "", ctl: Ctl::App(3) },
    Row { page: 9, title: "", desc: "", ctl: Ctl::App(4) },
    Row { page: 9, title: "", desc: "", ctl: Ctl::App(5) },
    Row { page: 9, title: "Always blocked", desc: "", ctl: Ctl::Button("Block app") },
    Row { page: 9, title: "", desc: "", ctl: Ctl::Blocked(0) },
    Row { page: 9, title: "", desc: "", ctl: Ctl::Blocked(1) },
    Row { page: 9, title: "", desc: "", ctl: Ctl::Blocked(2) },
    Row { page: 9, title: "", desc: "", ctl: Ctl::Blocked(3) },
    Row { page: 9, title: "", desc: "", ctl: Ctl::Blocked(4) },
    Row { page: 9, title: "", desc: "", ctl: Ctl::Blocked(5) },
    // Find problems: the check and its results (once there are any), the day, the report.
    Row { page: 10, title: "Where is it slow?", desc: "", ctl: Ctl::Button("Check now") },
    Row { page: 10, title: "", desc: "", ctl: Ctl::Info(20) },
    Row { page: 10, title: "", desc: "", ctl: Ctl::Info(21) },
    Row { page: 10, title: "", desc: "", ctl: Ctl::Info(22) },
    Row { page: 10, title: "", desc: "", ctl: Ctl::Info(23) },
    Row { page: 10, title: "", desc: "", ctl: Ctl::Info(24) },
    Row { page: 10, title: "", desc: "", ctl: Ctl::Day },
    Row { page: 10, title: "Report", desc: "Outages, speed tests, ping", ctl: Ctl::Button("Save file") },
    // VPN locations: which is best, then each one.
    Row { page: 11, title: "", desc: "", ctl: Ctl::Info(30) },
    Row { page: 11, title: "", desc: "", ctl: Ctl::Info(31) },
    Row { page: 11, title: "", desc: "", ctl: Ctl::Info(32) },
    Row { page: 11, title: "", desc: "", ctl: Ctl::Info(33) },
    Row { page: 11, title: "", desc: "", ctl: Ctl::Info(34) },
    Row { page: 11, title: "", desc: "", ctl: Ctl::Info(35) },
    Row { page: 11, title: "", desc: "", ctl: Ctl::Info(36) },
    Row { page: 11, title: "", desc: "", ctl: Ctl::Info(37) },
    // About.
    Row { page: 12, title: concat!("Version ", env!("CARGO_PKG_VERSION")), desc: "", ctl: Ctl::Button("Check updates") },
    Row { page: 12, title: "", desc: "", ctl: Ctl::Button("Update now") }, // instead, once there is one
    Row { page: 12, title: "Check for updates", desc: "Asks GitHub once a day", ctl: Ctl::Toggle(16) },
    Row { page: 12, title: "What's new", desc: "The changes in each version", ctl: Ctl::Button("Open list") },
    Row { page: 12, title: "Source code", desc: "Free and open source, GPL-3.0", ctl: Ctl::Button("Open GitHub") },
    Row { page: 12, title: "Settings and history", desc: "The files it keeps on this PC", ctl: Ctl::Button("Open folder") },
];

struct SliderDef {
    min: u32,
    max: u32,
    step: u32,
    unit: &'static str,
}

const SLIDERS: [SliderDef; 5] = [
    SliderDef { min: 1, max: 30, step: 1, unit: "s" },
    SliderDef { min: 20, max: 500, step: 10, unit: "ms" },
    SliderDef { min: 1, max: GRAPH_MAX_MIN, step: 1, unit: "min" },
    SliderDef { min: 0, max: SEE_THROUGH_MAX, step: 2, unit: "%" },
    SliderDef { min: 1, max: 31, step: 1, unit: "" },
];

/// The options of each Choice control.
fn choice_options(i: usize) -> Vec<&'static str> {
    match i {
        0 => POSITIONS.iter().map(|p| p.0).collect(),
        1 => ACCENTS.iter().map(|a| a.0).collect(),
        3 => vec!["On hover", "On click"],
        4 => screen_names(),
        _ => THEMES.to_vec(),
    }
}
const CHOICES: usize = 5;
/// Screen choices, in the order of Config::screen; "Follow mouse" comes after the last.
const SCREENS: [&str; 6] = ["Main screen", "Second screen", "Third screen", "Fourth screen", "Fifth screen", "Sixth screen"];

/// As many as there are (at least two, and the one chosen even while it's unplugged).
fn screen_names() -> Vec<&'static str> {
    let chosen = match CONFIG.lock().unwrap().screen {
        FOLLOW_MOUSE => 0,
        n => n as usize + 1,
    };
    let n = crate::screens().len().max(chosen).clamp(2, SCREENS.len());
    let mut list = SCREENS[..n].to_vec();
    list.push("Follow mouse");
    list
}
/// Config::screen as a place in that list ...
fn screen_choice(screen: u32) -> u32 {
    let last = screen_names().len() as u32 - 1;
    if screen == FOLLOW_MOUSE { last } else { screen.min(last - 1) }
}
/// ... and back.
fn screen_picked(choice: u32) -> u32 {
    if choice as usize + 1 >= screen_names().len() { FOLLOW_MOUSE } else { choice }
}

// ---- State (UI thread only) ----
struct State {
    page: usize,
    hover: Option<usize>, // hovered tab
    drag: Option<usize>,
    grab: Option<f32>, // dragging the scroll bar: where on its thumb it was grabbed
    view: (f32, f32),  // size of the window's inside (logical pixels)
    scroll: f32,       // how far the cards are scrolled down  // slider being dragged
    value: [u32; 5],
    toggles: [bool; 23],
    edits: [HWND; 7],
    choice: [u32; CHOICES],
}

thread_local! {
    static ST: RefCell<State> = const {
        RefCell::new(State { page: 0, hover: None, drag: None, grab: None, view: (WIN_W, WIN_H), scroll: 0.0, value: [2, 150, 2, 8, 1], toggles: [false; 23], edits: [null_mut(); 7], choice: [0; CHOICES] })
    };
}

struct Fonts {
    head: *mut GpFont,
    title: *mut GpFont,
    body: *mut GpFont,
    desc: *mut GpFont,
    icon: *mut GpFont,
    edit: HFONT,      // GDI font for the text boxes
}
unsafe impl Send for Fonts {}
unsafe impl Sync for Fonts {}
static FONTS: OnceLock<Fonts> = OnceLock::new();

unsafe fn fonts() -> &'static Fonts {
    FONTS.get_or_init(|| {
        let family = |names: &[&str]| {
            for name in names {
                let mut f = null_mut();
                if GdipCreateFontFamilyFromName(wide(name).as_ptr(), null_mut(), &mut f) == 0 {
                    return f;
                }
            }
            null_mut()
        };
        let regular = family(&["Segoe UI"]);
        let semibold = family(&["Segoe UI Semibold", "Segoe UI"]);
        let icons = family(&["Segoe Fluent Icons", "Segoe MDL2 Assets"]);
        let font = |fam: *mut GpFontFamily, px: f32| {
            let mut f = null_mut();
            GdipCreateFont(fam, px * scale(), 0, 2, &mut f);
            f
        };
        Fonts {
            head: font(semibold, 15.0),
            title: font(semibold, 28.0),
            body: font(regular, 14.0),
            desc: font(regular, 12.5),
            icon: font(icons, 16.0),
            edit: CreateFontW(-s(14), 0, 0, 0, 400, 0, 0, 0, 0, 0, 0, 5, 0, wide("Segoe UI").as_ptr()),
        }
    })
}

/// GDI brush behind the text boxes, one per theme.
unsafe fn field_brush() -> HBRUSH {
    static BRUSHES: [AtomicIsize; 2] = [AtomicIsize::new(0), AtomicIsize::new(0)];
    let slot = &BRUSHES[LIGHT.load(Relaxed) as usize];
    if slot.load(Relaxed) == 0 {
        slot.store(CreateSolidBrush(colorref(FIELD)) as isize, Relaxed);
    }
    slot.load(Relaxed) as HBRUSH
}

/// Title bar that blends into the window (Windows 11; ignored elsewhere).
unsafe fn title_bar(hwnd: HWND) {
    let dark: i32 = (!LIGHT.load(Relaxed)) as i32;
    DwmSetWindowAttribute(hwnd, 20, &dark as *const i32 as *const c_void, 4);
    let caption = colorref(BG);
    DwmSetWindowAttribute(hwnd, 35, &caption as *const u32 as *const c_void, 4);
}

/// Light / dark changed: recolour the open settings window, text boxes too.
pub unsafe fn retheme() {
    let hwnd = SETTINGS_HWND.load(Relaxed);
    if !hwnd.is_null() {
        title_bar(hwnd);
        RedrawWindow(hwnd, null(), null_mut(), RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN);
    }
}

// ---- Layout (logical pixels; multiply by scale() to draw) ----
fn nav_rect(i: usize) -> (f32, f32, f32, f32) {
    // Closer together when the window is too low for all of them.
    let step = ((view().1 - 96.0 - 10.0) / PAGES.len() as f32).clamp(22.0, 42.0);
    (12.0, 96.0 + i as f32 * step, SIDEBAR_W - 24.0, step - 4.0)
}
fn content_x() -> f32 {
    SIDEBAR_W + 20.0
}
fn content_w() -> f32 {
    (view().0 - content_x() - 28.0).min(MAX_CONTENT_W)
}
fn card_rect(j: usize) -> (f32, f32, f32, f32) {
    (content_x(), 112.0 + j as f32 * CARD_STEP - ST.with(|s| s.borrow().scroll), content_w(), 68.0)
}
fn view() -> (f32, f32) {
    ST.with(|s| s.borrow().view)
}
/// How far the page can scroll (0 = everything fits).
fn scroll_max() -> f32 {
    let page = ST.with(|s| s.borrow().page);
    (112.0 + page_rows(page).count() as f32 * CARD_STEP + 6.0 - view().1).max(0.0)
}
/// The scroll bar's thumb: x, y, width, height; None when everything fits.
fn thumb() -> Option<(f32, f32, f32, f32)> {
    let max = scroll_max();
    let (w, h) = view();
    let room = h - HEADER_H - 8.0;
    if max <= 0.0 || room <= 0.0 {
        return None;
    }
    let len = (room * room / (room + max)).max(30.0).min(room);
    let at = ST.with(|s| s.borrow().scroll) / max;
    Some((w - 13.0, HEADER_H + at * (room - len), 6.0, len))
}
unsafe fn scroll_to(hwnd: HWND, to: f32) {
    let to = to.clamp(0.0, scroll_max());
    let moved = ST.with(|s| std::mem::replace(&mut s.borrow_mut().scroll, to)) != to;
    if moved {
        place_edits(hwnd);
        InvalidateRect(hwnd, null(), 0);
        UpdateWindow(hwnd); // with the text boxes, which move at once
    }
}
fn field_rect(j: usize) -> (f32, f32, f32, f32) {
    let (x, y, w, _) = card_rect(j);
    (x + w - 18.0 - 230.0, y + 18.0, 230.0, 32.0)
}
/// On/off switch: x, y, width, height.
fn switch_rect(j: usize) -> (f32, f32, f32, f32) {
    let (x, y, w, h) = card_rect(j);
    (x + w - 22.0 - 40.0, y + h / 2.0 - 10.0, 40.0, 20.0)
}
/// Push button: x, y, width, height.
fn button_rect(j: usize) -> (f32, f32, f32, f32) {
    let (x, y, w, h) = card_rect(j);
    (x + w - 22.0 - 120.0, y + h / 2.0 - 16.0, 120.0, 32.0)
}
/// Slider track: left x, centre y, width.
fn track(j: usize) -> (f32, f32, f32) {
    let (x, y, w, h) = card_rect(j);
    (x + w - 22.0 - 180.0, y + h / 2.0, 180.0)
}
fn page_rows(page: usize) -> impl Iterator<Item = (usize, &'static Row)> {
    ROWS.iter().filter(move |r| r.page == page && shown(r)).enumerate()
}
/// Speed test cards past the first only show when there is a result for them.
fn shown(r: &Row) -> bool {
    match r.ctl {
        Ctl::Info(i @ 5..=9) => speedtest::RESULTS.lock().unwrap().len() > i - 4,
        Ctl::Info(i @ 11..=14) => outage::EVENTS.lock().unwrap().len() > i - 11,
        Ctl::Info(16) => apps::exact(),                 // on: say so ...
        Ctl::Chart => speedtest::RESULTS.lock().unwrap().len() >= 2, // a chart needs two results
        Ctl::Button("Check updates") => update::newer().is_none(),
        Ctl::Button("Update now") => update::newer().is_some(),
        Ctl::Button("Turn on") => !apps::exact(),       // ... off: the button to turn it on
        Ctl::App(n) => n < CONFIG.lock().unwrap().ks_allow.len(),
        Ctl::Info(40) => CONFIG.lock().unwrap().limit_mb > 0,
        Ctl::Info(i @ 41..=44) => usage::networks().len() > i - 41,
        Ctl::Info(i @ 45..=49) => apps::today().len() > i - 45,
        Ctl::Info(20..=24) => check::done(),
        Ctl::Info(i @ 31..=37) => vpnlog::places() > i - 31,
        Ctl::Blocked(n) => n < CONFIG.lock().unwrap().ks_block.len(),
        _ => true,
    }
}

// ---- Drawing ----
unsafe fn paint(hwnd: HWND) {
    if ST.with(|s| s.borrow().scroll) > scroll_max() {
        let max = scroll_max();
        ST.with(|s| s.borrow_mut().scroll = max);
        place_edits(hwnd);
    }
    let mut ps: PAINTSTRUCT = zeroed();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc: RECT = zeroed();
    GetClientRect(hwnd, &mut rc);
    let mem = CreateCompatibleDC(hdc);
    let bmp = CreateCompatibleBitmap(hdc, rc.right, rc.bottom);
    let old = SelectObject(mem, bmp);

    let mut g = null_mut();
    GdipCreateFromHDC(mem, &mut g);
    GdipSetSmoothingMode(g, 4);
    GdipSetTextRenderingHint(g, 5); // ClearType
    GdipGraphicsClear(g, argb(BG, 1.0));
    draw(&Gfx(g));
    GdipDeleteGraphics(g);

    BitBlt(hdc, 0, 0, rc.right, rc.bottom, mem, 0, 0, SRCCOPY);
    SelectObject(mem, old);
    DeleteObject(bmp);
    DeleteDC(mem);
    EndPaint(hwnd, &ps);
}

unsafe fn circle(g: &Gfx, cx: f32, cy: f32, r: f32, color: u32) {
    g.fill_round(cx - r, cy - r, r * 2.0, r * 2.0, r, color);
}

/// Draws only below `y` for as long as it lives.
struct Clip<'a>(&'a Gfx);
impl<'a> Clip<'a> {
    unsafe fn below(g: &'a Gfx, y: f32) -> Clip<'a> {
        GdipSetClipRect(g.0, 0.0, y, 1e5, 1e5, 0 /* replace */);
        Clip(g)
    }
}
impl Drop for Clip<'_> {
    fn drop(&mut self) {
        unsafe { GdipResetClip(self.0 .0) };
    }
}

unsafe fn draw(g: &Gfx) {
    let k = scale();
    let f = fonts();
    let (page, hover) = ST.with(|s| (s.borrow().page, s.borrow().hover));

    // Sidebar header: the app's icon.
    circle(g, 41.0 * k, 41.0 * k, 13.0 * k, argb(GOOD, 1.0));
    g.text("Ping Island", f.head, 70.0 * k, 22.0 * k, 150.0 * k, 22.0 * k, argb(TEXT, 1.0), 0);
    g.text(concat!("Version ", env!("CARGO_PKG_VERSION")), f.desc, 70.0 * k, 43.0 * k, 150.0 * k, 18.0 * k, argb(MUTED, 1.0), 0);

    // Tabs.
    for (i, p) in PAGES.iter().enumerate() {
        let (x, y, w, h) = nav_rect(i);
        let (x, y, w, h) = (x * k, y * k, w * k, h * k);
        if i == page {
            g.fill_round(x, y, w, h, 6.0 * k, argb(NAV_SELECTED, 1.0));
            g.fill_round(x, y + h * 0.29, 3.0 * k, h * 0.42, 1.5 * k, argb(accent(), 1.0));
        } else if hover == Some(i) {
            g.fill_round(x, y, w, h, 6.0 * k, argb(NAV_HOVER, 1.0));
        }
        let glyph = char::from_u32(p.icon).unwrap_or(' ').to_string();
        g.text(&glyph, f.icon, x + 14.0 * k, y, 22.0 * k, h, argb(p.color, 1.0), 1);
        g.text(p.name, f.body, x + 48.0 * k, y, w - 52.0 * k, h, argb(TEXT, 1.0), 0);
    }

    // Page title.
    let p = &PAGES[page];
    let (cx, cw) = (content_x() * k, content_w() * k);
    g.text(p.name, f.title, cx, 24.0 * k, cw, 44.0 * k, argb(TEXT, 1.0), 0);
    g.text(p.subtitle, f.body, cx, 68.0 * k, cw, 22.0 * k, argb(MUTED, 1.0), 0);

    // Scroll bar, when the cards don't fit.
    if let Some((x, y, w, h)) = thumb() {
        let held = ST.with(|s| s.borrow().grab.is_some());
        g.fill_round(x * k, y * k, w * k, h * k, w / 2.0 * k, argb(if held { MUTED } else { TRACK }, 1.0));
    }

    // Setting cards (they scroll under the title).
    let (_, view_h) = view();
    let _clip = Clip::below(g, HEADER_H * k);
    for (j, row) in page_rows(page) {
        let top = card_rect(j).1;
        if top + 68.0 < HEADER_H || top > view_h {
            continue; // scrolled out of sight
        }
        let (x, y, w, h) = card_rect(j);
        let (x, y, w, h) = (x * k, y * k, w * k, h * k);
        g.fill_round(x, y, w, h, 6.0 * k, argb(CARD, 1.0));
        g.stroke_round(x, y, w, h, 6.0 * k, argb(CARD_EDGE, 1.0));
        let text_w = match row.ctl {
            Ctl::Info(_) | Ctl::Day => w - 36.0 * k,
            Ctl::App(_) | Ctl::Blocked(_) | Ctl::Button(_) => w - 176.0 * k, // up to the button
            _ => w - 290.0 * k,
        };
        let allowed = |n: usize| CONFIG.lock().unwrap().ks_allow.get(n).cloned().unwrap_or_default();
        let blocked = |n: usize| CONFIG.lock().unwrap().ks_block.get(n).cloned().unwrap_or_default();
        let desc = match row.ctl {
            Ctl::Info(i) => info_text(i),
            Ctl::Chart | Ctl::Day => String::new(),
            Ctl::Button("Check now") => check::hint(),
            Ctl::Button("Check updates" | "Update now") => update::status(),
            Ctl::Text(2) => router_hint(),
            Ctl::Text(6) if CONFIG.lock().unwrap().limit_mb == 0 => "Empty means no limit".into(),
            Ctl::Toggle(22) => hotspot::hint().into(),
            Ctl::Toggle(7) => killswitch::status_text().to_string(),
            Ctl::App(n) => allowed(n),
            Ctl::Blocked(n) => blocked(n),
            Ctl::Button("Add app" | "Block app") if rules_full() => format!("Full: {RULES_MAX} apps in all"),
            Ctl::Button("Add app") if CONFIG.lock().unwrap().ks_allow.is_empty() => "None: all are protected".into(),
            Ctl::Button("Add app") => "All others are protected".into(),
            Ctl::Button("Block app") if CONFIG.lock().unwrap().ks_block.is_empty() => "None: no app is kept offline".into(),
            Ctl::Button("Block app") if killswitch::apps_blocked() => "Never online, VPN or not".into(),
            Ctl::Button("Block app") if !apps::exact() => "Not working: needs admin".into(),
            Ctl::Button("Block app") => "Not blocked yet".into(),
            _ => row.desc.to_string(),
        };
        let title = match row.ctl {
            Ctl::Info(i) if row.title.is_empty() => info_title(i),
            Ctl::Chart => {
                let r = speedtest::RESULTS.lock().unwrap();
                let top = r.iter().map(|e| e.down.max(e.up)).fold(0.0, f64::max);
                format!("Last {} tests  \u{00B7}  top {} Mbps", r.len(), speedtest::mbps(top))
            }
            Ctl::Day => day::title(),
            Ctl::Button("Update now") => format!("Version {} is out", update::newer().unwrap_or_default()),
            Ctl::App(n) => apps::display_name(&allowed(n)),
            Ctl::Blocked(n) => apps::display_name(&blocked(n)),
            _ => row.title.to_string(),
        };
        g.text(&title, f.body, x + 18.0 * k, y + 13.0 * k, text_w, 22.0 * k, argb(TEXT, 1.0), 0);
        if matches!(row.ctl, Ctl::Text(0)) {
            draw_picks(g, j); // the server card has quick choices where the description goes
        } else {
            g.text(&desc, f.desc, x + 18.0 * k, y + 35.0 * k, text_w, 20.0 * k, argb(MUTED, 1.0), 0);
        }
        draw_control(g, j, row.ctl);
    }
}

/// The newest outages first: number `n` (0 = latest).
fn outage_at(n: usize) -> Option<outage::Event> {
    outage::EVENTS.lock().unwrap().iter().rev().nth(n).cloned()
}

/// The router card: which one was found, and whether it answers.
fn router_hint() -> String {
    let set = !CONFIG.lock().unwrap().router.is_empty();
    let found = LAN.lock().unwrap().as_ref().and_then(|l| l.gateway);
    let vpn = VPN_NAME.lock().unwrap().is_some();
    let says = match ROUTER_MS.load(Relaxed) {
        ms if ms >= 0 => format!("answers in {} ms", ms.max(1)),
        -1 => "not answering".into(),
        -3 if vpn => "hidden by the VPN".into(),
        -3 => "ignores pings".into(),
        _ => String::new(),
    };
    match (set, found) {
        (true, _) if says.is_empty() => "Not checked yet".into(),
        (true, _) => says[..1].to_uppercase() + &says[1..],
        (false, None) => "Not found".into(),
        (false, Some(ip)) if says.is_empty() => ip.to_string(),
        (false, Some(ip)) => format!("{ip}, {says}"),
    }
}

fn info_title(i: usize) -> String {
    match i {
        3 => return usage::month_title(),
        41..=44 => return usage::network_card(i - 41).0,
        45..=49 => return apps::today_card(i - 45).0,
        10 => return outage::summary().0,
        11..=14 => return outage_at(i - 11).map(|e| outage::title(&e)).unwrap_or_default(),
        15 if apps::exact() => return "Apps now  \u{00B7}  speed, and total today".into(),
        15 => return "Apps online now (open connections)".into(),
        17 => return leak::summary().0,
        38 | 39 => return leakcheck::card(i == 38).0,
        20..=24 => return check::card(i - 20).0,
        25 => return week::card().0,
        30..=37 => return vpnlog::card(i - 30).0,
        _ => {}
    }
    let results = speedtest::RESULTS.lock().unwrap();
    match results.get(i.saturating_sub(4)) {
        Some(e) => speedtest::entry_title(e),
        None => "No speed tests yet".into(),
    }
}

fn info_text(i: usize) -> String {
    use usage::{line, SINCE_START_DOWN, SINCE_START_UP, USAGE};
    match i {
        10 => return outage::summary().1,
        40 => return usage::limit_text(),
        41..=44 => return usage::network_card(i - 41).1,
        45..=49 => return apps::today_card(i - 45).1,
        15 => return apps::summary(),
        17 => return leak::summary().1,
        38 | 39 => return leakcheck::card(i == 38).1,
        20..=24 => return check::card(i - 20).1,
        19 => return vpnlog::time_text(),
        25 => return week::card().1,
        30..=37 => return vpnlog::card(i - 30).1,
        18 => return killswitch::status_text().into(),
        16 => return "On: running as administrator until the app restarts".into(),
        11..=14 => return outage_at(i - 11).map(|e| e.detail).unwrap_or_default(),
        _ => {}
    }
    if i >= 4 {
        let results = speedtest::RESULTS.lock().unwrap();
        return match results.get(i - 4) {
            Some(e) => speedtest::entry_line(e),
            None => "Click the gauge at the bottom right of the island".into(),
        };
    }
    match i {
        1 => line(SINCE_START_DOWN.load(Relaxed), SINCE_START_UP.load(Relaxed)),
        2 => {
            let u = USAGE.lock().unwrap();
            line(u.day_down, u.day_up)
        }
        3 => {
            let (down, up) = usage::month();
            line(down, up)
        }
        _ => vpn_summary(),
    }
}

fn vpn_summary() -> String {
    match VPN_NAME.lock().unwrap().clone() {
        None if VPN_DROPPED.load(Relaxed) => format!("{} dropped. Click the bar to clear", VPN_LAST.lock().unwrap()),
        None => "No VPN connected".into(),
        Some(v) => {
            let mut s = v.name;
            if let Some(p) = v.protocol {
                s += &format!("  \u{00B7}  {p}");
            }
            if let Some(loc) = VPN_LOC.lock().unwrap().as_ref() {
                s += &format!("  \u{00B7}  {}", loc.place);
            }
            s
        }
    }
}

unsafe fn draw_control(g: &Gfx, j: usize, ctl: Ctl) {
    let k = scale();
    let f = fonts();
    match ctl {
        Ctl::Text(i) => {
            let (x, y, w, h) = field_rect(j);
            let (x, y, w, h) = (x * k, y * k, w * k, h * k);
            let focused = ST.with(|s| s.borrow().edits[i]) == GetFocus();
            g.fill_round(x, y, w, h, 5.0 * k, argb(FIELD, 1.0));
            g.stroke_round(x, y, w, h, 5.0 * k, argb(FIELD_EDGE, 1.0));
            if focused {
                g.fill_round(x + 1.0 * k, y + h - 2.5 * k, w - 2.0 * k, 2.0 * k, 1.0 * k, argb(accent(), 1.0));
            }
            if under_title(j) {
                let text = edit_text(ST.with(|s| s.borrow().edits[i]));
                g.text(&text, fonts().body, x + 10.0 * k, y, w - 20.0 * k, h, argb(TEXT, 1.0), 0);
            }
        }
        Ctl::Slider(i) => {
            let def = &SLIDERS[i];
            let v = ST.with(|s| s.borrow().value[i]);
            let (tx, ty, tw) = track(j);
            let (tx, ty, tw) = (tx * k, ty * k, tw * k);
            let t = (v - def.min) as f32 / (def.max - def.min) as f32;
            let pos = tx + t * tw;
            let label = format!("{v} {}", def.unit);
            g.text(&label, f.body, tx - 82.0 * k, ty - 11.0 * k, 66.0 * k, 22.0 * k, argb(TEXT, 1.0), 2);
            g.fill_round(tx, ty - 2.0 * k, tw, 4.0 * k, 2.0 * k, argb(TRACK, 1.0));
            g.fill_round(tx, ty - 2.0 * k, (pos - tx).max(4.0 * k), 4.0 * k, 2.0 * k, argb(accent(), 1.0));
            circle(g, pos, ty, 10.0 * k, argb(THUMB, 1.0));
            circle(g, pos, ty, 6.0 * k, argb(accent(), 1.0));
        }
        Ctl::Toggle(i) => {
            let on = ST.with(|s| s.borrow().toggles[i]);
            let (x, y, w, h) = switch_rect(j);
            let (x, y, w, h) = (x * k, y * k, w * k, h * k);
            let label = if on { "On" } else { "Off" };
            g.text(label, f.body, x - 62.0 * k, y, 50.0 * k, h, argb(TEXT, 1.0), 2);
            if on {
                g.fill_round(x, y, w, h, h / 2.0, argb(accent(), 1.0));
                circle(g, x + w - h / 2.0, y + h / 2.0, 6.0 * k, argb(KNOB_ON, 1.0));
            } else {
                g.stroke_round(x, y, w, h, h / 2.0, argb(SWITCH_OFF, 1.0));
                circle(g, x + h / 2.0, y + h / 2.0, 5.0 * k, argb(SWITCH_OFF, 1.0));
            }
        }
        Ctl::Info(_) => {}
        Ctl::Choice(i) => {
            let (x, y, w, h) = field_rect(j);
            let (x, y, w, h) = (x * k, y * k, w * k, h * k);
            let options = choice_options(i);
            let v = ST.with(|s| s.borrow().choice[i]) as usize;
            g.fill_round(x, y, w, h, 5.0 * k, argb(FIELD, 1.0));
            g.stroke_round(x, y, w, h, 5.0 * k, argb(FIELD_EDGE, 1.0));
            let arrow = 30.0 * k;
            let (cy, s) = (y + h / 2.0, 4.0 * k);
            let (lx, rx) = (x + arrow / 2.0 + 1.5 * k, x + w - arrow / 2.0 - 1.5 * k);
            g.stroke(&[(lx + s / 2.0, cy - s), (lx - s / 2.0, cy), (lx + s / 2.0, cy + s)], argb(MUTED, 1.0), 1.6 * k);
            g.stroke(&[(rx - s / 2.0, cy - s), (rx + s / 2.0, cy), (rx - s / 2.0, cy + s)], argb(MUTED, 1.0), 1.6 * k);
            let name = options.get(v).copied().unwrap_or("?");
            if i == 1 {
                let tw = g.text_width(name, f.body);
                let r = 5.0 * k;
                let dx = x + w / 2.0 - (tw + r * 2.0 + 8.0 * k) / 2.0;
                circle(g, dx + r, y + h / 2.0, r, argb(ACCENTS[v.min(ACCENTS.len() - 1)].1, 1.0));
                g.text(name, f.body, dx + r * 2.0 + 8.0 * k, y, tw + 4.0 * k, h, argb(TEXT, 1.0), 0);
            } else {
                g.text(name, f.body, x + arrow, y, w - arrow * 2.0, h, argb(TEXT, 1.0), 1);
            }
        }
        Ctl::Chart => draw_chart(g, j),
        Ctl::Day => draw_day(g, j),
        Ctl::Button(label) => {
            let (x, y, w, h) = button_rect(j);
            let (x, y, w, h) = (x * k, y * k, w * k, h * k);
            g.fill_round(x, y, w, h, 5.0 * k, argb(accent(), 1.0));
            g.text(label, f.body, x, y, w, h, argb(KNOB_ON, 1.0), 1);
        }
        Ctl::App(_) | Ctl::Blocked(_) => {
            // A quieter button than the accent ones: removing isn't the main thing here.
            let (x, y, w, h) = button_rect(j);
            let (x, y, w, h) = (x * k, y * k, w * k, h * k);
            g.fill_round(x, y, w, h, 5.0 * k, argb(FIELD, 1.0));
            g.stroke_round(x, y, w, h, 5.0 * k, argb(FIELD_EDGE, 1.0));
            g.text("Remove", f.body, x, y, w, h, argb(TEXT, 1.0), 1);
        }
    }
}

const CHART_DOWN: u32 = 0x6FA8FF; // download bars (blue, like the island's graph)
const CHART_UP: u32 = 0xB48CFF; // upload bars (purple)

/// The speed test chart on card j: a legend at the top right, then a pair of bars
/// (download, upload) per test, oldest on the left, scaled to the fastest.
unsafe fn draw_chart(g: &Gfx, j: usize) {
    let k = scale();
    let f = fonts();
    let (x, y, w, h) = card_rect(j);
    let (x, y, w, h) = (x * k, y * k, w * k, h * k);
    let results = speedtest::RESULTS.lock().unwrap();
    // Legend: "■ Download  ■ Upload" on the title's line, at the right.
    let mut lx = x + w - 18.0 * k;
    for (label, color) in [("Upload", CHART_UP), ("Download", CHART_DOWN)] {
        let tw = g.text_width(label, f.desc) + 4.0 * k;
        lx -= tw;
        g.text(label, f.desc, lx, y + 13.0 * k, tw, 22.0 * k, argb(MUTED, 1.0), 0);
        lx -= 12.0 * k;
        g.fill_round(lx, y + 20.0 * k, 8.0 * k, 8.0 * k, 2.0 * k, argb(color, 1.0));
        lx -= 12.0 * k;
    }
    // Bars along the bottom of the card.
    let top = results.iter().map(|e| e.down.max(e.up)).fold(0.0, f64::max).max(0.1);
    let (bx, bw) = (x + 18.0 * k, w - 36.0 * k);
    let (base, bh) = (y + h - 8.0 * k, 24.0 * k);
    let slot = bw / results.len().max(1) as f32;
    let bar = (slot * 0.36).clamp(1.5 * k, 8.0 * k);
    g.line(bx, base, bx + bw, base, argb(0xFFFFFF, 0.10), k);
    for (i, e) in results.iter().rev().enumerate() {
        let sx = bx + i as f32 * slot + slot / 2.0;
        for (n, (v, color)) in [(e.down, CHART_DOWN), (e.up, CHART_UP)].into_iter().enumerate() {
            let hgt = ((v / top) as f32 * bh).max(1.0 * k);
            let left = sx - bar - 0.5 * k + n as f32 * (bar + 1.0 * k);
            g.fill_round(left, base - hgt, bar, hgt, (bar / 3.0).min(2.0 * k), argb(color, 1.0));
        }
    }
}

/// The last 24 hours along the bottom of card j: a bar per quarter hour, green, amber
/// (slow) or red (mostly lost), higher for a longer ping.
unsafe fn draw_day(g: &Gfx, j: usize) {
    let k = scale();
    let (x, y, w, h) = card_rect(j);
    let (bx, bw) = ((x + 18.0) * k, (w - 36.0) * k);
    let (base, bh) = ((y + h - 8.0) * k, 24.0 * k);
    let warn = CONFIG.lock().unwrap().warn_ms as i32;
    let parts = day::parts(96);
    let top = parts.iter().filter_map(|p| p.avg()).max().unwrap_or(0).max(warn) as f32;
    g.line(bx, base, bx + bw, base, argb(0xFFFFFF, 0.10), k);
    let slot = bw / parts.len() as f32;
    for (i, p) in parts.iter().enumerate().filter(|(_, p)| !p.empty()) {
        let ms = p.avg().unwrap_or(0);
        let (hgt, color) = if p.loss() > 50 { (bh, BAD) } else { ((ms as f32 / top * bh).max(k), if ms > warn { SLOW } else { GOOD }) };
        g.fill_round(bx + i as f32 * slot, base - hgt, slot * 0.7, hgt, k, argb(color, 1.0));
    }
}

// ---- Quick server choices (on the server card) ----
const PICKS: [(&str, &str); 3] = [("Google", "8.8.8.8"), ("Cloudflare", "1.1.1.1"), ("Router", "")];
const PICK_W: [f32; 3] = [54.0, 72.0, 54.0];

/// A quick choice's chip on card j: x, y, width, height.
fn pick_rect(j: usize, n: usize) -> (f32, f32, f32, f32) {
    let (x, y, _, _) = card_rect(j);
    let left: f32 = PICK_W[..n].iter().map(|w| w + 6.0).sum();
    (x + 18.0 + left, y + 37.0, PICK_W[n], 21.0)
}

/// The address a quick choice stands for: the router is the one set on this tab, else the Wi-Fi's.
fn pick_value(n: usize) -> Option<String> {
    match PICKS[n].1 {
        "" => {
            let set = CONFIG.lock().unwrap().router.clone();
            if !set.is_empty() {
                return Some(set);
            }
            LAN.lock().unwrap().as_ref().and_then(|l| l.gateway).map(|g| g.to_string())
        }
        ip => Some(ip.to_string()),
    }
}

unsafe fn draw_picks(g: &Gfx, j: usize) {
    let k = scale();
    let f = fonts();
    let host = CONFIG.lock().unwrap().host.clone();
    for n in 0..PICKS.len() {
        let (x, y, w, h) = pick_rect(j, n);
        let (x, y, w, h) = (x * k, y * k, w * k, h * k);
        let value = pick_value(n);
        let chosen = value.as_deref() == Some(host.as_str());
        if chosen {
            g.fill_round(x, y, w, h, h / 2.0, argb(accent(), 1.0));
            g.text(PICKS[n].0, f.desc, x, y, w, h, argb(KNOB_ON, 1.0), 1);
        } else {
            g.fill_round(x, y, w, h, h / 2.0, argb(FIELD, 1.0));
            g.stroke_round(x, y, w, h, h / 2.0, argb(FIELD_EDGE, 1.0));
            let ink = if value.is_some() { TEXT } else { MUTED }; // no router found: greyed out
            g.text(PICKS[n].0, f.desc, x, y, w, h, argb(ink, 1.0), 1);
        }
    }
}

/// Which quick choice is under a point on the current page.
fn pick_at(page: usize, x: f32, y: f32) -> Option<usize> {
    let (j, _) = page_rows(page).find(|(_, r)| matches!(r.ctl, Ctl::Text(0)))?;
    (0..PICKS.len()).find(|&n| {
        let (px, py, pw, ph) = pick_rect(j, n);
        x >= px && x < px + pw && y >= py && y < py + ph
    })
}

/// Which button is under a point on the current page.
fn button_at(page: usize, x: f32, y: f32) -> Option<usize> {
    page_rows(page).find_map(|(j, r)| match r.ctl {
        Ctl::Button(_) => {
            let (bx, by, bw, bh) = button_rect(j);
            (x >= bx && x < bx + bw && y >= by && y < by + bh).then_some(j)
        }
        _ => None,
    })
}

const RULES_MAX: usize = 6; // allowed and blocked apps in all (cards that fit the page)

fn rules_full() -> bool {
    let c = CONFIG.lock().unwrap();
    c.ks_allow.len() + c.ks_block.len() >= RULES_MAX
}

/// Which app row's Remove button is under a point: (on the blocked list, which one).
fn remove_at(page: usize, x: f32, y: f32) -> Option<(bool, usize)> {
    page_rows(page).find_map(|(j, r)| {
        let hit = match r.ctl {
            Ctl::App(n) => (false, n),
            Ctl::Blocked(n) => (true, n),
            _ => return None,
        };
        let (bx, by, bw, bh) = button_rect(j);
        (x >= bx && x < bx + bw && y >= by && y < by + bh).then_some(hit)
    })
}

/// Changes the allowed / blocked apps, saves, and lets the kill switch know.
fn change_rules(edit: impl FnOnce(&mut Config)) {
    let mut cfg = CONFIG.lock().unwrap().clone();
    edit(&mut cfg);
    *CONFIG.lock().unwrap() = cfg.clone();
    save_config(&cfg);
    killswitch::wake();
    unsafe { refresh() };
}

/// "Add app" / "Block app": picks a program and puts it on that list (and off the other).
unsafe fn add_rule(block: bool) {
    if rules_full() {
        return;
    }
    let Some(path) = pick_app(block) else { return };
    set_rule(path, block);
}

/// From the "New app online" card. The list is full: shows it, to make room.
pub unsafe fn block(path: String) {
    if rules_full() {
        open_at(9);
    } else {
        set_rule(path, true);
    }
}

unsafe fn set_rule(path: String, block: bool) {
    change_rules(|c| {
        c.ks_allow.retain(|p| !p.eq_ignore_ascii_case(&path));
        c.ks_block.retain(|p| !p.eq_ignore_ascii_case(&path));
        if block { c.ks_block.push(path) } else { c.ks_allow.push(path) }
    });
    // Blocking works only as administrator (Windows asks). Said no, the app stays on
    // the list and its card says it isn't working yet.
    if block && !apps::exact() {
        apps::restart_as_admin();
    }
}

/// A menu of the apps online now, and "Choose a file..." for any other.
unsafe fn pick_app(block: bool) -> Option<String> {
    const FILE: usize = 1000;
    let taken = {
        let c = CONFIG.lock().unwrap();
        if block { c.ks_block.clone() } else { c.ks_allow.clone() }
    };
    let list: Vec<(String, String)> =
        apps::online().into_iter().filter(|(_, p)| !taken.iter().any(|t| t.eq_ignore_ascii_case(p))).take(40).collect();
    let menu = CreatePopupMenu();
    let head = if list.is_empty() { "No other apps online now" } else { "Online now" };
    AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, wide(head).as_ptr());
    for (n, (name, path)) in list.iter().enumerate() {
        let file = path.rsplit('\\').next().unwrap_or("");
        let label = format!("{name}\t{file}").replace('&', "&&"); // a lone & would underline
        AppendMenuW(menu, MF_STRING, n + 1, wide(&label).as_ptr());
    }
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    AppendMenuW(menu, MF_STRING, FILE, wide("Choose a file...").as_ptr());
    let mut pt: POINT = zeroed();
    GetCursorPos(&mut pt);
    MENU_OPEN.store(true, Relaxed);
    let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTALIGN, pt.x, pt.y, 0, SETTINGS_HWND.load(Relaxed), null()) as usize;
    MENU_OPEN.store(false, Relaxed);
    DestroyMenu(menu);
    match picked {
        0 => None,
        FILE => pick_file(if block { "Never let an app online" } else { "Allow an app online without the VPN" }),
        n => list.into_iter().nth(n - 1).map(|(_, path)| path),
    }
}

/// Picks a program's file.
unsafe fn pick_file(title: &str) -> Option<String> {
    use windows_sys::Win32::UI::Controls::Dialogs::*;
    let mut file = [0u16; 1024];
    let filter = wide("Programs (*.exe)\0*.exe\0");
    let start = wide("C:\\Program Files");
    let title = wide(title);
    let mut ofn: OPENFILENAMEW = zeroed();
    ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = SETTINGS_HWND.load(Relaxed);
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = file.as_mut_ptr();
    ofn.nMaxFile = file.len() as u32;
    ofn.lpstrInitialDir = start.as_ptr();
    ofn.lpstrTitle = title.as_ptr();
    ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
    if GetOpenFileNameW(&mut ofn) == 0 {
        return None; // cancelled
    }
    let len = file.iter().position(|&c| c == 0).unwrap_or(file.len());
    Some(String::from_utf16_lossy(&file[..len]))
}

/// The switches about starting with Windows, just clicked: `i` is 6 (start with
/// Windows) or 13 (start as administrator). Undone if Windows' prompt was declined.
fn start_switch(i: usize) {
    let on = ST.with(|s| s.borrow().toggles[i]);
    // Start with Windows only involves the task when it's being switched off.
    if i == 6 && (on || !signin::on()) {
        return;
    }
    let ok = signin::set(on);
    if ok && i == 6 {
        set_autostart(false); // off altogether, not back to a normal start
    }
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.toggles[13] = signin::on();
        s.toggles[6] = autostart_on();
    });
}
/// What a button does.
fn press(label: &str) {
    if label == "Add app" {
        unsafe { add_rule(false) };
        return;
    }
    if label == "Block app" {
        unsafe { add_rule(true) };
        return;
    }
    if label == "Check now" {
        check::start();
        unsafe { refresh() };
        return;
    }
    if label == "Check updates" {
        update::check_now();
        return;
    }
    if label == "Update now" {
        update::install();
        return;
    }
    if label == "Open list" {
        update::open_page("/blob/main/CHANGELOG.md");
        return;
    }
    if label == "Open GitHub" {
        update::open_page("");
        return;
    }
    if label == "Open folder" {
        files::open_folder();
        return;
    }
    if label == "Save file" {
        unsafe { report::save() };
        return;
    }
    if label == "Open leak log" {
        leak::open_log();
        return;
    }
    if label == "Open log" {
        outage::open_log();
        return;
    }
    if label == "Turn on" {
        apps::restart_as_admin(); // if Windows' prompt is declined, nothing changes
        return;
    }
    alert(
        "Test alert".into(),
        "Ping Island alerts work. Real alerts look like this.".into(),
        GOOD,
    );
}

// ---- Text boxes ----
/// The text box of card `j` is scrolled (partly) under the page title.
fn under_title(j: usize) -> bool {
    field_rect(j).1 + 6.0 < HEADER_H
}
unsafe fn place_edits(hwnd: HWND) {
    let k = scale();
    let (page, edits) = ST.with(|s| (s.borrow().page, s.borrow().edits));
    for (i, &edit) in edits.iter().enumerate() {
        let spot = page_rows(page).find(|(_, r)| matches!(r.ctl, Ctl::Text(e) if e == i)).map(|(j, _)| j);
        match spot {
            Some(j) => {
                let (x, y, w, h) = field_rect(j);
                let eh = 20.0;
                SetWindowPos(
                    edit,
                    null_mut(),
                    ((x + 10.0) * k) as i32,
                    ((y + (h - eh) / 2.0) * k) as i32,
                    ((w - 20.0) * k) as i32,
                    (eh * k) as i32,
                    SWP_NOZORDER | SWP_NOREDRAW,
                );
                // Partly under the title: hidden, and draw_control() draws its text instead.
                if !under_title(j) {
                    ShowWindow(edit, SW_SHOWNA);
                    InvalidateRect(edit, null(), 1);
                } else {
                    ShowWindow(edit, SW_HIDE);
                }
            }
            None => {
                ShowWindow(edit, SW_HIDE);
            }
        }
    }
    let _ = hwnd;
}

unsafe fn edit_text(edit: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = GetWindowTextW(edit, buf.as_mut_ptr(), buf.len() as i32);
    String::from_utf16_lossy(&buf[..n.max(0) as usize]).trim().to_string()
}

/// A server's name from its text box. Out of a link only the name stays, in the box too.
unsafe fn host_text(edit: HWND) -> String {
    let text = edit_text(edit);
    let name = host_name(&text).to_string();
    if name != text {
        SetWindowTextW(edit, wide(&name).as_ptr());
    }
    name
}

/// Reads every control and applies the result.
unsafe fn apply(hwnd: HWND) {
    let page = ST.with(|s| s.borrow().page);
    let cards = page_rows(page).count();
    let (edits, value, toggles, choice) = ST.with(|s| (s.borrow().edits, s.borrow().value, s.borrow().toggles, s.borrow().choice));
    let mut cfg = CONFIG.lock().unwrap().clone();
    let host = host_text(edits[0]);
    if host.is_empty() {
        SetWindowTextW(edits[0], wide(&cfg.host).as_ptr()); // never leave it blank
    } else {
        cfg.host = host;
    }
    cfg.vpn_match = edit_text(edits[1]);
    cfg.router = host_text(edits[2]);
    cfg.more_hosts = [host_text(edits[4]), host_text(edits[5])];
    let dns_name = host_text(edits[3]);
    if dns_name.is_empty() {
        SetWindowTextW(edits[3], wide(&cfg.dns_name).as_ptr()); // never leave it blank
    } else {
        cfg.dns_name = dns_name;
    }
    cfg.interval_s = value[0];
    cfg.warn_ms = value[1];
    cfg.graph_min = value[2];
    cfg.see_through = value[3];
    cfg.month_day = value[4];
    match usage::parse_limit(&edit_text(edits[6])) {
        Some(mb) => cfg.limit_mb = mb,
        None => _ = SetWindowTextW(edits[6], wide(&usage::limit_gb(cfg.limit_mb)).as_ptr()), // not a number
    }
    cfg.bar_traffic = toggles[0];
    cfg.alert_vpn = toggles[1];
    cfg.alert_offline = toggles[2];
    cfg.alert_slow = toggles[3];
    cfg.alert_windows = toggles[4];
    cfg.alert_dns = toggles[5];
    cfg.kill_switch = toggles[7];
    cfg.tooltips = toggles[8];
    cfg.alert_weak = toggles[9];
    cfg.alert_router = toggles[10];
    cfg.alert_daily = toggles[11];
    cfg.ks_keep = toggles[12];
    cfg.alert_weekly = toggles[14];
    cfg.auto_check = toggles[15];
    cfg.check_updates = toggles[16];
    cfg.show_router = toggles[17];
    cfg.alert_busy = toggles[18];
    cfg.alert_leak = toggles[19];
    cfg.alert_place = toggles[20];
    cfg.alert_newapp = toggles[21];
    cfg.alert_hotspot = toggles[22];
    if toggles[6] != autostart_on() {
        set_autostart(toggles[6]); // kept in Windows' startup list, not in the ini
    }
    cfg.position = choice[0];
    cfg.accent = choice[1];
    cfg.theme = choice[2];
    cfg.open_click = choice[3] == 1;
    cfg.screen = screen_picked(choice[4]);
    let screen = cfg.screen;
    apply_config(cfg);
    let place = screen_choice(screen); // the list may have got shorter
    ST.with(|s| s.borrow_mut().choice[4] = place);
    // A card came or went (the monthly limit's): the text boxes move with theirs.
    if page_rows(page).count() != cards {
        place_edits(hwnd);
    }
    InvalidateRect(hwnd, null(), 0);
}

// ---- Sliders ----
fn slider_value(i: usize, track_x: f32, track_w: f32, mouse_x: f32) -> u32 {
    let def = &SLIDERS[i];
    let t = ((mouse_x - track_x) / track_w).clamp(0.0, 1.0);
    let raw = def.min as f32 + t * (def.max - def.min) as f32;
    let snapped = ((raw - def.min as f32) / def.step as f32).round() as u32 * def.step + def.min;
    snapped.clamp(def.min, def.max)
}

/// Which slider (index, row slot) is under a point on the current page.
fn slider_at(page: usize, x: f32, y: f32) -> Option<(usize, usize)> {
    page_rows(page).find_map(|(j, r)| match r.ctl {
        Ctl::Slider(i) => {
            let (tx, ty, tw) = track(j);
            (x >= tx - 12.0 && x <= tx + tw + 12.0 && (y - ty).abs() <= 14.0).then_some((i, j))
        }
        _ => None,
    })
}

/// Which switch's card is under a point on the current page (the whole card is clickable).
fn toggle_at(page: usize, x: f32, y: f32) -> Option<usize> {
    page_rows(page).find_map(|(j, r)| match r.ctl {
        Ctl::Toggle(i) => {
            let (cx, cy, cw, ch) = card_rect(j);
            (x >= cx && x < cx + cw && y >= cy && y < cy + ch).then_some(i)
        }
        _ => None,
    })
}

/// Which choice is under a point, and which way to step (-1 on its left part, else +1).
fn choice_at(page: usize, x: f32, y: f32) -> Option<(usize, i32)> {
    page_rows(page).find_map(|(j, r)| match r.ctl {
        Ctl::Choice(i) => {
            let (fx, fy, fw, fh) = field_rect(j);
            (x >= fx && x < fx + fw && y >= fy && y < fy + fh).then_some((i, if x < fx + 40.0 { -1 } else { 1 }))
        }
        _ => None,
    })
}

fn nav_at(x: f32, y: f32) -> Option<usize> {
    (0..PAGES.len()).find(|&i| {
        let (nx, ny, nw, nh) = nav_rect(i);
        x >= nx && x < nx + nw && y >= ny && y < ny + nh
    })
}

fn mouse_pos(lp: LPARAM) -> (f32, f32) {
    let k = scale();
    ((lp & 0xFFFF) as i16 as f32 / k, ((lp >> 16) & 0xFFFF) as i16 as f32 / k)
}

unsafe fn drag_thumb(hwnd: HWND, y: f32) {
    let Some(grab) = ST.with(|s| s.borrow().grab) else { return };
    let Some((_, _, _, len)) = thumb() else { return };
    let room = view().1 - HEADER_H - 8.0 - len;
    scroll_to(hwnd, (y - grab - HEADER_H) / room.max(1.0) * scroll_max());
}

unsafe fn drag_to(hwnd: HWND, x: f32) {
    let page = ST.with(|s| s.borrow().page);
    let Some(i) = ST.with(|s| s.borrow().drag) else { return };
    let Some(j) = page_rows(page).find(|(_, r)| matches!(r.ctl, Ctl::Slider(n) if n == i)).map(|(j, _)| j) else {
        return;
    };
    let (tx, _, tw) = track(j);
    let v = slider_value(i, tx, tw, x);
    ST.with(|s| s.borrow_mut().value[i] = v);
    InvalidateRect(hwnd, null(), 0);
}

// ---- Window ----
pub unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => paint(hwnd),
        WM_ERASEBKGND => return 1,
        WM_CTLCOLOREDIT => {
            let dc = wp as HDC;
            SetTextColor(dc, colorref(TEXT));
            SetBkColor(dc, colorref(FIELD));
            return field_brush() as LRESULT;
        }
        WM_SIZE => {
            if wp != SIZE_MINIMIZED as usize {
                let k = scale();
                let size = ((lp & 0xFFFF) as f32 / k, ((lp >> 16) & 0xFFFF) as f32 / k);
                ST.with(|s| s.borrow_mut().view = size);
                if SETTINGS_HWND.load(Relaxed) == hwnd {
                    let max = scroll_max();
                    ST.with(|s| {
                        let mut s = s.borrow_mut();
                        s.scroll = s.scroll.min(max);
                    });
                    place_edits(hwnd);
                    InvalidateRect(hwnd, null(), 0);
                }
            }
        }
        WM_GETMINMAXINFO => {
            let k = scale();
            let (w, h) = frame(MIN_W * k, MIN_H * k);
            (*(lp as *mut MINMAXINFO)).ptMinTrackSize = POINT { x: w, y: h };
        }
        WM_EXITSIZEMOVE => remember_size(hwnd),
        WM_MOUSEWHEEL => {
            let notches = ((wp >> 16) & 0xFFFF) as i16 as f32 / 120.0;
            let at = ST.with(|s| s.borrow().scroll);
            scroll_to(hwnd, at - notches * CARD_STEP);
        }
        WM_LBUTTONDOWN => {
            let (x, y) = mouse_pos(lp);
            let page = ST.with(|s| s.borrow().page);
            // The scroll bar: drag the thumb, or click beside it to jump there.
            if let Some((_, ty, _, th)) = thumb().filter(|t| x >= t.0 - 5.0 && y >= HEADER_H) {
                SetFocus(hwnd);
                let on = y >= ty && y < ty + th;
                ST.with(|s| s.borrow_mut().grab = Some(if on { y - ty } else { th / 2.0 }));
                SetCapture(hwnd);
                drag_thumb(hwnd, y);
                InvalidateRect(hwnd, null(), 0);
                return 0;
            }
            // Cards scrolled under the title can't be clicked there.
            if x >= SIDEBAR_W && y < HEADER_H {
                SetFocus(hwnd);
                return 0;
            }
            if let Some(i) = nav_at(x, y) {
                SetFocus(hwnd); // leaves any text box, which applies it
                ST.with(|s| {
                    let mut s = s.borrow_mut();
                    (s.page, s.scroll) = (i, 0.0);
                });
                place_edits(hwnd);
                InvalidateRect(hwnd, null(), 0);
            } else if let Some((i, _)) = slider_at(page, x, y) {
                SetFocus(hwnd);
                ST.with(|s| s.borrow_mut().drag = Some(i));
                SetCapture(hwnd);
                drag_to(hwnd, x);
            } else if let Some((block, n)) = remove_at(page, x, y) {
                SetFocus(hwnd);
                change_rules(|c| {
                    let list = if block { &mut c.ks_block } else { &mut c.ks_allow };
                    if n < list.len() {
                        list.remove(n);
                    }
                });
            } else if let Some(j) = button_at(page, x, y) {
                let row = page_rows(page).nth(j); // before the cards can move (a text box being left)
                SetFocus(hwnd);
                if let Some((_, Row { ctl: Ctl::Button(label), .. })) = row {
                    press(label);
                }
            } else if let Some(n) = pick_at(page, x, y) {
                SetFocus(hwnd);
                if let Some(value) = pick_value(n) {
                    let edit = ST.with(|s| s.borrow().edits[0]);
                    SetWindowTextW(edit, wide(&value).as_ptr());
                    apply(hwnd);
                }
            } else if let Some((i, step)) = choice_at(page, x, y) {
                SetFocus(hwnd);
                let n = choice_options(i).len() as i32;
                ST.with(|s| {
                    let mut s = s.borrow_mut();
                    s.choice[i] = (s.choice[i] as i32 + step).rem_euclid(n) as u32;
                });
                apply(hwnd);
            } else if let Some(i) = toggle_at(page, x, y) {
                SetFocus(hwnd);
                ST.with(|s| {
                    let mut s = s.borrow_mut();
                    s.toggles[i] = !s.toggles[i];
                });
                if i == 6 || i == 13 {
                    start_switch(i);
                }
                // Off, with a block an earlier copy left: lifting it needs administrator.
                if i == 7 && !ST.with(|s| s.borrow().toggles[7]) && !killswitch::lift_kept() {
                    ST.with(|s| s.borrow_mut().toggles[7] = true);
                }
                apply(hwnd);
                killswitch::wake();
                // The kill switch needs administrator: switching it on in a normal copy
                // restarts the widget as administrator (Windows asks first). Said no: back off.
                if i == 7 && ST.with(|s| s.borrow().toggles[7]) && !apps::exact() && !killswitch::kept() && !apps::restart_as_admin() {
                    ST.with(|s| s.borrow_mut().toggles[7] = false);
                    apply(hwnd);
                }
            } else {
                SetFocus(hwnd);
            }
        }
        WM_MOUSEMOVE => {
            let (x, y) = mouse_pos(lp);
            if ST.with(|s| s.borrow().grab.is_some()) {
                drag_thumb(hwnd, y);
            } else if ST.with(|s| s.borrow().drag.is_some()) {
                drag_to(hwnd, x);
            } else {
                let hover = nav_at(x, y);
                if ST.with(|s| std::mem::replace(&mut s.borrow_mut().hover, hover)) != hover {
                    InvalidateRect(hwnd, null(), 0);
                }
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                TrackMouseEvent(&mut tme);
            }
        }
        WM_LBUTTONUP => {
            if ST.with(|s| s.borrow_mut().grab.take()).is_some() {
                ReleaseCapture();
                InvalidateRect(hwnd, null(), 0);
            }
            if ST.with(|s| s.borrow_mut().drag.take()).is_some() {
                ReleaseCapture();
                apply(hwnd);
            }
        }
        WM_CAPTURECHANGED => {
            ST.with(|s| s.borrow_mut().grab = None);
            if ST.with(|s| s.borrow_mut().drag.take()).is_some() {
                apply(hwnd);
            }
        }
        WM_MOUSELEAVE => {
            ST.with(|s| s.borrow_mut().hover = None);
            InvalidateRect(hwnd, null(), 0);
        }
        WM_COMMAND => {
            let (id, code) = (wp & 0xFFFF, (wp >> 16) & 0xFFFF);
            if id >= EDIT_ID_BASE {
                if code == EN_KILLFOCUS {
                    apply(hwnd);
                }
                if code == EN_SETFOCUS || code == EN_KILLFOCUS {
                    InvalidateRect(hwnd, null(), 0);
                }
            } else if id == 1 {
                SetFocus(hwnd); // Enter: leave the text box, which applies it
            } else if id == 2 {
                PostMessageW(hwnd, WM_CLOSE, 0, 0); // Esc
            }
        }
        WM_CLOSE => {
            SetFocus(hwnd);
            remember_size(hwnd);
            DestroyWindow(hwnd);
        }
        WM_DESTROY => SETTINGS_HWND.store(null_mut(), Relaxed),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    0
}

const STYLE: u32 = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN;

/// The window's outer size for an inside of w x h (real pixels).
unsafe fn frame(w: f32, h: f32) -> (i32, i32) {
    let mut r = RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
    AdjustWindowRectEx(&mut r, STYLE, 0, 0);
    (r.right - r.left, r.bottom - r.top)
}

/// Keeps the size for next time (not that of a maximised or minimised window).
unsafe fn remember_size(hwnd: HWND) {
    if IsZoomed(hwnd) != 0 || IsIconic(hwnd) != 0 {
        return;
    }
    let (w, h) = view();
    let mut cfg = CONFIG.lock().unwrap().clone();
    if (cfg.set_w, cfg.set_h) != (w.round() as u32, h.round() as u32) {
        (cfg.set_w, cfg.set_h) = (w.round() as u32, h.round() as u32);
        *CONFIG.lock().unwrap() = cfg.clone();
        save_config(&cfg);
    }
}

/// The settings window is open.
pub fn is_open() -> bool {
    !SETTINGS_HWND.load(Relaxed).is_null()
}

/// The tab settings is open on, if it's open.
pub fn open_page() -> Option<usize> {
    is_open().then(|| ST.with(|s| s.borrow().page))
}

/// Opens settings on a given tab.
pub unsafe fn open_at(page: usize) {
    open();
    let hwnd = SETTINGS_HWND.load(Relaxed);
    if !hwnd.is_null() {
        ST.with(|s| {
            let mut s = s.borrow_mut();
            (s.page, s.scroll) = (page.min(PAGES.len() - 1), 0.0);
        });
        place_edits(hwnd);
        InvalidateRect(hwnd, null(), 0);
    }
}

pub unsafe fn open() {
    let existing = SETTINGS_HWND.load(Relaxed);
    if !existing.is_null() {
        ShowWindow(existing, SW_RESTORE);
        SetForegroundWindow(existing);
        return;
    }
    let f = fonts();
    let cfg = CONFIG.lock().unwrap().clone();
    let snap = |i: usize, v: u32| slider_value(i, 0.0, 1.0, (v.saturating_sub(SLIDERS[i].min)) as f32 / (SLIDERS[i].max - SLIDERS[i].min) as f32);
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.page = 0;
        s.scroll = 0.0;
        s.grab = None;
        s.hover = None;
        s.drag = None;
        s.value = [snap(0, cfg.interval_s), snap(1, cfg.warn_ms), snap(2, cfg.graph_min), snap(3, cfg.see_through), snap(4, cfg.month_day)];
        s.toggles = [cfg.bar_traffic, cfg.alert_vpn, cfg.alert_offline, cfg.alert_slow, cfg.alert_windows, cfg.alert_dns, autostart_on(), cfg.kill_switch, cfg.tooltips, cfg.alert_weak, cfg.alert_router, cfg.alert_daily, cfg.ks_keep, signin::on(), cfg.alert_weekly, cfg.auto_check, cfg.check_updates, cfg.show_router, cfg.alert_busy, cfg.alert_leak, cfg.alert_place, cfg.alert_newapp, cfg.alert_hotspot];
        s.choice = [cfg.position, cfg.accent, cfg.theme, cfg.open_click as u32, screen_choice(cfg.screen)];
    });

    let k = scale();
    let mut wa: RECT = zeroed();
    SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut wa as *mut RECT as *mut c_void, 0);
    // As big as last time, if the screen has room for it.
    let (w, h) = frame((cfg.set_w as f32).max(MIN_W) * k, (cfg.set_h as f32).max(MIN_H) * k);
    let (w, h) = (w.min(wa.right - wa.left), h.min(wa.bottom - wa.top));
    let hwnd = CreateWindowExW(
        0,
        wide("PingIslandSettings").as_ptr(),
        wide("Ping Island Settings").as_ptr(),
        STYLE,
        (wa.left + wa.right - w) / 2,
        (wa.top + wa.bottom - h) / 2,
        w,
        h,
        null_mut(),
        null_mut(),
        hinst(),
        null(),
    );
    SETTINGS_HWND.store(hwnd, Relaxed);

    title_bar(hwnd);
    SendMessageW(hwnd, WM_SETICON, 0, app_icon(SM_CXSMICON) as LPARAM);
    SendMessageW(hwnd, WM_SETICON, 1, app_icon(SM_CXICON) as LPARAM);

    let texts = [cfg.host.clone(), cfg.vpn_match.clone(), cfg.router.clone(), cfg.dns_name.clone(), cfg.more_hosts[0].clone(), cfg.more_hosts[1].clone(), usage::limit_gb(cfg.limit_mb)];
    let mut edits = [null_mut(); 7];
    for (i, text) in texts.iter().enumerate() {
        edits[i] = CreateWindowExW(
            0,
            wide("EDIT").as_ptr(),
            wide(text).as_ptr(),
            WS_CHILD | WS_TABSTOP | ES_AUTOHSCROLL as u32,
            0,
            0,
            10,
            10,
            hwnd,
            (EDIT_ID_BASE + i) as HMENU,
            hinst(),
            null(),
        );
        SendMessageW(edits[i], WM_SETFONT, f.edit as WPARAM, 1);
    }
    ST.with(|s| s.borrow_mut().edits = edits);
    place_edits(hwnd);

    ShowWindow(hwnd, SW_SHOW);
    SetForegroundWindow(hwnd);
    SetFocus(hwnd);
}

/// Called when new ping / VPN data arrives, so the "Found now" card stays current.
/// The kill switch was switched from the island: show the switch as it is now.
pub fn sync_kill_switch() {
    let on = CONFIG.lock().unwrap().kill_switch;
    ST.with(|s| s.borrow_mut().toggles[7] = on);
    unsafe { refresh() };
}

/// Answered on a welcome card: show those switches as they are now.
pub fn sync_welcome() {
    let checks = CONFIG.lock().unwrap().check_updates;
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.toggles[6] = autostart_on();
        s.toggles[16] = checks;
    });
    unsafe { refresh() };
}

pub unsafe fn refresh() {
    let hwnd = SETTINGS_HWND.load(Relaxed);
    if !hwnd.is_null() {
        InvalidateRect(hwnd, null(), 0);
    }
}
