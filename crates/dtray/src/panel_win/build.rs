// SPDX-License-Identifier: MIT OR Apache-2.0

//! The panel's controls (Win32 glue, split from `panel_win.rs`): built
//! again when the content's shape changes (`panel::content_shape`: a
//! picker's items, a button), else their texts set; every picker's
//! selection set to what the app or device reports, unless its list is
//! open. A combobox is sized once here and only moved by `layout` (a
//! resize closes an open list, dstack #507).

use dtray::panel::{self, Content, Row};
use windows_sys::Win32::Foundation::LPARAM;
use windows_sys::Win32::Graphics::Gdi::{DeleteObject, HFONT, HGDIOBJ};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BM_SETCHECK, BS_AUTOCHECKBOX, BS_PUSHBUTTON, CB_ADDSTRING, CB_GETDROPPEDSTATE, CB_SETCURSEL,
    CBS_DROPDOWNLIST, CBS_HASSTRINGS, DestroyWindow, MoveWindow, SendMessageW, WS_TABSTOP,
    WS_VSCROLL,
};

use super::{
    ID_COPY, ID_EMPTY, ID_FOOT_SETTINGS, ID_HEADER, ID_QUIT, ID_QUIT_NOTE, ID_SIGN_IN,
    ID_SIGN_NOTE, ID_SW_ERR, ID_SW_HEAD, ID_VERSION, LABEL, LABEL_ID, LAT_LABEL, LAT_PICK,
    LATENCY_LABEL, LATENCY_UNKNOWN, LINE, OUTPUT_LABEL, PICK, PLAYS, RENAME, RENAME_TEXT, ROW,
    ROW_IDS, SETTINGS, SETTINGS_TEXT, SIGN_IN_TEXT, SW_IDS, SW_NOTE, SW_PICK, SW_TEXT, SWITCH,
    State, TEXT, TITLE, VOLUME, WARN, child, fonts, item, layout, set_font, set_text, wide,
};

/// The header and footer ids (every one, built or not).
const FIXED_IDS: [usize; 11] = [
    ID_HEADER,
    ID_VERSION,
    ID_EMPTY,
    ID_SW_HEAD,
    ID_SW_ERR,
    ID_SIGN_IN,
    ID_SIGN_NOTE,
    ID_FOOT_SETTINGS,
    ID_COPY,
    ID_QUIT,
    ID_QUIT_NOTE,
];

/// A row's title: a dot, its name and its colour's word.
pub(super) fn title_of(r: &Row) -> String {
    format!(
        "\u{25CF} {}  \u{2014}  {}",
        r.name,
        panel::colour_word(r.colour)
    )
}

/// One static's id, text and whether it is bold.
type Static = (usize, String, bool);

/// Every static of `c` with its text: the ones built for its shape, so
/// [`update`] sets the same set it built.
pub(super) fn statics(c: &Content) -> Vec<Static> {
    let mut out: Vec<Static> = vec![
        (ID_HEADER, format!("\u{25CF} {}", c.summary), true),
        (ID_VERSION, c.version.clone(), false),
        (ID_EMPTY, c.empty.clone().unwrap_or_default(), false),
    ];
    for (i, r) in c.rows.iter().enumerate() {
        let base = ROW + i * ROW_IDS;
        out.push((base + TITLE, title_of(r), true));
        out.push((base + LINE, r.line.clone(), false));
        if let Some(o) = &r.output {
            out.push((base + PLAYS, o.plays.clone(), true));
            out.push((base + WARN, o.warning.clone().unwrap_or_default(), true));
            out.push((base + VOLUME, o.volume.clone().unwrap_or_default(), false));
            out.push((base + LABEL_ID, OUTPUT_LABEL.to_string(), false));
        }
        if let Some(l) = &r.latency {
            let text = if l.choices.is_empty() {
                LATENCY_UNKNOWN
            } else {
                LATENCY_LABEL
            };
            out.push((base + LAT_LABEL, text.to_string(), false));
        }
    }
    let head = if c.switches.is_empty() && c.switch_error.is_none() {
        ""
    } else {
        "Switches"
    };
    out.push((ID_SW_HEAD, head.to_string(), true));
    out.push((ID_SW_ERR, c.switch_error.clone().unwrap_or_default(), true));
    for (j, s) in c.switches.iter().enumerate() {
        let base = SWITCH + j * SW_IDS;
        out.push((base + SW_TEXT, s.text.clone(), true));
        out.push((base + SW_NOTE, s.note.clone().unwrap_or_default(), false));
    }
    out.push((
        ID_SIGN_NOTE,
        c.sign_in.note.clone().unwrap_or_default(),
        false,
    ));
    out.push((ID_QUIT_NOTE, panel::QUIT_NOTE.to_string(), false));
    out
}

/// The panel set to `new`: its controls built again when the shape
/// changed, else their texts set; the selections set; then laid out and
/// placed.
pub(super) fn update(st: &mut State, new: Content) {
    let shape = panel::content_shape(&new);
    if st.shape.as_ref() != Some(&shape) {
        destroy(st);
        create(st, &new);
        st.shape = Some(shape);
    } else {
        for (id, text, _) in statics(&new) {
            set_text(item(st.hwnd, id), &text);
        }
    }
    select(st, &new);
    st.content = new;
    layout::layout(st);
}

/// Every control of the content shown destroyed.
fn destroy(st: &State) {
    let h = st.hwnd;
    let rows =
        (0..st.content.rows.len()).flat_map(|i| (0..ROW_IDS).map(move |k| ROW + i * ROW_IDS + k));
    let switches = (0..st.content.switches.len())
        .flat_map(|j| (0..SW_IDS).map(move |k| SWITCH + j * SW_IDS + k));
    for id in FIXED_IDS.into_iter().chain(rows).chain(switches) {
        let c = item(h, id);
        if !c.is_null() {
            // SAFETY: our child.
            unsafe { DestroyWindow(c) };
        }
    }
}

/// Every control of `c` made: the statics, the pickers (sized once), the
/// buttons and the checkbox.
fn create(st: &State, c: &Content) {
    let h = st.hwnd;
    for (id, text, bold) in statics(c) {
        let font = if bold { st.bold } else { st.font };
        set_font(child(h, "STATIC", &text, TEXT, id), font);
    }
    let inner = layout::inner_width(st);
    let d = |dips: i32| panel::scaled(dips, st.dpi);
    for (i, r) in c.rows.iter().enumerate() {
        let base = ROW + i * ROW_IDS;
        if let Some(o) = &r.output {
            let labels: Vec<&str> = o.choices.iter().map(|c| c.label.as_str()).collect();
            picker(st, base + PICK, &labels, inner - d(LABEL));
        }
        if let Some(l) = r.latency.as_ref().filter(|l| !l.choices.is_empty()) {
            let labels: Vec<&str> = l.choices.iter().map(|c| c.label.as_str()).collect();
            picker(st, base + LAT_PICK, &labels, inner - d(LABEL));
        }
        if r.settings {
            button(st, base + SETTINGS, SETTINGS_TEXT, BS_PUSHBUTTON as u32);
        }
        if r.rename.is_some() {
            button(st, base + RENAME, RENAME_TEXT, BS_PUSHBUTTON as u32);
        }
    }
    for (j, s) in c.switches.iter().enumerate() {
        let labels: Vec<&str> = s.sources.iter().map(String::as_str).collect();
        picker(st, SWITCH + j * SW_IDS + SW_PICK, &labels, inner);
    }
    button(st, ID_SIGN_IN, SIGN_IN_TEXT, BS_AUTOCHECKBOX as u32);
    if c.footer_settings {
        button(st, ID_FOOT_SETTINGS, SETTINGS_TEXT, BS_PUSHBUTTON as u32);
    }
    button(st, ID_COPY, "Copy status", BS_PUSHBUTTON as u32);
    button(st, ID_QUIT, "Quit dtray", BS_PUSHBUTTON as u32);
}

/// A drop-down list `id` of `labels`, `width` wide: sized once, as a
/// drop-down list's height the field and 8 items (`layout` only moves
/// it).
fn picker(st: &State, id: usize, labels: &[&str], width: i32) {
    let pick = child(
        st.hwnd,
        "COMBOBOX",
        "",
        (CBS_DROPDOWNLIST | CBS_HASSTRINGS) as u32 | WS_TABSTOP | WS_VSCROLL,
        id,
    );
    set_font(pick, st.font);
    let d = |dips: i32| panel::scaled(dips, st.dpi);
    // SAFETY: our combobox.
    unsafe { MoveWindow(pick, 0, 0, width.max(1), d(30 + 8 * 20), 0) };
    for label in labels {
        let t = wide(label);
        // SAFETY: our combobox, a NUL-terminated string.
        unsafe { SendMessageW(pick, CB_ADDSTRING, 0, t.as_ptr() as LPARAM) };
    }
}

/// A button (`style`: a push button or a check box) `id`.
fn button(st: &State, id: usize, text: &str, style: u32) {
    set_font(
        child(st.hwnd, "BUTTON", text, style | WS_TABSTOP, id),
        st.font,
    );
}

/// Each picker's item set to what `c` reports (an Output pick held until
/// its app reports it, `panel::shown_selection`), unless its list is
/// open; the checkbox's state and whether it may change.
fn select(st: &mut State, c: &Content) {
    let h = st.hwnd;
    let set = |id: usize, sel: Option<usize>| {
        let pick = item(h, id);
        // SAFETY: our combobox.
        let dropped = unsafe { SendMessageW(pick, CB_GETDROPPEDSTATE, 0, 0) } != 0;
        if !dropped {
            // SAFETY: our combobox; usize::MAX is -1, no selection.
            unsafe { SendMessageW(pick, CB_SETCURSEL, sel.unwrap_or(usize::MAX), 0) };
        }
    };
    for (i, r) in c.rows.iter().enumerate() {
        let base = ROW + i * ROW_IDS;
        if let Some(o) = &r.output {
            let held = st
                .pending
                .as_ref()
                .filter(|(name, _, _)| *name == r.name)
                .map(|(_, item, at)| (*item, at.elapsed().as_millis() as u64));
            let (sel, keep) = panel::shown_selection(o.selected, held);
            if held.is_some() && !keep {
                st.pending = None;
            }
            set(base + PICK, sel);
        }
        if let Some(l) = r.latency.as_ref().filter(|l| !l.choices.is_empty()) {
            set(base + LAT_PICK, l.selected);
        }
    }
    for (j, s) in c.switches.iter().enumerate() {
        set(SWITCH + j * SW_IDS + SW_PICK, s.selected);
    }
    let check = item(h, ID_SIGN_IN);
    // SAFETY: our check box.
    unsafe {
        SendMessageW(check, BM_SETCHECK, usize::from(c.sign_in.checked), 0);
        EnableWindow(check, i32::from(c.sign_in.enabled));
    }
}

/// The panel at a new `dpi`: its fonts made again and its controls built
/// again in them, then laid out.
pub(super) fn rescale(st: &mut State, dpi: u32) {
    let dpi = dpi.max(96);
    if dpi == st.dpi {
        return;
    }
    // The new fonts first, set on every control, the old ones deleted
    // after: no control ever holds a deleted font.
    let old: [HFONT; 2] = [st.font, st.bold];
    st.dpi = dpi;
    (st.font, st.bold) = fonts(dpi);
    st.shape = None;
    let content = st.content.clone();
    update(st, content);
    for f in old {
        if !f.is_null() {
            // SAFETY: a font this panel made, no longer set on a control.
            unsafe { DeleteObject(f as HGDIOBJ) };
        }
    }
}
