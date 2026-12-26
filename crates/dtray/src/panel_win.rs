// SPDX-License-Identifier: MIT OR Apache-2.0

//! dtray's panel on Windows (dstack #507, one click model #565): the window
//! either mouse button on the tray icon opens; the icon has no native menu.
//! Thin Win32 glue over [`dtray::panel`], which decides where the window
//! goes ([`panel::place`]: next to the icon, inside the work area of the
//! icon's monitor, a scroll bar when the content is taller) and everything
//! it shows ([`panel::content`]: the summary and version, a row per device
//! with its line, its Output picker (`Plays on` / `Captures`), dsend's
//! volume, its Latency picker and a dasio instance's "dasio settings…"
//! button; the Switches section; start at sign-in, Copy status and Quit
//! dtray).
//!
//! An Output pick sends `app output <n> <name>` to the device
//! ([`dtray::output::request`]) or writes a far dsend's pick file
//! (`pick.rs`); every other click becomes a [`Command`] ([`commands`]),
//! which the tray carries out (`Tray::act`: the latency write, the
//! switch's subscriptions, the dasio settings window, the Run value, the
//! clipboard, the end).
//!
//! The window is per-monitor DPI aware (v2) on its own: it is created, and
//! every call that reads or sets its geometry runs, under that thread
//! context ([`Dpi`]), while dtray's other windows (the dasio settings
//! window with its fixed layout) stay DPI unaware. It is a flyout:
//! it opens in front of every window and stays topmost while open
//! ([`bring_up`]), and hides when it loses the focus, on Esc, and on a
//! second click.
//! On the thread of the tray's message loop; outside the mutation gate,
//! as `win.rs`.

use std::cell::RefCell;
use std::time::{Duration, Instant};

mod build;
mod layout;
mod pick;
pub mod rename;

use dtray::discover::Local;
use dtray::model::Colour;
use dtray::panel::{self, Command, Content, ContentShape, Rect, scaled, scroll_to};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::DwmFlush;
use windows_sys::Win32::Graphics::Gdi::{
    COLOR_WINDOW, COLOR_WINDOWTEXT, CreateFontIndirectW, GetSysColor, GetSysColorBrush, HDC, HFONT,
    RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RDW_UPDATENOW, RedrawWindow, SetBkColor,
    SetTextColor,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::SetScrollInfo;
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
    SetThreadDpiAwarenessContext, SystemParametersInfoForDpi,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CB_GETDROPPEDSTATE, CreateWindowExW, DefWindowProcW, GetCursorPos, GetDlgCtrlID, GetScrollInfo,
    HWND_TOPMOST, IDC_ARROW, IsChild, IsDialogMessageW, IsWindowVisible, LoadCursorW, MSG,
    NONCLIENTMETRICSW, RegisterClassW, SB_BOTTOM, SB_LINEDOWN, SB_LINEUP, SB_PAGEDOWN, SB_PAGEUP,
    SB_THUMBTRACK, SB_TOP, SB_VERT, SCROLLINFO, SIF_PAGE, SIF_POS, SIF_RANGE,
    SPI_GETNONCLIENTMETRICS, SW_HIDE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SendMessageW,
    SetForegroundWindow, SetWindowPos, SetWindowTextW, ShowWindow, WA_INACTIVE, WM_ACTIVATE,
    WM_CLOSE, WM_COMMAND, WM_CTLCOLORSTATIC, WM_DPICHANGED, WM_MOUSEWHEEL, WM_SETFONT, WM_VSCROLL,
    WNDCLASSW, WS_BORDER, WS_CHILD, WS_CLIPCHILDREN, WS_EX_COMPOSITED, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE, WS_VSCROLL,
};
use wstack_tray::Place;

/// The window's class.
const CLASS: &str = "dtray-panel";
/// Esc in the window (`IsDialogMessageW`'s `IDCANCEL`).
const IDCANCEL_ID: usize = 2;
/// A static's styles: `SS_LEFT` (wraps), `SS_NOPREFIX` (0x80: an `&`
/// shows as itself) and `SS_EDITCONTROL` (0x2000: it wraps as a multiline
/// edit control, so a word longer than the line breaks inside it rather
/// than running past the panel; `text_height` measures the same way with
/// `DT_EDITCONTROL`, dstack #507).
const TEXT: u32 = 0x80 | 0x2000;

/// The content's width, DIPs.
const WIDTH: i32 = 460;
/// The margin around the content and between a row's parts, DIPs.
const MARGIN: i32 = 12;
/// Between two rows, DIPs.
const ROW_GAP: i32 = 14;
/// Between the panel and the icon, DIPs.
const GAP: i32 = 8;
/// A picker's label's width, DIPs ("Latency:").
const LABEL: i32 = 64;
/// A button's height, and a footer button's width, DIPs.
const BUTTON_H: i32 = 26;
const BUTTON_W: i32 = 128;
/// A wheel notch's scroll, DIPs.
const WHEEL: i32 = 48;
/// A click on the icon that comes this soon after the panel hid itself
/// (that click took its focus) only closes it.
const REOPEN: Duration = Duration::from_millis(300);

// Control ids. The header's:
const ID_HEADER: usize = 100;
const ID_VERSION: usize = 101;
const ID_EMPTY: usize = 102;
// The Switches section's head and the switch file's error:
const ID_SW_HEAD: usize = 200;
const ID_SW_ERR: usize = 201;
// The footer's:
const ID_SIGN_IN: usize = 300;
const ID_SIGN_NOTE: usize = 301;
const ID_FOOT_SETTINGS: usize = 302;
const ID_COPY: usize = 303;
const ID_QUIT: usize = 304;
const ID_QUIT_NOTE: usize = 305;
/// The PC's mDNS hub's line and its install button (dstack #612).
const ID_HUB: usize = 306;
const ID_HUB_INSTALL: usize = 307;
// Each row's, from ROW + ROW_IDS x its index:
const ROW: usize = 1000;
const TITLE: usize = 0;
const LINE: usize = 1;
const PLAYS: usize = 2;
const WARN: usize = 3;
const LABEL_ID: usize = 4;
const PICK: usize = 5;
const VOLUME: usize = 6;
const LAT_LABEL: usize = 7;
const LAT_PICK: usize = 8;
const SETTINGS: usize = 9;
/// A far row's "Rename…" button (dstack #543's rename dialog, shape v3,
/// dcontroller#217: `panel_win/rename.rs`).
const RENAME: usize = 10;
/// The ids a row takes (11 is spare).
const ROW_IDS: usize = 12;
// Each switch's, from SWITCH + SW_IDS x its index (WM_COMMAND's id is 16
// bits: room for thousands of rows and switches below 65536):
const SWITCH: usize = 40_000;
const SW_TEXT: usize = 0;
const SW_PICK: usize = 1;
const SW_NOTE: usize = 2;
const SW_IDS: usize = 4;

/// The label beside a device's Output picker.
const OUTPUT_LABEL: &str = "Output:";
/// The label beside a device's Latency picker, and its text while the
/// device's settings are not read.
const LATENCY_LABEL: &str = "Latency:";
const LATENCY_UNKNOWN: &str = "Latency: not known";
const SETTINGS_TEXT: &str = "dasio settings\u{2026}";
const SIGN_IN_TEXT: &str = "Start dtray at sign-in";
const RENAME_TEXT: &str = "Rename\u{2026}";

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    /// The clicks the tray carries out ([`commands`]).
    static COMMANDS: RefCell<Vec<Command>> = const { RefCell::new(Vec::new()) };
    /// A far row's "Rename…" clicked: its dialog to open ([`take_rename`]).
    static RENAME_ASKED: RefCell<Option<dtray::panel::rename::RenameRow>> =
        const { RefCell::new(None) };
}

struct State {
    hwnd: HWND,
    font: HFONT,
    bold: HFONT,
    dpi: u32,
    /// What the panel shows and the shape its controls were built for.
    content: Content,
    shape: Option<ContentShape>,
    /// The devices of the rows (an Output pick's port).
    devices: Vec<Local>,
    /// The icon's rectangle the panel was placed at (physical pixels).
    anchor: Rect,
    /// The content's height and the scroll position, physical pixels.
    content_h: i32,
    pos: i32,
    /// When the panel last hid itself on losing the focus.
    hidden_at: Option<Instant>,
    /// The last Output pick not reported yet: its row's name, item and
    /// time (`panel::shown_selection`, dstack #543).
    pending: Option<(String, usize, Instant)>,
}

/// The thread's DPI awareness set while it lives, the one before put back
/// after (dtray's other windows are DPI unaware).
pub struct Dpi(DPI_AWARENESS_CONTEXT);

impl Dpi {
    /// Per-monitor v2.
    pub fn per_monitor() -> Dpi {
        Dpi::enter(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
    }

    /// What it was before `outer`.
    pub fn before(outer: DPI_AWARENESS_CONTEXT) -> Dpi {
        Dpi::enter(outer)
    }

    /// The one that comes back when this ends.
    pub fn outer(&self) -> DPI_AWARENESS_CONTEXT {
        self.0
    }

    fn enter(context: DPI_AWARENESS_CONTEXT) -> Dpi {
        // SAFETY: plain call; the previous context is put back on drop.
        Dpi(unsafe { SetThreadDpiAwarenessContext(context) })
    }
}

impl Drop for Dpi {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the context SetThreadDpiAwarenessContext returned.
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn rect_of(r: RECT) -> Rect {
    Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

/// The panel's handle when it exists.
fn hwnd() -> Option<HWND> {
    STATE.with(|s| s.try_borrow().ok()?.as_ref().map(|st| st.hwnd))
}

/// Whether the panel shows (the tray reads its content only then).
pub fn visible() -> bool {
    // SAFETY: our own window.
    hwnd().is_some_and(|h| unsafe { IsWindowVisible(h) } != 0)
}

/// The clicks since the last call, for the tray to carry out
/// (`Tray::act`).
pub fn commands() -> Vec<Command> {
    COMMANDS.with(|c| std::mem::take(&mut *c.borrow_mut()))
}

/// The far row whose "Rename…" was clicked since the last call: the
/// message loop opens its dialog ([`rename::open`]).
pub fn take_rename() -> Option<dtray::panel::rename::RenameRow> {
    RENAME_ASKED.with(|r| r.borrow_mut().take())
}

fn ask(cmd: Command) {
    COMMANDS.with(|c| c.borrow_mut().push(cmd));
}

/// A click on the icon, either button: opens the panel next to `icon`
/// (its place in physical pixels), or closes it when it is open. `content` and `devices` are
/// the tray's last tick.
pub fn toggle(
    icon: Place,
    content: impl FnOnce() -> Content,
    devices: &[Local],
) -> Result<(), String> {
    let _dpi = Dpi::per_monitor();
    if visible() {
        hide();
        return Ok(());
    }
    let just_hid = STATE.with(|s| {
        s.try_borrow().ok().and_then(|s| {
            s.as_ref()
                .and_then(|st| st.hidden_at)
                .map(|t| t.elapsed() < REOPEN)
        })
    });
    if just_hid == Some(true) {
        return Ok(());
    }
    let anchor = anchor_of(icon);
    if hwnd().is_none() {
        create(anchor)?;
    }
    let content = content();
    with_state(|st| {
        st.anchor = anchor;
        st.pos = 0;
        st.hidden_at = None;
        st.devices = devices.to_vec();
        // Placed at the new anchor even when nothing changed.
        if !build::update(st, content) {
            layout::layout(st);
        }
    });
    if let Some(h) = hwnd() {
        bring_up(h);
    }
    Ok(())
}

/// Shows the panel in FRONT of every window, a full-screen one included
/// (dstack #507: on the FOH notebook a click left v0.6.230's panel unseen
/// over a full-screen app, though it was in the window list; on a test PC
/// the first open after start was foreground and topmost in Win32's view
/// but off the screen for seconds, a reopen showed at once).
///
/// The order is the tray pattern: the foreground is taken first, while
/// the shell's grant for the click on our icon holds (a tray app may set
/// the foreground only in its click handling), then the window is shown
/// at the top of the topmost band (`HWND_TOPMOST` with `SWP_SHOWWINDOW`;
/// a plain `ShowWindow` keeps the z-order the hidden window had), made
/// the foreground again now that it is visible, painted at once
/// (`RDW_UPDATENOW`: the statics too) and handed to the compositor
/// (`DwmFlush`), so the first frame after the click holds it. It stays
/// topmost while open and hides when it loses the focus (`WM_ACTIVATE`).
/// A refused foreground leaves it shown topmost, without the focus (tray
/// mode has no log to say so).
fn bring_up(h: HWND) {
    // SAFETY: our own window; plain calls.
    unsafe {
        SetForegroundWindow(h);
        SetWindowPos(
            h,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        SetForegroundWindow(h);
        RedrawWindow(
            h,
            std::ptr::null(),
            std::ptr::null_mut(),
            RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN | RDW_UPDATENOW,
        );
        DwmFlush();
    }
}

/// The tray's tick while the panel shows: its content again.
pub fn feed(content: Content, devices: &[Local]) {
    if !visible() {
        return;
    }
    let _dpi = Dpi::per_monitor();
    with_state(|st| {
        // An open list stays as it is until it closes: a new layout or a
        // rebuilt row would close it under the user's pick.
        if any_dropped(st) {
            return;
        }
        st.devices = devices.to_vec();
        // Laid out only when something changed (dstack #565).
        let _laid_out = build::update(st, content);
    });
}

/// Every picker's id (Output, Latency and the switches').
fn pickers(c: &Content) -> Vec<usize> {
    let rows = c.rows.iter().enumerate().flat_map(|(i, r)| {
        let base = ROW + i * ROW_IDS;
        let out = r.output.as_ref().map(|_| base + PICK);
        let lat = r
            .latency
            .as_ref()
            .filter(|l| !l.choices.is_empty())
            .map(|_| base + LAT_PICK);
        out.into_iter().chain(lat)
    });
    let switches = (0..c.switches.len()).map(|j| SWITCH + j * SW_IDS + SW_PICK);
    rows.chain(switches).collect()
}

/// Whether a picker's list is open.
fn any_dropped(st: &State) -> bool {
    pickers(&st.content).into_iter().any(|id| {
        // SAFETY: our combobox.
        unsafe { SendMessageW(item(st.hwnd, id), CB_GETDROPPEDSTATE, 0, 0) != 0 }
    })
}

/// The panel's keyboard handling (Tab, Esc): `true` when the message was
/// its own and is handled.
///
/// The wheel over the panel or one of its controls scrolls the panel: a
/// closed picker never takes it (Windows sends the wheel to the control
/// under the cursor, and the picker would change its item). An open list
/// (not a child of the panel) still scrolls itself.
pub fn dialog_message(msg: &MSG) -> bool {
    let Some(h) = hwnd().filter(|_| visible()) else {
        return false;
    };
    // SAFETY: plain call on our window.
    let ours = msg.hwnd == h || unsafe { IsChild(h, msg.hwnd) } != 0;
    if msg.message == WM_MOUSEWHEEL && ours {
        let delta = i32::from((msg.wParam >> 16) as u16 as i16);
        let _dpi = Dpi::per_monitor();
        with_state(|st| wheel(st, delta));
        return true;
    }
    // SAFETY: our window and a message GetMessageW filled.
    unsafe { IsDialogMessageW(h, msg) != 0 }
}

/// A wheel turn of `delta` (120 a notch) over the panel.
fn wheel(st: &mut State, delta: i32) {
    let by = -delta * scaled(WHEEL, st.dpi) / 120;
    scroll(st, by);
}

/// The icon's rectangle in physical pixels, or the cursor's point when the
/// cursor is not on it (a rectangle the shell gave in another DPI's
/// pixels).
fn anchor_of(icon: Place) -> Rect {
    let r = Rect {
        left: icon.x,
        top: icon.y,
        right: icon.x.saturating_add_unsigned(icon.width),
        bottom: icon.y.saturating_add_unsigned(icon.height),
    };
    let mut p = POINT { x: 0, y: 0 };
    // SAFETY: a valid POINT.
    let have = unsafe { GetCursorPos(&mut p) } != 0;
    let on = p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom;
    if on || !have {
        return r;
    }
    Rect {
        left: p.x,
        top: p.y,
        right: p.x + 1,
        bottom: p.y + 1,
    }
}

fn create(anchor: Rect) -> Result<(), String> {
    // SAFETY: this program's module.
    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    let class = wide(CLASS);
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wndproc),
        hInstance: hinst,
        // SAFETY: a system cursor.
        hCursor: unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) },
        hbrBackground: (COLOR_WINDOW + 1) as usize as _,
        lpszClassName: class.as_ptr(),
        // SAFETY: the rest is plain data.
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: a filled class; registering twice fails harmlessly.
    unsafe { RegisterClassW(&wc) };
    let title = wide("dtray");
    // SAFETY: the class registered above; hidden until placed.
    let h = unsafe {
        CreateWindowExW(
            // Double-buffered with its children (dstack #565): a text set,
            // a rebuild or a scroll is drawn with no erase flash.
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_COMPOSITED,
            class.as_ptr(),
            title.as_ptr(),
            WS_POPUP | WS_BORDER | WS_VSCROLL | WS_CLIPCHILDREN,
            anchor.left,
            anchor.top,
            100,
            100,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        )
    };
    if h.is_null() {
        return Err("the panel window was not created".into());
    }
    // SAFETY: our window, created under the per-monitor context.
    let dpi = unsafe { GetDpiForWindow(h) }.max(96);
    let (font, bold) = fonts(dpi);
    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            hwnd: h,
            font,
            bold,
            dpi,
            content: Content {
                colour: Colour::Grey,
                summary: String::new(),
                version: String::new(),
                empty: None,
                rows: Vec::new(),
                switches: Vec::new(),
                switch_error: None,
                footer_settings: false,
                hub: dtray::hub::Shown::default(),
                sign_in: panel::sign_in(false, false),
            },
            shape: None,
            devices: Vec::new(),
            anchor,
            content_h: 0,
            pos: 0,
            hidden_at: None,
            pending: None,
        })
    });
    Ok(())
}

/// The message font at `dpi`, and its bold form (null when not made: the
/// system font then).
fn fonts(dpi: u32) -> (HFONT, HFONT) {
    let mut ncm: NONCLIENTMETRICSW = {
        // SAFETY: plain data.
        unsafe { std::mem::zeroed() }
    };
    ncm.cbSize = std::mem::size_of::<NONCLIENTMETRICSW>() as u32;
    // SAFETY: a sized structure for this action.
    let ok = unsafe {
        SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS,
            ncm.cbSize,
            (&mut ncm as *mut NONCLIENTMETRICSW).cast(),
            0,
            dpi,
        )
    } != 0;
    if !ok {
        return (std::ptr::null_mut(), std::ptr::null_mut());
    }
    let mut lf = ncm.lfMessageFont;
    // SAFETY: a filled LOGFONTW.
    let font = unsafe { CreateFontIndirectW(&lf) };
    lf.lfWeight = 700;
    // SAFETY: the same, bold.
    let bold = unsafe { CreateFontIndirectW(&lf) };
    (font, bold)
}

fn child(parent: HWND, class: &str, text: &str, style: u32, id: usize) -> HWND {
    let (c, t) = (wide(class), wide(text));
    // SAFETY: a child of our window; the id is its menu handle by Win32's
    // convention for children.
    unsafe {
        CreateWindowExW(
            0,
            c.as_ptr(),
            t.as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
            0,
            0,
            10,
            10,
            parent,
            id as _,
            GetModuleHandleW(std::ptr::null()),
            std::ptr::null(),
        )
    }
}

fn item(h: HWND, id: usize) -> HWND {
    // SAFETY: plain call on our window.
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::GetDlgItem(h, i32::try_from(id).unwrap_or(0))
    }
}

fn set_font(c: HWND, font: HFONT) {
    if !c.is_null() && !font.is_null() {
        // SAFETY: our control and font.
        unsafe { SendMessageW(c, WM_SETFONT, font as WPARAM, 1) };
    }
}

fn set_text(c: HWND, text: &str) {
    let t = wide(text);
    // SAFETY: our control, a NUL-terminated string.
    unsafe { SetWindowTextW(c, t.as_ptr()) };
}

fn hide() {
    with_state(|st| {
        st.hidden_at = Some(Instant::now());
        // SAFETY: our window.
        unsafe { ShowWindow(st.hwnd, SW_HIDE) };
    });
}

/// Runs `f` on the state when it is free (a message sent while another
/// handler holds it is left to the default handling).
fn with_state(f: impl FnOnce(&mut State)) -> bool {
    STATE.with(|s| match s.try_borrow_mut() {
        Ok(mut s) => match s.as_mut() {
            Some(st) => {
                f(st);
                true
            }
            None => false,
        },
        Err(_) => false,
    })
}

/// The scroll moved by `by` pixels (clamped), the controls with it.
fn scroll(st: &mut State, by: i32) {
    let mut si = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_PAGE | SIF_POS | SIF_RANGE,
        nMin: 0,
        nMax: 0,
        nPage: 0,
        nPos: 0,
        nTrackPos: 0,
    };
    // SAFETY: our window, a sized structure.
    unsafe { GetScrollInfo(st.hwnd, SB_VERT, &mut si) };
    let page = i32::try_from(si.nPage).unwrap_or(i32::MAX);
    let to = scroll_to(st.pos, by, st.content_h, page);
    if to != st.pos {
        st.pos = to;
        layout::layout(st);
    }
}

/// The scroll bar set for content `content_h` high in a page `page` high
/// at `pos`.
fn set_scroll(h: HWND, content_h: i32, page: i32, pos: i32) {
    let si = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: windows_sys::Win32::UI::WindowsAndMessaging::SIF_ALL,
        nMin: 0,
        nMax: (content_h - 1).max(0),
        nPage: u32::try_from(page.max(0)).unwrap_or(0),
        nPos: pos,
        nTrackPos: 0,
    };
    // SAFETY: our window, a filled structure.
    unsafe { SetScrollInfo(h, SB_VERT, &si, 1) };
}

fn colour_ref(c: Colour) -> u32 {
    // COLORREF is 0x00BBGGRR.
    match c {
        Colour::Grey => 0x0080_8080,
        Colour::Green => 0x0037_7F1A,
        Colour::Orange => 0x0000_6CC4,
        Colour::Red => 0x0000_00C0,
    }
}

/// A static's text colour: a row's title in its row's colour, the header
/// in the worst state's, a warning and the switch file's error in red,
/// a note in grey; `None` for the window's text colour.
fn static_colour(st: &State, id: usize) -> Option<u32> {
    match id {
        ID_HEADER => return Some(colour_ref(st.content.colour)),
        ID_HUB => return Some(colour_ref(st.content.hub.colour)),
        ID_SW_ERR => return Some(colour_ref(Colour::Red)),
        ID_VERSION | ID_SIGN_NOTE | ID_QUIT_NOTE => return Some(colour_ref(Colour::Grey)),
        _ => {}
    }
    if id >= SWITCH {
        return ((id - SWITCH) % SW_IDS == SW_NOTE).then(|| colour_ref(Colour::Grey));
    }
    let row = id.checked_sub(ROW)? / ROW_IDS;
    match id.checked_sub(ROW)? % ROW_IDS {
        TITLE => st.content.rows.get(row).map(|r| colour_ref(r.colour)),
        WARN => Some(colour_ref(Colour::Red)),
        _ => None,
    }
}

/// The id a control's use is recorded under (dstack #579): a row's and a
/// switch's controls folded to their part (`ROW + PICK` is every row's
/// Output picker), the rest as they are.
fn usage_id(id: usize) -> usize {
    dtray::usage::fold(id, (ROW, ROW_IDS), (SWITCH, SW_IDS))
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // Every control's use (dstack #579): by its notification alone.
    dtray::usage_win::on_message("panel", usage_id, msg, wp, lp);
    match msg {
        WM_ACTIVATE if (wp & 0xffff) as u32 == WA_INACTIVE => {
            hide();
            0
        }
        WM_CTLCOLORSTATIC => {
            // SAFETY: plain call on the child the system names.
            let id = usize::try_from(unsafe { GetDlgCtrlID(lp as HWND) }).unwrap_or(0);
            let colour = STATE.with(|s| {
                let s = s.try_borrow().ok()?;
                static_colour(s.as_ref()?, id)
            });
            let dc = wp as HDC;
            // SAFETY: the DC the system gave for this child.
            unsafe {
                SetTextColor(dc, colour.unwrap_or(GetSysColor(COLOR_WINDOWTEXT)));
                SetBkColor(dc, GetSysColor(COLOR_WINDOW));
                GetSysColorBrush(COLOR_WINDOW) as LRESULT
            }
        }
        // Alt+F4 only hides it: a destroyed panel would never open again. A
        // hidden one is asked by another program, to end dtray (`taskkill`
        // without `/F` asks this window alone once there is one).
        WM_CLOSE => {
            if visible() {
                hide();
            } else {
                ask(Command::Quit);
            }
            0
        }
        WM_COMMAND => {
            let id = wp & 0xffff;
            let code = (wp >> 16) as u32;
            if id == IDCANCEL_ID && code == 0 {
                hide();
            } else {
                let mut failed = None;
                let mut hides = false;
                with_state(|st| match pick::clicked(st, id, code) {
                    pick::Click::Ask(cmd) => {
                        hides = cmd == Command::Quit;
                        ask(cmd);
                    }
                    pick::Click::Failed(err) => failed = Some(err),
                    pick::Click::Rename(row) => {
                        // Opened by the message loop ([`take_rename`]),
                        // never here: the thread is in the panel's
                        // per-monitor DPI context while it handles this.
                        hides = true;
                        RENAME_ASKED.with(|r| *r.borrow_mut() = Some(*row));
                    }
                    pick::Click::None => {}
                });
                // Once the state is free (a hide inside it does nothing).
                if hides {
                    hide();
                }
                if let Some(err) = failed {
                    crate::win::message(&err);
                }
            }
            0
        }
        WM_VSCROLL => {
            let code = (wp & 0xffff) as i32;
            let track = (wp >> 16) as i32;
            with_state(|st| {
                let line = scaled(20, st.dpi);
                let page = scaled(200, st.dpi);
                let by = match code {
                    SB_LINEUP => -line,
                    SB_LINEDOWN => line,
                    SB_PAGEUP => -page,
                    SB_PAGEDOWN => page,
                    SB_TOP => -st.content_h,
                    SB_BOTTOM => st.content_h,
                    SB_THUMBTRACK => track - st.pos,
                    _ => 0,
                };
                scroll(st, by);
            });
            0
        }
        WM_MOUSEWHEEL => {
            let delta = i32::from((wp >> 16) as u16 as i16);
            with_state(|st| wheel(st, delta));
            0
        }
        WM_DPICHANGED => {
            // Sent while `layout` moves the window onto another monitor
            // (the state is then held, and `layout` checks the DPI itself).
            let dpi = (wp & 0xffff) as u32;
            with_state(|st| build::rescale(st, dpi));
            0
        }
        // SAFETY: the default handling.
        _ => unsafe { DefWindowProcW(h, msg, wp, lp) },
    }
}

#[cfg(test)]
mod tests;
