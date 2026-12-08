// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a refresh of the open panel changes (dstack #565, owner 8.12.2026
//! on v0.6.269: "ked otvorim dtray dialog tak texty tak zvlastne
//! preblikavaju"). The tray's tick feeds the panel its content once a
//! second; a static repaints on every text it is given, equal or not, and
//! v0.6.269 gave every static its text each second, so the whole panel
//! blinked. Now only a text that changed is set ([`texts_to_set`]), and a
//! colour change (the header's or a row's, which a static takes from the
//! window, not from its text) repaints the panel once
//! ([`colours_changed`]). The glue (`panel_win/build.rs`) sets nothing
//! else and lays out only when something was set.

use super::Content;

/// The (id, text) pairs of `now` that a refresh sets: each whose text
/// differs from the one `was` shows for that id, or whose id `was` lacks.
/// An unchanged status sets none.
pub fn texts_to_set<'a>(
    was: &[(usize, String)],
    now: &'a [(usize, String)],
) -> Vec<(usize, &'a str)> {
    now.iter()
        .filter(|(id, text)| !was.iter().any(|(w, shown)| w == id && shown == text))
        .map(|(id, text)| (*id, text.as_str()))
        .collect()
}

/// Whether the header's colour or a row's colour differs between `was`
/// and `now` (a row added or gone counts as a change).
pub fn colours_changed(was: &Content, now: &Content) -> bool {
    was.colour != now.colour
        || !was
            .rows
            .iter()
            .map(|r| r.colour)
            .eq(now.rows.iter().map(|r| r.colour))
}

#[cfg(test)]
mod tests;
