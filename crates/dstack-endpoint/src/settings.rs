// SPDX-License-Identifier: MIT OR Apache-2.0

//! dlisten's own settings (dstack #139): the output chosen in the tray's
//! menu, kept in a small file next to the dlink state file, so a restart
//! plays on it again. The dlink state file is dstack's (what Dante
//! Controller sets); this one is dlisten's alone.
//!
//! The file is text, one `key=value` a line (`output=<the output's name>`;
//! a device name holds no line break). Lines it does not know are ignored,
//! so a later version may add keys.

use std::path::{Path, PathBuf};

/// The settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    /// The output's name, as the output list shows it.
    pub output: Option<String>,
    /// Switched off through the rig-service contract (dstack #602,
    /// `state=off`): a start stays off, so off survives a restart and a
    /// reboot.
    pub off: bool,
}

const OUTPUT: &str = "output=";
const OFF: &str = "state=off";

/// The settings file next to the state file `state`: its name with
/// `.settings` in place of its extension (`pc-dlisten.toml` →
/// `pc-dlisten.settings`).
pub fn path_for(state: &Path) -> PathBuf {
    state.with_extension("settings")
}

/// The settings in a file's `text` (an empty or unknown line is skipped;
/// the last `output=` counts).
pub fn parse(text: &str) -> Settings {
    let mut s = Settings::default();
    for line in text.lines() {
        if let Some(name) = line.strip_prefix(OUTPUT) {
            s.output = (!name.is_empty()).then(|| name.to_string());
        } else if line.starts_with("state=") {
            s.off = line == OFF;
        }
    }
    s
}

/// The file's text for `s`.
pub fn text(s: &Settings) -> String {
    let mut out = match &s.output {
        // A line break in a name would split it; it is a space instead.
        Some(name) => format!("{OUTPUT}{}\n", name.replace(['\r', '\n'], " ")),
        None => String::new(),
    };
    if s.off {
        out.push_str(OFF);
        out.push('\n');
    }
    out
}

/// The settings in `file`; the defaults when there is none yet. Another
/// read error is the caller's to log.
pub fn load(file: &Path) -> Result<Settings, String> {
    match std::fs::read_to_string(file) {
        Ok(t) => Ok(parse(&t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(e) => Err(format!("the settings {}: {e}", file.display())),
    }
}

/// The file a save writes before it renames it over `file`.
pub fn temp_for(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".tmp");
    PathBuf::from(name)
}

/// Writes `s` into `file`, its folder made first: into [`temp_for`] then
/// renamed over it, so a failed write never leaves a cut file (an empty
/// file reads as the defaults, which would switch an `off` back on).
pub fn save(file: &Path, s: &Settings) -> Result<(), String> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let temp = temp_for(file);
    let written = (|| {
        use std::io::Write;
        let mut f = std::fs::File::create(&temp)?;
        f.write_all(text(s).as_bytes())?;
        // On disk before the rename: a power cut never leaves the renamed
        // file empty (an empty file reads as on).
        f.sync_all()
    })();
    written.map_err(|e| format!("the settings {}: {e}", temp.display()))?;
    std::fs::rename(&temp, file).map_err(|e| format!("the settings {}: {e}", file.display()))?;
    // The new file is in place: a folder that takes no fsync (some file
    // systems refuse one on a folder) is logged, never a failed save.
    if let Err(e) = sync_dir(file) {
        tracing::warn!("{e}: saved, its folder not synced");
    }
    Ok(())
}

/// The folder's entry of a renamed `file` on disk (Unix: a power cut then
/// never brings the old file back). Windows' `MoveFileEx` (std's rename)
/// has no such call short of write-through; NTFS journals the rename.
#[cfg(unix)]
fn sync_dir(file: &Path) -> Result<(), String> {
    let dir = match file.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    std::fs::File::open(dir)
        .and_then(|d| d.sync_all())
        .map_err(|e| format!("the settings {}: {e}", dir.display()))
}

#[cfg(not(unix))]
fn sync_dir(_file: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_sits_next_to_the_state_file() {
        assert_eq!(
            path_for(Path::new("/s/dstack/dlisten/pc-dlisten.toml")),
            PathBuf::from("/s/dstack/dlisten/pc-dlisten.settings")
        );
    }

    #[test]
    fn settings_round_trip_through_their_text() {
        let s = Settings {
            output: Some("Speakers (Realtek(R) Audio) = 2".into()),
            ..Settings::default()
        };
        assert_eq!(text(&s), "output=Speakers (Realtek(R) Audio) = 2\n");
        assert_eq!(parse(&text(&s)), s);
        assert_eq!(text(&Settings::default()), "");
        assert_eq!(parse(""), Settings::default());
    }

    #[test]
    fn unknown_and_empty_lines_are_skipped_and_the_last_output_counts() {
        let s = parse("volume=3\n\noutput=A\noutput=B\r\n");
        assert_eq!(s.output.as_deref(), Some("B"));
        assert_eq!(parse("output=\n").output, None);
        assert_eq!(parse("Output=A").output, None, "keys are exact");
    }

    #[test]
    fn off_round_trips_and_the_last_state_line_counts() {
        let s = Settings {
            output: Some("Headphones".into()),
            off: true,
        };
        assert_eq!(text(&s), "output=Headphones\nstate=off\n");
        assert_eq!(parse(&text(&s)), s);
        let off_only = Settings {
            output: None,
            off: true,
        };
        assert_eq!(text(&off_only), "state=off\n");
        assert_eq!(parse("state=off\n"), off_only);
        assert!(!parse("state=off\nstate=on\n").off, "the last line counts");
        assert!(parse("state=on\nstate=off\n").off);
        assert!(!parse("state=Off\n").off, "values are exact");
        assert!(!parse("State=off\n").off, "keys are exact");
    }

    #[test]
    fn a_line_break_in_a_name_cannot_split_the_file() {
        let s = Settings {
            output: Some("A\nB\rC".into()),
            ..Settings::default()
        };
        assert_eq!(text(&s), "output=A B C\n");
    }

    #[test]
    fn save_and_load_round_trip_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sub").join("pc-dlisten.settings");
        assert_eq!(load(&file), Ok(Settings::default()), "no file yet");
        let s = Settings {
            output: Some("HDMI".into()),
            off: true,
        };
        save(&file, &s).unwrap();
        assert_eq!(load(&file), Ok(s));
        // A folder where the file should be is an error, not the defaults.
        let err = load(dir.path()).unwrap_err();
        assert!(err.starts_with("the settings "), "{err}");
        assert!(save(&dir.path().join("sub"), &Settings::default()).is_err());
    }

    #[test]
    fn a_save_that_cannot_write_its_temp_file_leaves_the_old_file_whole() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pc-dlisten.settings");
        let off = Settings {
            output: Some("HDMI".into()),
            off: true,
        };
        save(&file, &off).unwrap();
        assert!(!temp_for(&file).exists(), "renamed away");
        // A folder where the temp file goes: the write fails, even as root.
        std::fs::create_dir(temp_for(&file)).unwrap();
        let e = save(&file, &Settings::default()).unwrap_err();
        assert!(e.starts_with("the settings ") && e.contains(".tmp"), "{e}");
        assert_eq!(load(&file), Ok(off), "the old file is whole");
        assert_eq!(
            temp_for(Path::new("/s/pc-dlisten.settings")),
            PathBuf::from("/s/pc-dlisten.settings.tmp")
        );
    }
}
