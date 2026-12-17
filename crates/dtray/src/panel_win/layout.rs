// SPDX-License-Identifier: MIT OR Apache-2.0

//! The panel's layout (Win32 glue, split from `panel_win.rs`): every
//! control's place from the top at the scroll position, the window placed
//! next to the icon inside the work area (`panel::place`), the scroll bar
//! set. Texts wrap in `panel::text_width` of the window (dstack #507).

use dtray::panel::{Placement, Rect, place, scaled, scroll_to, text_width};
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    DT_CALCRECT, DT_EDITCONTROL, DT_EXPANDTABS, DT_NOPREFIX, DT_SINGLELINE, DT_WORDBREAK,
    DrawTextW, GetDC, GetMonitorInfoW, HFONT, HGDIOBJ, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromRect, ReleaseDC, SelectObject,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowRect, HWND_TOPMOST, MoveWindow, SM_CXVSCROLL, SWP_NOACTIVATE,
    SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
};

use super::build::{rescale, title_of};
use super::{
    BUTTON_H, BUTTON_W, GAP, ID_COPY, ID_EMPTY, ID_FOOT_SETTINGS, ID_HEADER, ID_HUB,
    ID_HUB_INSTALL, ID_QUIT, ID_QUIT_NOTE, ID_SIGN_IN, ID_SIGN_NOTE, ID_SW_ERR, ID_SW_HEAD,
    ID_VERSION, LABEL, LABEL_ID, LAT_LABEL, LAT_PICK, LATENCY_LABEL, LATENCY_UNKNOWN, LINE, MARGIN,
    OUTPUT_LABEL, PICK, PLAYS, RENAME, ROW, ROW_GAP, ROW_IDS, SETTINGS, SW_IDS, SW_NOTE, SW_PICK,
    SW_TEXT, SWITCH, State, TITLE, VOLUME, WARN, WIDTH, item, rect_of, set_scroll,
};

/// The window's borders, pixels.
const BORDER: i32 = 2;

/// The text's height at `width` pixels in `font`, wrapped.
fn text_height(h: HWND, font: HFONT, text: &str, width: i32) -> i32 {
    measure(h, font, text, width, DT_WORDBREAK | DT_EDITCONTROL).1
}

/// The text's width and height on one line in `font`.
fn line_size(h: HWND, font: HFONT, text: &str) -> (i32, i32) {
    measure(h, font, text, 0, DT_SINGLELINE)
}

fn measure(h: HWND, font: HFONT, text: &str, width: i32, how: u32) -> (i32, i32) {
    if text.is_empty() {
        return (0, 0);
    }
    let t: Vec<u16> = text.encode_utf16().collect();
    let mut r = RECT {
        left: 0,
        top: 0,
        right: width,
        bottom: 0,
    };
    // SAFETY: our window's DC, released below; the font is ours.
    unsafe {
        let dc = GetDC(h);
        let old = SelectObject(dc, font as HGDIOBJ);
        DrawTextW(
            dc,
            t.as_ptr(),
            i32::try_from(t.len()).unwrap_or(i32::MAX),
            &mut r,
            DT_CALCRECT | DT_NOPREFIX | DT_EXPANDTABS | how,
        );
        SelectObject(dc, old);
        ReleaseDC(h, dc);
    }
    (r.right - r.left, r.bottom - r.top)
}

/// The width the panel's texts (and a picker beside its label) wrap in:
/// the window's width inside the icon's work area, less the scroll bar,
/// the borders and the margins (`panel::text_width`): a work area narrower
/// than the panel narrows it (dstack #507).
pub(super) fn inner_width(st: &State) -> i32 {
    let d = |dips: i32| scaled(dips, st.dpi);
    // SAFETY: plain call.
    let bar = unsafe { GetSystemMetricsForDpi(SM_CXVSCROLL, st.dpi) };
    let chrome = bar + BORDER;
    text_width(work_area(st.anchor), d(WIDTH) + chrome, chrome, d(MARGIN))
}

/// A control's place: its handle, x, y, width and height (0 x 0: moved
/// only, a combobox).
type Place = (HWND, i32, i32, i32, i32);

/// The places, laid out from the top (`y`) at scroll 0.
struct Flow<'a> {
    st: &'a State,
    places: Vec<Place>,
    y: i32,
    x: i32,
    inner: i32,
}

impl Flow<'_> {
    fn d(&self, dips: i32) -> i32 {
        scaled(dips, self.st.dpi)
    }

    /// A static `id` holding `text`, the whole width, wrapped.
    fn text(&mut self, id: usize, text: &str, bold: bool) {
        let font = if bold { self.st.bold } else { self.st.font };
        let height = text_height(self.st.hwnd, font, text, self.inner);
        self.places
            .push((item(self.st.hwnd, id), self.x, self.y, self.inner, height));
        self.y += height;
    }

    /// A label `label_id` holding `text` beside the picker `pick_id`
    /// (moved only: its size was set when it was made).
    fn picker(&mut self, label_id: usize, text: &str, pick_id: usize) {
        let pick = item(self.st.hwnd, pick_id);
        let mut pr = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: our combobox; its window is its closed field.
        unsafe { GetWindowRect(pick, &mut pr) };
        let field = (pr.bottom - pr.top).max(self.d(22));
        let label = self.d(LABEL);
        let label_h = text_height(self.st.hwnd, self.st.font, text, label);
        self.places.push((
            item(self.st.hwnd, label_id),
            self.x,
            self.y + (field - label_h) / 2,
            label,
            label_h,
        ));
        self.places.push((pick, self.x + label, self.y, 0, 0));
        self.y += field;
    }

    /// A picker the whole width (a switch's), moved only.
    fn wide_picker(&mut self, pick_id: usize) {
        let pick = item(self.st.hwnd, pick_id);
        let mut pr = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: our combobox.
        unsafe { GetWindowRect(pick, &mut pr) };
        self.places.push((pick, self.x, self.y, 0, 0));
        self.y += (pr.bottom - pr.top).max(self.d(22));
    }

    /// Buttons `ids` in one line, each up to [`BUTTON_W`] wide.
    fn buttons(&mut self, ids: &[usize]) {
        let n = i32::try_from(ids.len()).unwrap_or(1).max(1);
        let gap = self.d(MARGIN) / 2;
        let w = self
            .d(BUTTON_W)
            .min((self.inner - gap * (n - 1)) / n)
            .max(1);
        let mut x = self.x;
        for &id in ids {
            self.places
                .push((item(self.st.hwnd, id), x, self.y, w, self.d(BUTTON_H)));
            x += w + gap;
        }
        self.y += self.d(BUTTON_H);
    }

    /// A button `id` as wide as its `text` and a margin each side (at most
    /// the whole width): a text longer than [`BUTTON_W`] (the hub's).
    fn fitted_button(&mut self, id: usize, text: &str) {
        let (tw, _) = line_size(self.st.hwnd, self.st.font, text);
        let w = (tw + self.d(MARGIN) * 2).min(self.inner).max(1);
        self.places
            .push((item(self.st.hwnd, id), self.x, self.y, w, self.d(BUTTON_H)));
        self.y += self.d(BUTTON_H);
    }

    fn gap(&mut self, dips: i32) {
        self.y += self.d(dips);
    }
}

/// Every control moved to its place at the scroll position, the window
/// placed next to the icon inside the work area and the scroll bar set.
pub(super) fn layout(st: &mut State) {
    let h = st.hwnd;
    let d = |dips: i32| scaled(dips, st.dpi);
    // SAFETY: plain call.
    let bar = unsafe { GetSystemMetricsForDpi(SM_CXVSCROLL, st.dpi) };
    let anchor = st.anchor;
    let work = work_area(anchor);
    // The content laid out (a copy: the flow borrows the state).
    let c = st.content.clone();
    let mut f = Flow {
        st,
        places: Vec::new(),
        y: d(MARGIN),
        x: d(MARGIN),
        inner: inner_width(st),
    };
    // The header: the summary, the version at its right.
    let (vw, vh) = line_size(h, f.st.font, &c.version);
    let summary_w = (f.inner - vw - d(MARGIN)).max(1);
    let header = format!("\u{25CF} {}", c.summary);
    let sh = text_height(h, f.st.bold, &header, summary_w);
    f.places.push((item(h, ID_HEADER), f.x, f.y, summary_w, sh));
    f.places
        .push((item(h, ID_VERSION), f.x + f.inner - vw, f.y, vw, vh));
    f.y += sh.max(vh);
    f.text(ID_EMPTY, c.empty.as_deref().unwrap_or(""), false);
    for (i, r) in c.rows.iter().enumerate() {
        let base = ROW + i * ROW_IDS;
        f.gap(ROW_GAP);
        f.text(base + TITLE, &title_of(r), true);
        f.text(base + LINE, &r.line, false);
        if let Some(o) = &r.output {
            f.gap(4);
            f.text(base + PLAYS, &o.plays, true);
            f.text(base + WARN, o.warning.as_deref().unwrap_or(""), true);
            f.text(base + VOLUME, o.volume.as_deref().unwrap_or(""), false);
            f.gap(4);
            f.picker(base + LABEL_ID, OUTPUT_LABEL, base + PICK);
        }
        if let Some(l) = &r.latency {
            f.gap(4);
            if l.choices.is_empty() {
                f.text(base + LAT_LABEL, LATENCY_UNKNOWN, false);
            } else {
                f.picker(base + LAT_LABEL, LATENCY_LABEL, base + LAT_PICK);
            }
        }
        if r.settings {
            f.gap(6);
            f.buttons(&[base + SETTINGS]);
        }
        if r.rename.is_some() {
            f.gap(6);
            f.buttons(&[base + RENAME]);
        }
    }
    if !c.switches.is_empty() || c.switch_error.is_some() {
        f.gap(ROW_GAP);
        f.text(ID_SW_HEAD, "Switches", true);
        f.text(ID_SW_ERR, c.switch_error.as_deref().unwrap_or(""), true);
    } else {
        // Built with no text: placed with no height, never left at the
        // corner it was made in.
        f.text(ID_SW_HEAD, "", true);
        f.text(ID_SW_ERR, "", true);
    }
    for (j, s) in c.switches.iter().enumerate() {
        let base = SWITCH + j * SW_IDS;
        f.gap(4);
        f.text(base + SW_TEXT, &s.text, true);
        f.wide_picker(base + SW_PICK);
        f.text(base + SW_NOTE, s.note.as_deref().unwrap_or(""), false);
    }
    // The PC's mDNS hub (dstack #612): its line, its install when offered.
    f.gap(ROW_GAP);
    f.text(ID_HUB, &c.hub.line, false);
    if c.hub.install {
        f.gap(6);
        f.fitted_button(ID_HUB_INSTALL, dtray::hub::ACTION);
    }
    // The footer.
    f.gap(ROW_GAP);
    let check_h = d(BUTTON_H);
    f.places
        .push((item(h, ID_SIGN_IN), f.x, f.y, f.inner, check_h));
    f.y += check_h;
    f.text(ID_SIGN_NOTE, c.sign_in.note.as_deref().unwrap_or(""), false);
    f.gap(8);
    let mut ids = Vec::with_capacity(3);
    if c.footer_settings {
        ids.push(ID_FOOT_SETTINGS);
    }
    ids.extend([ID_COPY, ID_QUIT]);
    f.buttons(&ids);
    f.gap(4);
    f.text(ID_QUIT_NOTE, dtray::panel::QUIT_NOTE, false);
    f.gap(MARGIN);
    let (y, places) = (f.y, f.places);
    st.content_h = y;
    // The window: the content's width and height plus the scroll bar's
    // room and the borders.
    let Placement { rect, .. } = place(work, anchor, d(WIDTH) + bar + BORDER, y + BORDER, d(GAP));
    // SAFETY: our window, physical pixels (per-monitor context).
    unsafe {
        SetWindowPos(
            h,
            HWND_TOPMOST,
            rect.left,
            rect.top,
            rect.width(),
            rect.height(),
            SWP_NOACTIVATE,
        )
    };
    // Moved onto a monitor of another DPI: laid out again in its pixels
    // (once: the next placement is on the same monitor).
    // SAFETY: our window.
    let now = unsafe { GetDpiForWindow(h) };
    if now != 0 && now.max(96) != st.dpi {
        rescale(st, now);
        return;
    }
    let mut client = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: our window.
    unsafe { GetClientRect(h, &mut client) };
    let page = client.bottom - client.top;
    st.pos = scroll_to(st.pos, 0, y, page);
    set_scroll(h, y, page, st.pos);
    for (c, x, cy, w, ch) in places {
        if c.is_null() {
            continue;
        }
        if w == 0 && ch == 0 {
            // SAFETY: our child, moved and never sized (a combobox).
            unsafe {
                SetWindowPos(
                    c,
                    std::ptr::null_mut(),
                    x,
                    cy - st.pos,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                )
            };
        } else {
            // SAFETY: our child.
            unsafe { MoveWindow(c, x, cy - st.pos, w, ch, 1) };
        }
    }
}

/// The work area of the monitor holding `anchor` (the nearest one).
fn work_area(anchor: Rect) -> Rect {
    let r = RECT {
        left: anchor.left,
        top: anchor.top,
        right: anchor.right,
        bottom: anchor.bottom,
    };
    // SAFETY: a valid RECT.
    let mon = unsafe { MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST) };
    let mut mi: MONITORINFO = {
        // SAFETY: plain data.
        unsafe { std::mem::zeroed() }
    };
    mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    // SAFETY: a monitor handle and a sized structure.
    if unsafe { GetMonitorInfoW(mon, &mut mi) } == 0 {
        return Rect {
            left: anchor.left - 400,
            top: anchor.top - 400,
            right: anchor.right,
            bottom: anchor.bottom,
        };
    }
    rect_of(mi.rcWork)
}
