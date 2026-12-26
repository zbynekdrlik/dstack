// SPDX-License-Identifier: MIT OR Apache-2.0

//! The panel's window itself (Windows CI: it needs a desktop).

use dtray::hub;
use dtray::model::Tracker;
use dtray::panel::{Command, Content, Input, content, sign_in};
use windows_sys::Win32::UI::WindowsAndMessaging::{IsWindow, SendMessageW, WM_CLOSE};
use wstack_tray::Place;

use super::{commands, hide, hwnd, toggle, visible};

fn empty() -> Content {
    content(&Input {
        readings: &[],
        view: &Tracker::default().update_all(&[], &[], &[]),
        far: &[],
        shapes: &[],
        switches: &Ok(vec![]),
        dasio: None,
        hub: &hub::Shown::default(),
        sign_in: &sign_in(false, false),
        version: "1.2.3",
    })
}

/// dstack #698: Alt+F4 destroyed the window, and no click opened the panel
/// again. `taskkill` without `/F` asks only this window once there is one.
#[test]
fn a_close_hides_the_open_panel_and_ends_dtray_when_it_is_hidden() {
    let icon = Place {
        x: 100,
        y: 100,
        width: 16,
        height: 16,
    };
    toggle(icon, empty, &[]).unwrap();
    let h = hwnd().expect("the panel's window");
    let close = || {
        // SAFETY: our own window, on its thread.
        unsafe { SendMessageW(h, WM_CLOSE, 0, 0) };
        // SAFETY: a plain call on a handle.
        assert_ne!(unsafe { IsWindow(h) }, 0, "the window is gone for good");
    };
    assert!(visible(), "it opened");
    close();
    assert!(!visible(), "it is hidden");
    assert_eq!(commands(), []);
    hide();
    close();
    assert_eq!(commands(), [Command::Quit]);
}
