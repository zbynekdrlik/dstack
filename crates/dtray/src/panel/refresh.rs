// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a refresh of the open panel changes (dstack #565, owner 8.12.2026
//! on v0.6.269: "ked otvorim dtray dialog tak texty tak zvlastne
//! preblikavaju"). The tray's tick feeds the panel its content once a
//! second; a static repaints on every text it is given, equal or not, and
//! v0.6.269 gave every static its text each second, so the whole panel
//! blinked. Now only a text that changed is set ([`texts_to_set`]), and a
//! colour change (the header's or a row's, which a static takes from the
//! window, not from its text) repaints the panel once
//! ([`colours_changed`]); [`plan`] adds when to lay out, and
//! [`selection_differs`] when a picker is set. The glue
//! (`panel_win/build.rs`) does what they say and nothing else.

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

/// What one refresh of the open panel does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan<'a> {
    /// The statics' texts to set (none after a rebuild: the new controls
    /// were made with theirs).
    pub texts: Vec<(usize, &'a str)>,
    /// Lay the panel out: it was rebuilt, or a text was set (a text that
    /// wraps to another height moves everything below it).
    pub layout: bool,
    /// Repaint the statics once in their new colours (none after a
    /// rebuild: new controls paint anyway).
    pub recolour: bool,
}

/// The refresh from the content shown (`was`, its statics' texts
/// `was_texts`) to `now` (`now_texts`); `rebuilt`: the controls were just
/// built again for a new shape. An unchanged status plans nothing.
pub fn plan<'a>(
    rebuilt: bool,
    was: &Content,
    now: &Content,
    was_texts: &[(usize, String)],
    now_texts: &'a [(usize, String)],
) -> Plan<'a> {
    if rebuilt {
        return Plan {
            texts: Vec::new(),
            layout: true,
            recolour: false,
        };
    }
    let texts = texts_to_set(was_texts, now_texts);
    Plan {
        layout: !texts.is_empty(),
        texts,
        recolour: colours_changed(was, now),
    }
}

/// Whether a picker showing item `shown` (the combobox's current item,
/// -1 for none, as `CB_GETCURSEL` answers) must be set to `want`: only
/// when it shows another item (a set repaints its field).
pub fn selection_differs(shown: isize, want: Option<usize>) -> bool {
    match want {
        None => shown != -1,
        Some(item) => usize::try_from(shown) != Ok(item),
    }
}

#[cfg(test)]
mod tests;
