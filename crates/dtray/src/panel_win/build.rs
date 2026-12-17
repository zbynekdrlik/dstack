// SPDX-License-Identifier: MIT OR Apache-2.0

//! The panel's controls (Win32 glue, split from `panel_win.rs`): built
//! again when the content's shape changes (`panel::content_shape`: a
//! picker's items, a button), else only the texts that changed set
//! (`panel::refresh::texts_to_set`, dstack #565: a static repaints on
//! every text, and setting all each second made the panel flicker); every
//! picker's selection set to what the app or device reports when it
//! differs, unless its list is open. A combobox is sized once here and
//! only moved by `layout` (a resize closes an open list, dstack #507).

use dtray::panel::{self, Content, Row, refresh};
use windows_sys::Win32::Foundation::LPARAM;
use windows_sys::Win32::Graphics::Gdi::{
    DeleteObject, HFONT, HGDIOBJ, RDW_ALLCHILDREN, RDW_INVALIDATE, RedrawWindow,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_PUSHBUTTON, CB_ADDSTRING, CB_GETCURSEL,
    CB_GETDROPPEDSTATE, CB_SETCURSEL, CBS_DROPDOWNLIST, CBS_HASSTRINGS, DestroyWindow, MoveWindow,
    SendMessageW, WS_TABSTOP, WS_VSCROLL,
};

use super::{
    ID_COPY, ID_EMPTY, ID_FOOT_SETTINGS, ID_HEADER, ID_HUB, ID_HUB_INSTALL, ID_QUIT, ID_QUIT_NOTE,
    ID_SIGN_IN, ID_SIGN_NOTE, ID_SW_ERR, ID_SW_HEAD, ID_VERSION, LABEL, LABEL_ID, LAT_LABEL,
    LAT_PICK, LATENCY_LABEL, LATENCY_UNKNOWN, LINE, OUTPUT_LABEL, PICK, PLAYS, RENAME, RENAME_TEXT,
    ROW, ROW_IDS, SETTINGS, SETTINGS_TEXT, SIGN_IN_TEXT, SW_IDS, SW_NOTE, SW_PICK, SW_TEXT, SWITCH,
    State, TEXT, TITLE, VOLUME, WARN, child, fonts, item, layout, set_font, set_text, wide,
};

/// The header and footer ids (every one, built or not).
const FIXED_IDS: [usize; 13] = [
    ID_HUB,
    ID_HUB_INSTALL,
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
    out.push((ID_HUB, c.hub.line.clone(), false));
    out.push((
        ID_SIGN_NOTE,
        c.sign_in.note.clone().unwrap_or_default(),
        false,
    ));
    out.push((ID_QUIT_NOTE, panel::QUIT_NOTE.to_string(), false));
    out
}

/// The ids and texts of `c`'s statics ([`statics`] without the font).
fn texts(c: &Content) -> Vec<(usize, String)> {
    statics(c).into_iter().map(|(id, t, _)| (id, t)).collect()
}

/// The panel set to `new`: its controls built again when the shape
/// changed, else only the texts that changed set; the selections set;
/// then laid out and placed, only when something was built or set (an
/// unchanged status touches no control, dstack #565). A colour change
/// repaints the statics once (their colour is the window's answer to
/// `WM_CTLCOLORSTATIC`, read from the content set here). Whether it laid
/// the panel out (an open lays it out anyway: a new anchor).
pub(super) fn update(st: &mut State, new: Content) -> bool {
    let shape = panel::content_shape(&new);
    let rebuilt = st.shape.as_ref() != Some(&shape);
    if rebuilt {
        destroy(st);
        create(st, &new);
        st.shape = Some(shape);
    }
    let (was_texts, now_texts) = (texts(&st.content), texts(&new));
    let plan = refresh::plan(rebuilt, &st.content, &new, &was_texts, &now_texts);
    for &(id, text) in &plan.texts {
        set_text(item(st.hwnd, id), text);
    }
    select(st, &new);
    st.content = new;
    if plan.layout {
        layout::layout(st);
    }
    if plan.recolour {
        // SAFETY: our window; the statics drawn again in the new colours.
        unsafe {
            RedrawWindow(
                st.hwnd,
                std::ptr::null(),
                std::ptr::null_mut(),
                RDW_INVALIDATE | RDW_ALLCHILDREN,
            )
        };
    }
    plan.layout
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
    if c.hub.install {
        button(st, ID_HUB_INSTALL, dtray::hub::ACTION, BS_PUSHBUTTON as u32);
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
        // SAFETY: our combobox; CB_ERR (-1) when nothing is selected.
        let shown = unsafe { SendMessageW(pick, CB_GETCURSEL, 0, 0) };
        // Only a different item: a set repaints the field (dstack #565).
        if !dropped && refresh::selection_differs(shown, sel) {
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
    // SAFETY: our check box; set only when it differs (a set repaints it,
    // dstack #565); EnableWindow of the same state changes nothing.
    unsafe {
        let checked = SendMessageW(check, BM_GETCHECK, 0, 0) != 0;
        if checked != c.sign_in.checked {
            SendMessageW(check, BM_SETCHECK, usize::from(c.sign_in.checked), 0);
        }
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
    // Rebuilt (no shape), so laid out.
    let _laid_out = update(st, content);
    for f in old {
        if !f.is_null() {
            // SAFETY: a font this panel made, no longer set on a control.
            unsafe { DeleteObject(f as HGDIOBJ) };
        }
    }
}
