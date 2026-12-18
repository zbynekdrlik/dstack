// SPDX-License-Identifier: MIT OR Apache-2.0

//! alsa-lib's own messages while the output list is read (dstack #539).
//!
//! Listing the outputs probes every PCM of every card, and alsa-lib
//! prints each one it cannot open to stderr: a `dmix` whose slave is
//! held (dlisten's own PCM among them), a plug with no matching channel
//! map. A named run reads the list every 5 s (every 250 ms after
//! trouble), so on strih-pp 18.12.2026 that was ~12 lines every 5 s in
//! dlisten's unit journal, none of them a fault. The read installs a
//! thread-local handler that drops them and puts the one before back
//! after; every other ALSA message (a stream's own, on its thread) still
//! reaches stderr. Linux only; elsewhere [`quiet`] only calls.

/// Runs `read` with alsa-lib's messages of this thread dropped.
#[cfg(target_os = "linux")]
pub fn quiet<T>(read: impl FnOnce() -> T) -> T {
    let _back = Installed::now();
    read()
}

/// Runs `read` (no ALSA here).
#[cfg(not(target_os = "linux"))]
pub fn quiet<T>(read: impl FnOnce() -> T) -> T {
    read()
}

/// The handler before ours, put back on drop (a panicking read too).
#[cfg(target_os = "linux")]
struct Installed(alsa_sys::snd_local_error_handler_t);

#[cfg(target_os = "linux")]
impl Installed {
    fn now() -> Installed {
        // SAFETY: sets this thread's alsa-lib handler to a function that
        // reads none of its arguments; returns the previous one.
        Installed(unsafe { alsa_sys::snd_lib_error_set_local(Some(drop_message)) })
    }
}

#[cfg(target_os = "linux")]
impl Drop for Installed {
    fn drop(&mut self) {
        // SAFETY: puts back the handler alsa-lib returned at install.
        unsafe { alsa_sys::snd_lib_error_set_local(self.0) };
    }
}

/// alsa-lib's message, dropped.
#[cfg(target_os = "linux")]
unsafe extern "C" fn drop_message(
    _file: *const std::ffi::c_char,
    _line: std::ffi::c_int,
    _func: *const std::ffi::c_char,
    _err: std::ffi::c_int,
    _fmt: *const std::ffi::c_char,
    _arg: *mut alsa_sys::__va_list_tag,
) {
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// This thread's handler now, read by setting it back at once.
    fn current() -> alsa_sys::snd_local_error_handler_t {
        // SAFETY: reads the handler by swapping it with itself.
        unsafe {
            let now = alsa_sys::snd_lib_error_set_local(None);
            alsa_sys::snd_lib_error_set_local(now);
            now
        }
    }

    #[test]
    fn the_read_runs_with_the_messages_dropped_and_puts_the_handler_back() {
        assert!(current().is_none(), "a fresh thread has no local handler");
        let inside = quiet(|| current().map(|f| f as usize));
        assert_eq!(inside, Some(drop_message as *const () as usize));
        assert!(current().is_none(), "the handler before is back");
    }

    #[test]
    fn a_panicking_read_puts_the_handler_back() {
        let caught = std::panic::catch_unwind(|| quiet(|| panic!("the read failed")));
        assert!(caught.is_err());
        assert!(current().is_none());
    }
}
