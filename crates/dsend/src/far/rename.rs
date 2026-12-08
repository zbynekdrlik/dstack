// SPDX-License-Identifier: MIT OR Apache-2.0

//! dsend's side of a far bridge's rename (dstack #543, dcontroller#217):
//! dtray's request taken from its file, asked of the bridge until its
//! answer comes, and what the status shows. Pure (the caller's clock and
//! the bridge's last answer in); the session (`session/far_mode.rs`, glue)
//! logs each outcome and sends.

use dstack_far::rename::{AskStep, Asking, RenameResult};

use super::{RenameShown, RenameState, name_refusal, rename_of};

/// What dtray's request became ([`Renamer::take`]), for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Took {
    /// Words that are no request and carry no id to show a refusal under
    /// (the error); nothing changes.
    NoRequest(String),
    /// Refused here, never sent (shown under its id): why.
    Refused {
        id: u32,
        why: String,
        replaced: Option<(u32, String)>,
    },
    /// Asked of the bridge from now on: the session forgets the bridge's
    /// last answer first (`Far::forget_rename`), so an answer kept from an
    /// earlier request is never read as this one's.
    Asked {
        id: u32,
        name: String,
        replaced: Option<(u32, String)>,
    },
}

/// What the session does for the request in flight ([`Renamer::follow`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Follow {
    /// Nothing now.
    Nothing,
    /// Send the request (`first`: its first send).
    Send { id: u32, name: String, first: bool },
    /// Its answer came (shown now).
    Answered(RenameResult),
    /// Given up after the asker's timeout (shown as no answer).
    GaveUp { id: u32, name: String, sends: u32 },
}

/// dsend's renames (module doc): the request in flight and the last one
/// shown.
#[derive(Debug, Default)]
pub struct Renamer {
    asking: Option<Asking>,
    shown: Option<RenameShown>,
}

impl Renamer {
    /// dtray's request `words` at `now_ns`: a request with an id replaces
    /// the one in flight (dtray's dialog shows only its latest); a name
    /// that is no Dante device name is refused here, words that are no
    /// request but carry an id are refused under it.
    pub fn take(&mut self, words: &str, now_ns: i64) -> Took {
        let req = match rename_of(words) {
            Ok(r) => r,
            Err(e) => {
                let Some((id, asked)) = id_of(words) else {
                    return Took::NoRequest(e);
                };
                return self.refuse(id, asked, e);
            }
        };
        if let Some(why) = name_refusal(&req.name) {
            return self.refuse(req.id, req.name, why.to_string());
        }
        let replaced = self.replace();
        self.shown = Some(RenameShown {
            id: req.id,
            asked: req.name.clone(),
            state: RenameState::Sending,
        });
        self.asking = Some(Asking::new(req.id, req.name.clone(), now_ns));
        Took::Asked {
            id: req.id,
            name: req.name,
            replaced,
        }
    }

    /// The request in flight at `now_ns`, the bridge's last answer
    /// `heard` (of any request).
    pub fn follow(&mut self, now_ns: i64, heard: Option<&RenameResult>) -> Follow {
        let Some(a) = &mut self.asking else {
            return Follow::Nothing;
        };
        match a.step(now_ns, heard) {
            AskStep::Wait => Follow::Nothing,
            AskStep::Send => Follow::Send {
                id: a.id,
                name: a.name.clone(),
                first: a.sends() == 1,
            },
            AskStep::Answered(r) => {
                self.shown = Some(RenameShown::answered(a.id, &a.name, &r));
                self.asking = None;
                Follow::Answered(r)
            }
            AskStep::NoAnswer => {
                let gave_up = Follow::GaveUp {
                    id: a.id,
                    name: a.name.clone(),
                    sends: a.sends(),
                };
                self.shown = Some(RenameShown {
                    id: a.id,
                    asked: a.name.clone(),
                    state: RenameState::NoAnswer,
                });
                self.asking = None;
                gave_up
            }
        }
    }

    /// The last request and where it stands (the status's `rename`).
    pub fn shown(&self) -> Option<&RenameShown> {
        self.shown.as_ref()
    }

    /// Request `id` for `asked` refused here for `why`.
    fn refuse(&mut self, id: u32, asked: String, why: String) -> Took {
        let replaced = self.replace();
        self.shown = Some(RenameShown {
            id,
            asked,
            state: RenameState::Refused {
                name: None,
                reason: why.clone(),
            },
        });
        Took::Refused { id, why, replaced }
    }

    /// The request in flight given up for a newer one.
    fn replace(&mut self) -> Option<(u32, String)> {
        self.asking.take().map(|a| (a.id, a.name))
    }
}

/// The id and the rest of words that start `rename <id>` but are no
/// request (`rename 7 a b`): a refusal is shown under that id.
fn id_of(words: &str) -> Option<(u32, String)> {
    let mut w = words.split_whitespace();
    if w.next() != Some("rename") {
        return None;
    }
    let id = w.next()?.parse::<u32>().ok()?;
    Some((id, w.collect::<Vec<_>>().join(" ")))
}

#[cfg(test)]
mod tests;
